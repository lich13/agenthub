//! Pi session files: discovery, parsing, reading, and guarded management.
//!
//! A session file is an append-only tree: one `session` header line, then
//! entries linked by `id` and `parentId`. Pi resumes from the last entry in
//! the file, so that entry's ancestors are the branch shown here.
use super::{
    activity::{self, Occupancy, SessionActivity, SessionFacts},
    validate_session_key, PiPaths,
};
use crate::{
    file_stamp::{open_regular_nofollow, FileStamp},
    provider_sessions::{
        history_weight, matches_query, paginate_provider_detail, ProviderDetailRequest,
        ProviderHistoryEvent, ProviderHistorySnapshot, ProviderListRequest, ProviderSessionDetail,
        ProviderSessionSummary, HISTORY_CACHE,
    },
    read_cache::ReadCache,
    services::sessions::{SessionBatchItem, SessionBatchItemResult},
    session_delete::{self, Outcome},
    session_storage,
};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(test)]
mod tests;

const MAX_SESSION_BYTES: u64 = 512 * 1024 * 1024;
const MAX_LINE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 200_000;
const MAX_EVENT_TEXT: usize = 256 * 1024;
const MAX_TITLE_CHARS: usize = 200;
/// The only format Pi appends to without rewriting the file first.
const MANAGED_VERSION: u64 = 3;
const IMAGE_PLACEHOLDER: &str = "[图片]";

static FOLD_CACHE: ReadCache<Fold> = ReadCache::new(crate::resource_limits::PI_SUMMARY_CACHE_BYTES)
    .with_entry_limit(crate::resource_limits::PI_SUMMARY_ENTRIES)
    .with_native_metadata();
static BRANCH_CACHE: ReadCache<BranchState> =
    ReadCache::new(crate::resource_limits::PI_BRANCH_CACHE_BYTES).with_native_metadata();

pub(crate) fn evict_idle_fold_cache(max_idle: std::time::Duration) {
    FOLD_CACHE.evict_idle(max_idle);
    BRANCH_CACHE.evict_idle(max_idle);
}

struct Header {
    id: String,
    version: u64,
    cwd: String,
    created_ms: Option<i64>,
}

struct EntryRef {
    /// The native id. Format 1 has none, and Pi invents random ones each time
    /// it loads such a file, so the line number stands in.
    id: String,
    parent: Option<String>,
    offset: u64,
    len: usize,
}

/// First pass over a session file: where every entry sits, plus the facts
/// that depend on the whole file rather than on one branch.
struct Index {
    header: Header,
    entries: Vec<EntryRef>,
    /// Later entries replace earlier ones with the same id, as in Pi.
    by_id: HashMap<String, usize>,
    /// The most recent `session_info` name; `None` once it was cleared.
    name: Option<String>,
    has_conversation: bool,
    activity_ms: Option<i64>,
    ends_with_newline: bool,
    skipped_lines: usize,
    read_error: Option<String>,
}

impl Index {
    /// Entry positions from a root to the last entry of the file, and whether
    /// the chain stopped at a missing or repeated parent.
    fn branch(&self) -> (Vec<usize>, bool) {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut truncated = false;
        let mut cursor = self.entries.len().checked_sub(1);
        while let Some(position) = cursor {
            if !seen.insert(position) {
                truncated = true;
                break;
            }
            chain.push(position);
            cursor = match &self.entries[position].parent {
                None => None,
                Some(parent) => {
                    let found = self.by_id.get(parent).copied();
                    truncated |= found.is_none();
                    found
                }
            };
        }
        chain.reverse();
        (chain, truncated)
    }

    /// A digest of the format version and the branch points `chain` passes,
    /// as `parent>child` id pairs. It stays the same while the branch grows at
    /// its leaf and changes once Pi continues from an earlier entry or from
    /// another branch, which replaces part of what a reader already shows.
    fn branch_epoch(&self, chain: &[usize]) -> String {
        let mut children: HashMap<&str, HashSet<&str>> = HashMap::new();
        for entry in &self.entries {
            if let Some(parent) = entry.parent.as_deref() {
                children.entry(parent).or_default().insert(&entry.id);
            }
        }
        let mut marks = format!("v{}", self.header.version);
        for pair in chain.windows(2) {
            let (parent, child) = (&self.entries[pair[0]].id, &self.entries[pair[1]].id);
            if children
                .get(parent.as_str())
                .is_some_and(|kids| kids.len() > 1)
            {
                marks.push('\n');
                marks.push_str(parent);
                marks.push('>');
                marks.push_str(child);
            }
        }
        crate::sha256_hex(marks)[..16].to_owned()
    }

    fn read_warning(&self, truncated: bool) -> Option<String> {
        let mut notes = Vec::new();
        if truncated {
            notes.push("活动分支的父记录缺失，仅显示可追溯的部分".to_owned());
        }
        if self.skipped_lines > 0 {
            notes.push(format!("已跳过 {} 行无法解析的记录", self.skipped_lines));
        }
        (!notes.is_empty()).then(|| notes.join("；"))
    }
}

fn millis(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
}

fn iso_millis(value: &Value) -> Option<i64> {
    value
        .as_str()?
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|timestamp| timestamp.as_millisecond())
}

fn rfc3339(ms: i64) -> Option<String> {
    jiff::Timestamp::from_millisecond(ms)
        .ok()
        .map(|timestamp| crate::timestamps::format_utc(timestamp, false))
}

/// A message carries its own epoch time; other entries only the ISO time at
/// which they were appended.
fn entry_millis(row: &Value) -> Option<i64> {
    millis(&row["message"]["timestamp"]).or_else(|| iso_millis(&row["timestamp"]))
}

/// Returns `None` unless the first parsed line is a session header, which is
/// how Pi itself tells a session from any other file.
fn read_index(file: &mut File) -> Result<Option<Index>> {
    // Only the fields the index needs; message bodies are skipped unparsed.
    #[derive(Deserialize)]
    struct MessageHead {
        #[serde(default)]
        role: Value,
        #[serde(default)]
        timestamp: Value,
    }
    #[derive(Deserialize)]
    struct Head {
        #[serde(default, rename = "type")]
        kind: Value,
        #[serde(default)]
        id: Value,
        #[serde(default, rename = "parentId")]
        parent_id: Value,
        #[serde(default)]
        timestamp: Value,
        #[serde(default)]
        name: Value,
        #[serde(default)]
        message: Option<MessageHead>,
    }

    let file_len = file.metadata()?.len();
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::with_capacity(64 * 1024, &mut *file);
    let mut line = Vec::new();
    let mut offset = 0u64;
    let mut line_number = 0usize;
    let mut index: Option<Index> = None;
    loop {
        line.clear();
        let read = reader
            .by_ref()
            .take(MAX_LINE_BYTES + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        line_number += 1;
        let start = offset;
        offset += read as u64;
        let complete = line.ends_with(b"\n");
        if let Some(index) = &mut index {
            index.ends_with_newline = complete;
        }
        if !complete && read as u64 > MAX_LINE_BYTES {
            let Some(index) = &mut index else {
                return Ok(None);
            };
            index.read_error = Some("Pi 会话含有超过 64 MiB 的单行记录，已停止读取".into());
            break;
        }
        let body = line.trim_ascii();
        if body.is_empty() {
            continue;
        }
        let Some(index) = &mut index else {
            // Pi skips unparsable lines before the header as well.
            let Ok(header) = serde_json::from_slice::<Value>(body) else {
                continue;
            };
            let Some(id) = header["id"]
                .as_str()
                .filter(|_| header["type"] == "session")
            else {
                return Ok(None);
            };
            let mut created = Index {
                header: Header {
                    id: id.to_owned(),
                    version: header["version"].as_u64().unwrap_or(1),
                    cwd: header["cwd"].as_str().unwrap_or_default().to_owned(),
                    created_ms: iso_millis(&header["timestamp"]),
                },
                entries: Vec::new(),
                by_id: HashMap::new(),
                name: None,
                has_conversation: false,
                activity_ms: None,
                ends_with_newline: complete,
                skipped_lines: 0,
                read_error: None,
            };
            if file_len > MAX_SESSION_BYTES {
                created.read_error = Some("Pi 会话文件超过 512 MiB，未读取正文".into());
                return Ok(Some(created));
            }
            index = Some(created);
            continue;
        };
        let Ok(head) = serde_json::from_slice::<Head>(body) else {
            // A last line without its newline is still being written.
            index.skipped_lines += usize::from(complete);
            continue;
        };
        if index.entries.len() >= MAX_ENTRIES {
            index.read_error = Some(format!("Pi 会话记录超过 {MAX_ENTRIES} 条，已停止读取"));
            break;
        }
        let (id, parent) = if index.header.version < 2 {
            (
                format!("line-{line_number}"),
                index.entries.last().map(|previous| previous.id.clone()),
            )
        } else {
            (
                head.id
                    .as_str()
                    .map_or_else(|| format!("line-{line_number}"), str::to_owned),
                head.parent_id.as_str().map(str::to_owned),
            )
        };
        match head.kind.as_str() {
            Some("session_info") => {
                index.name = head
                    .name
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
            }
            Some("message") => {
                if let Some(message) = &head.message {
                    if matches!(message.role.as_str(), Some("user" | "assistant")) {
                        index.has_conversation = true;
                        let at = millis(&message.timestamp).or_else(|| iso_millis(&head.timestamp));
                        index.activity_ms = index.activity_ms.max(at);
                    }
                }
            }
            _ => {}
        }
        index.by_id.insert(id.clone(), index.entries.len());
        index.entries.push(EntryRef {
            id,
            parent,
            offset: start,
            len: read,
        });
    }
    Ok(index)
}

/// Reads the index, then hands each entry of the active branch to `visit` in
/// order as `(sequence number, entry id, entry)`. Returns the index and
/// whether the branch was cut short.
fn walk_branch(path: &Path, mut visit: impl FnMut(usize, &str, &Value)) -> Result<(Index, bool)> {
    let mut file = open_regular_nofollow(path)?;
    let index = read_index(&mut file)?.context("不是 Pi 会话文件")?;
    let (chain, truncated) = index.branch();
    let mut buffer = Vec::new();
    for position in chain {
        let entry = &index.entries[position];
        file.seek(SeekFrom::Start(entry.offset))?;
        buffer.resize(entry.len, 0);
        file.read_exact(&mut buffer)?;
        let Ok(mut row) = serde_json::from_slice::<Value>(&buffer) else {
            continue;
        };
        // Pi renamed this role when it moved to format 3.
        if index.header.version < 3 && row["message"]["role"] == "hookMessage" {
            row["message"]["role"] = "custom".into();
        }
        visit(position + 1, &entry.id, &row);
    }
    Ok((index, truncated))
}

/// Text of a message content, which is a string or a list of blocks.
fn content_text(content: &Value, image_placeholder: bool) -> String {
    let Value::Array(blocks) = content else {
        return content.as_str().unwrap_or_default().to_owned();
    };
    let mut text = String::new();
    for block in blocks {
        let piece = match block["type"].as_str() {
            Some("text") => block["text"].as_str().unwrap_or_default(),
            Some("image") if image_placeholder => IMAGE_PLACEHOLDER,
            _ => "",
        };
        if piece.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(piece);
    }
    text
}

fn non_blank(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn clip_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_event_text(text: impl Into<String>) -> String {
    let mut text = text.into();
    if text.len() > MAX_EVENT_TEXT {
        let mut end = MAX_EVENT_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n…[内容过长，已截断]");
    }
    text
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Message,
    Compaction,
    BranchSummary,
    ContextEdit,
    CustomMessage,
    SessionInfo,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    User,
    Assistant,
    ToolResult,
    BashExecution,
    System,
    Custom,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
    Other,
}

/// One entry of the active branch, reduced to what a terminal-state decision
/// needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BranchEntry {
    /// 1-based position among the entries of the file, the header excluded.
    /// It only grows while the file is appended to.
    pub seq: usize,
    pub id: String,
    pub kind: EntryKind,
    /// Set for `message` entries.
    pub role: Option<Role>,
    /// Set for assistant messages.
    pub stop_reason: Option<StopReason>,
    pub timestamp_ms: Option<i64>,
    /// The latest `context_edit` naming this entry on the branch has a null
    /// replacement: Pi dropped it from the model context, as it does with a
    /// failed attempt before retrying.
    pub retracted: bool,
    /// A user or assistant message with visible text.
    pub has_text: bool,
}

/// The active branch of one session file as of one read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BranchState {
    /// `native_probe::file_identity` of the session file.
    pub identity: String,
    pub session_id: String,
    pub cwd: String,
    pub version: u64,
    /// Entries in the whole file, the header excluded; the largest `seq`.
    pub record_count: usize,
    pub leaf_id: Option<String>,
    /// Root first, leaf last.
    pub entries: Vec<BranchEntry>,
    /// Tool calls of the last assistant message that have no result yet.
    pub pending_tools: usize,
    /// Text of the last assistant message, at most 4000 characters.
    pub last_assistant_text: Option<String>,
    /// The file could not be read to its end; the branch may be incomplete.
    pub read_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tail {
    /// The last turn ended, or there is none.
    #[default]
    Settled,
    /// A user message, tool round, or retry still awaits its assistant reply.
    Open,
    /// The last assistant message is an error that was not retried.
    Failed,
}

/// What a session summary needs from the file.
#[derive(Clone, Debug)]
struct Fold {
    id: String,
    version: u64,
    cwd: String,
    name: Option<String>,
    first_user_text: Option<String>,
    last_message: Option<String>,
    /// Latest user or assistant message, else the header time.
    updated_ms: Option<i64>,
    message_count: usize,
    /// Entries in the whole file, the header excluded.
    record_count: usize,
    has_conversation: bool,
    ends_with_newline: bool,
    tail: Tail,
    read_error: Option<String>,
    read_warning: Option<String>,
    /// See [`Index::branch_epoch`].
    branch_epoch: String,
}

#[derive(Default)]
struct Walk {
    entries: Vec<BranchEntry>,
    positions: HashMap<String, usize>,
    pending: Vec<String>,
    tail: Tail,
    failed: Option<String>,
    message_count: usize,
    first_user_text: Option<String>,
    last_message: Option<String>,
    last_assistant_text: Option<String>,
}

impl Walk {
    fn visit(&mut self, seq: usize, id: &str, row: &Value) {
        let message = &row["message"];
        let mut entry = BranchEntry {
            seq,
            id: id.to_owned(),
            kind: match row["type"].as_str() {
                Some("message") => EntryKind::Message,
                Some("compaction") => EntryKind::Compaction,
                Some("branch_summary") => EntryKind::BranchSummary,
                Some("context_edit") => EntryKind::ContextEdit,
                Some("custom_message") => EntryKind::CustomMessage,
                Some("session_info") => EntryKind::SessionInfo,
                _ => EntryKind::Other,
            },
            role: None,
            stop_reason: None,
            timestamp_ms: entry_millis(row),
            retracted: false,
            has_text: false,
        };
        match entry.kind {
            EntryKind::Message => {
                let role = match message["role"].as_str() {
                    Some("user") => Role::User,
                    Some("assistant") => Role::Assistant,
                    Some("toolResult") => Role::ToolResult,
                    Some("bashExecution") => Role::BashExecution,
                    Some("system") => Role::System,
                    Some("custom") => Role::Custom,
                    _ => Role::Other,
                };
                entry.role = Some(role);
                match role {
                    Role::User => {
                        let text = collapse_whitespace(&crate::user_message::summary_text(
                            &content_text(&message["content"], false),
                        ));
                        entry.has_text = !text.is_empty();
                        self.message_count += 1;
                        self.pending.clear();
                        self.failed = None;
                        self.tail = Tail::Open;
                        if entry.has_text {
                            self.first_user_text
                                .get_or_insert_with(|| clip_chars(&text, 120));
                            self.last_message = Some(clip_chars(&text, 200));
                        }
                    }
                    Role::Assistant => {
                        let stop = match message["stopReason"].as_str() {
                            Some("stop") => StopReason::Stop,
                            Some("length") => StopReason::Length,
                            Some("toolUse") => StopReason::ToolUse,
                            Some("error") => StopReason::Error,
                            Some("aborted") => StopReason::Aborted,
                            _ => StopReason::Other,
                        };
                        entry.stop_reason = Some(stop);
                        let text = content_text(&message["content"], false);
                        let text = text.trim();
                        entry.has_text = !text.is_empty();
                        self.message_count += 1;
                        self.pending.clear();
                        self.failed = None;
                        self.tail = match stop {
                            StopReason::ToolUse => {
                                self.pending = message["content"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter(|block| block["type"] == "toolCall")
                                    .map(|block| {
                                        block["id"].as_str().unwrap_or_default().to_owned()
                                    })
                                    .collect();
                                Tail::Open
                            }
                            StopReason::Error => {
                                self.failed = Some(id.to_owned());
                                Tail::Failed
                            }
                            _ => Tail::Settled,
                        };
                        self.last_assistant_text = entry.has_text.then(|| clip_chars(text, 4000));
                        if entry.has_text {
                            self.last_message = Some(clip_chars(&collapse_whitespace(text), 200));
                        }
                    }
                    Role::ToolResult => {
                        if let Some(call) = message["toolCallId"].as_str() {
                            if let Some(at) = self.pending.iter().position(|id| id == call) {
                                self.pending.remove(at);
                            }
                        }
                    }
                    _ => {}
                }
            }
            EntryKind::ContextEdit => {
                if let Some(target) = row["targetId"].as_str() {
                    let retracted = row.get("replacement").is_some_and(Value::is_null);
                    if let Some(&at) = self.positions.get(target) {
                        self.entries[at].retracted = retracted;
                    }
                    // Pi retracts a failed attempt right before it retries.
                    if retracted && self.failed.as_deref() == Some(target) {
                        self.failed = None;
                        self.tail = Tail::Open;
                    }
                }
            }
            _ => {}
        }
        self.positions.insert(id.to_owned(), self.entries.len());
        self.entries.push(entry);
    }
}

#[cfg(test)]
thread_local! {
    /// Session files whose entries this test thread has read.
    pub(crate) static LOADED: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn load(path: &Path) -> Result<(Fold, BranchState)> {
    #[cfg(test)]
    LOADED.with(|loaded| loaded.borrow_mut().push(path.to_path_buf()));
    let mut walk = Walk::default();
    let (index, truncated) = walk_branch(path, |seq, id, row| walk.visit(seq, id, row))?;
    let read_warning = index.read_warning(truncated);
    let branch_epoch = index.branch_epoch(&index.branch().0);
    let fold = Fold {
        id: index.header.id.clone(),
        version: index.header.version,
        cwd: index.header.cwd.clone(),
        name: index.name,
        first_user_text: walk.first_user_text,
        last_message: walk.last_message,
        updated_ms: index.activity_ms.or(index.header.created_ms),
        message_count: walk.message_count,
        record_count: index.entries.len(),
        has_conversation: index.has_conversation,
        ends_with_newline: index.ends_with_newline,
        tail: walk.tail,
        read_error: index.read_error.clone(),
        read_warning,
        branch_epoch,
    };
    let branch = BranchState {
        identity: crate::native_probe::file_identity(path)?,
        session_id: index.header.id,
        cwd: index.header.cwd,
        version: index.header.version,
        record_count: index.entries.len(),
        leaf_id: index.entries.last().map(|entry| entry.id.clone()),
        entries: walk.entries,
        pending_tools: walk.pending.len(),
        last_assistant_text: walk.last_assistant_text,
        read_error: index.read_error,
    };
    Ok((fold, branch))
}

fn string_bytes(values: &[&Option<String>]) -> usize {
    values
        .iter()
        .map(|value| value.as_ref().map_or(0, String::capacity))
        .sum()
}

fn cached_fold(path: &Path) -> Result<Arc<Fold>> {
    FOLD_CACHE.read(
        path,
        |fold, _| {
            (std::mem::size_of::<Fold>()
                + fold.id.capacity()
                + fold.cwd.capacity()
                + fold.branch_epoch.capacity()
                + string_bytes(&[
                    &fold.name,
                    &fold.first_user_text,
                    &fold.last_message,
                    &fold.read_error,
                    &fold.read_warning,
                ])) as u64
        },
        || load(path).map(|(fold, _)| fold),
    )
}

fn cached_events(path: &Path) -> Result<Arc<ProviderHistorySnapshot>> {
    HISTORY_CACHE.read(path, history_weight, || {
        let mut events = Events::default();
        walk_branch(path, |_, id, row| events.visit(id, row))?;
        Ok(ProviderHistorySnapshot::new(events.list))
    })
}

/// Builds reader events from the raw branch. `context_edit` entries are not
/// applied: they shape what the model sees, and Pi itself renders the history
/// without them.
#[derive(Default)]
struct Events {
    list: Vec<ProviderHistoryEvent>,
    /// Tool calls still waiting for a result: call id and event position.
    open: Vec<(String, usize)>,
    turn: Option<String>,
}

impl Events {
    fn push(
        &mut self,
        id: String,
        time: &Option<String>,
        kind: &str,
        role: &str,
        text: Option<String>,
        status: &str,
    ) -> &mut ProviderHistoryEvent {
        self.list.push(ProviderHistoryEvent {
            id,
            timestamp: time.clone(),
            kind: kind.into(),
            role: Some(role.into()),
            text,
            call_id: None,
            turn_id: self.turn.clone(),
            status: Some(status.into()),
            detail: None,
            result: None,
            user_message: None,
            subagent: None,
        });
        self.list.last_mut().expect("an event was just pushed")
    }

    /// The next user or assistant message ends the round these calls belong
    /// to; a call without a result by then was interrupted.
    fn cancel_open_calls(&mut self) {
        for (_, at) in self.open.drain(..) {
            self.list[at].status = Some("cancelled".into());
        }
    }

    fn visit(&mut self, id: &str, row: &Value) {
        let time = entry_millis(row).and_then(rfc3339);
        let message = &row["message"];
        match row["type"].as_str().unwrap_or_default() {
            "message" => match message["role"].as_str().unwrap_or_default() {
                "user" => {
                    self.cancel_open_calls();
                    let user = crate::user_message::parse_user_message(id, &message["content"]);
                    if user.text.trim().is_empty()
                        && user.attachments.is_empty()
                        && user.context_blocks.is_empty()
                    {
                        return;
                    }
                    self.turn = Some(id.to_owned());
                    let text = Some(user.text.clone());
                    self.push(
                        id.to_owned(),
                        &time,
                        "user_message",
                        "user",
                        text,
                        "completed",
                    )
                    .user_message = Some(user);
                }
                "assistant" => self.assistant(id, &time, message),
                "toolResult" => self.tool_result(id, &time, message),
                "bashExecution" => self.bash_execution(id, &time, message),
                "custom" => self.custom(id, &time, message),
                _ => {}
            },
            kind @ ("compaction" | "branch_summary") => {
                if let Some(summary) = non_blank(&row["summary"]) {
                    let text = Some(clip_event_text(summary));
                    self.push(id.to_owned(), &time, kind, "system", text, "completed");
                }
            }
            "custom_message" => self.custom(id, &time, row),
            _ => {}
        }
    }

    fn assistant(&mut self, id: &str, time: &Option<String>, message: &Value) {
        self.cancel_open_calls();
        let stop = message["stopReason"].as_str().unwrap_or_default();
        // Only a `toolUse` stop hands its calls to the tool runner.
        let call_status = if stop == "toolUse" {
            "running"
        } else {
            "cancelled"
        };
        let text_block;
        let blocks = match &message["content"] {
            Value::Array(blocks) => blocks.as_slice(),
            Value::String(text) => {
                text_block = [json!({"type": "text", "text": text})];
                text_block.as_slice()
            }
            _ => &[],
        };
        for (number, block) in blocks.iter().enumerate() {
            let event_id = format!("{id}/{number}");
            match block["type"].as_str().unwrap_or_default() {
                "thinking" => {
                    if let Some(text) = non_blank(&block["thinking"]) {
                        let text = Some(clip_event_text(text));
                        self.push(event_id, time, "thinking", "assistant", text, "completed");
                    }
                }
                "text" => {
                    if let Some(text) = non_blank(&block["text"]) {
                        let text = Some(clip_event_text(text));
                        self.push(
                            event_id,
                            time,
                            "assistant_message",
                            "assistant",
                            text,
                            "completed",
                        );
                    }
                }
                "image" => {
                    let text = Some(IMAGE_PLACEHOLDER.to_owned());
                    self.push(
                        event_id,
                        time,
                        "assistant_message",
                        "assistant",
                        text,
                        "completed",
                    );
                }
                "toolCall" => {
                    let name = non_blank(&block["name"]).unwrap_or("tool");
                    let call = block["id"].as_str().unwrap_or_default();
                    let arguments = match &block["arguments"] {
                        Value::Null => None,
                        Value::String(text) => Some(text.clone()),
                        other => Some(format!("{other:#}")),
                    };
                    let at = self.list.len();
                    let event = self.push(
                        event_id,
                        time,
                        "tool_call",
                        name,
                        Some(name.to_owned()),
                        call_status,
                    );
                    event.call_id = (!call.is_empty()).then(|| call.to_owned());
                    event.detail = arguments
                        .filter(|arguments| !arguments.trim().is_empty())
                        .map(clip_event_text);
                    if call_status == "running" {
                        self.open.push((call.to_owned(), at));
                    }
                }
                _ => {}
            }
        }
        if stop == "error" {
            let detail = non_blank(&message["errorMessage"]).unwrap_or("Pi 未记录错误详情");
            let title = Some("模型请求失败".to_owned());
            self.push(
                format!("{id}/error"),
                time,
                "failure",
                "assistant",
                title,
                "failed",
            )
            .detail = Some(clip_event_text(detail));
        }
    }

    fn tool_result(&mut self, id: &str, time: &Option<String>, message: &Value) {
        let call = message["toolCallId"].as_str().unwrap_or_default();
        let status = if message["isError"] == true {
            "failed"
        } else {
            "completed"
        };
        let mut name = non_blank(&message["toolName"]).map(str::to_owned);
        if let Some(slot) = self
            .open
            .iter()
            .position(|(open, _)| !call.is_empty() && open == call)
        {
            let (_, at) = self.open.remove(slot);
            self.list[at].status = Some(status.into());
            name = name.or_else(|| self.list[at].role.clone());
        }
        let name = name.unwrap_or_else(|| "tool".into());
        let mut result = content_text(&message["content"], true);
        if name == "edit" {
            if let Some(diff) = non_blank(&message["details"]["diff"]) {
                if !result.is_empty() {
                    result.push_str("\n\n");
                }
                result.push_str(diff);
            }
        }
        let event = self.push(
            id.to_owned(),
            time,
            "tool_result",
            &name,
            Some(name.clone()),
            status,
        );
        event.call_id = (!call.is_empty()).then(|| call.to_owned());
        event.result = (!result.trim().is_empty()).then(|| clip_event_text(result));
    }

    /// A `!command` the user ran directly, shown as one finished tool round.
    fn bash_execution(&mut self, id: &str, time: &Option<String>, message: &Value) {
        let status = if message["cancelled"] == true {
            "cancelled"
        } else if message["exitCode"].as_i64().is_some_and(|code| code != 0) {
            "failed"
        } else {
            "completed"
        };
        let call = format!("bash:{id}");
        let command = json!({"command": message["command"].as_str().unwrap_or_default()});
        let event = self.push(
            format!("{id}/call"),
            time,
            "tool_call",
            "bash",
            Some("bash".into()),
            status,
        );
        event.call_id = Some(call.clone());
        event.detail = Some(clip_event_text(format!("{command:#}")));
        let mut output = message["output"].as_str().unwrap_or_default().to_owned();
        if message["truncated"] == true {
            output.push_str("\n[输出已截断]");
        }
        let event = self.push(
            format!("{id}/result"),
            time,
            "tool_result",
            "bash",
            Some("bash".into()),
            status,
        );
        event.call_id = Some(call);
        event.result = (!output.trim().is_empty()).then(|| clip_event_text(output));
    }

    /// Content an extension injected for display, as a titled activity step.
    fn custom(&mut self, id: &str, time: &Option<String>, source: &Value) {
        let content = content_text(&source["content"], true);
        if source["display"] == false || content.trim().is_empty() {
            return;
        }
        let label = non_blank(&source["customType"]).unwrap_or("扩展消息");
        self.push(
            id.to_owned(),
            time,
            "system",
            "custom",
            Some(label.to_owned()),
            "completed",
        )
        .detail = Some(clip_event_text(content));
    }
}

struct Session {
    key: String,
    path: PathBuf,
    fold: Arc<Fold>,
}

/// The canonical session root, or `None` while it does not exist.
fn session_root(paths: &PiPaths) -> Result<Option<PathBuf>> {
    ensure!(paths.sessions.is_absolute(), "Pi 会话目录必须是绝对路径");
    match paths.sessions.canonicalize() {
        Ok(root) => Ok(root.is_dir().then_some(root)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("无法读取 Pi 会话目录"),
    }
}

/// Regular `.jsonl` files directly in the root (a flat custom directory) or
/// one directory below it (Pi's per-project layout). Links are not followed.
/// Also counts the directories and entries that could not be read, which may
/// hide sessions.
fn discover(root: &Path) -> Result<(Vec<(String, PathBuf)>, usize)> {
    fn jsonl(entry: &fs::DirEntry) -> Option<String> {
        let name = entry.file_name().into_string().ok()?;
        (entry.file_type().ok()?.is_file() && name.ends_with(".jsonl")).then_some(name)
    }
    let mut found = Vec::new();
    let mut unreadable = 0;
    for entry in fs::read_dir(root).context("无法读取 Pi 会话目录")? {
        let Ok(entry) = entry else {
            unreadable += 1;
            continue;
        };
        if let Some(name) = jsonl(&entry) {
            found.push((name, entry.path()));
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let Ok(directory) = entry.file_name().into_string() else {
                continue;
            };
            let children = match fs::read_dir(entry.path()) {
                Ok(children) => children,
                Err(error) => {
                    unreadable += usize::from(error.kind() != std::io::ErrorKind::NotFound);
                    continue;
                }
            };
            for child in children {
                let Ok(child) = child else {
                    unreadable += 1;
                    continue;
                };
                if let Some(name) = jsonl(&child) {
                    found.push((format!("{directory}/{name}"), child.path()));
                }
            }
        }
    }
    found.retain(|(key, _)| validate_session_key(key).is_ok());
    Ok((found, unreadable))
}

/// Whether reading a session failed for a reason other than the file being
/// gone or not being a Pi session at all.
fn unreadable_session(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() != std::io::ErrorKind::NotFound)
    })
}

fn locate(root: &Path, key: &str) -> Result<PathBuf> {
    validate_session_key(key)?;
    let path = root.join(key);
    ensure!(
        session_delete::within(root, &path) && FileStamp::of_nofollow(&path).is_some(),
        "未找到 Pi 会话：{key}"
    );
    Ok(path)
}

/// Every session below the root with its occupancy at one moment. Occupancy
/// of one session depends on its neighbours in the same working directory,
/// so it is always judged over the whole root.
struct Catalog {
    root: PathBuf,
    sessions: Vec<Session>,
    activities: Vec<SessionActivity>,
    /// Directories, entries, and session files that could not be read.
    unreadable: usize,
    /// See [`activity::Snapshot::wake_gaps`].
    wake_gaps: bool,
}

impl Catalog {
    /// `fresh` observes processes now, as every management action must;
    /// lists and reading may reuse a snapshot up to two seconds old.
    fn read(paths: &PiPaths, fresh: bool) -> Result<Option<Self>> {
        let Some(root) = session_root(paths)? else {
            return Ok(None);
        };
        let (found, mut unreadable) = discover(&root)?;
        let sessions: Vec<Session> = found
            .into_iter()
            .filter_map(|(key, path)| match cached_fold(&path) {
                Ok(fold) => Some(Session { key, path, fold }),
                Err(error) => {
                    unreadable += usize::from(unreadable_session(&error));
                    None
                }
            })
            .collect();
        let snapshot = if fresh {
            activity::Snapshot::capture(paths)
        } else {
            activity::Snapshot::capture_readonly(paths)
        };
        // Working directories and write times only matter for attributing
        // processes that did not register themselves.
        let attribute = snapshot.has_pi_processes();
        let mut canonical: HashMap<&str, PathBuf> = HashMap::new();
        let facts: Vec<SessionFacts> = sessions
            .iter()
            .map(|session| {
                let cwd = session.fold.cwd.as_str();
                SessionFacts {
                    path: session.path.clone(),
                    session_id: session.fold.id.clone(),
                    cwd: (attribute && !cwd.is_empty()).then(|| {
                        canonical
                            .entry(cwd)
                            .or_insert_with(|| {
                                Path::new(cwd)
                                    .canonicalize()
                                    .unwrap_or_else(|_| PathBuf::from(cwd))
                            })
                            .clone()
                    }),
                    modified_ms: attribute.then(|| modified_millis(&session.path)).flatten(),
                }
            })
            .collect();
        let activities = snapshot.assess(&root, &facts);
        Ok(Some(Self {
            root,
            sessions,
            activities,
            unreadable,
            wake_gaps: snapshot.wake_gaps(),
        }))
    }

    fn require(paths: &PiPaths, fresh: bool, key: &str) -> Result<(Self, usize)> {
        validate_session_key(key)?;
        let catalog =
            Self::read(paths, fresh)?.with_context(|| format!("未找到 Pi 会话：{key}"))?;
        let at = catalog
            .sessions
            .iter()
            .position(|session| session.key == key)
            .with_context(|| format!("未找到 Pi 会话：{key}"))?;
        Ok((catalog, at))
    }

    fn summary(&self, at: usize) -> ProviderSessionSummary {
        let session = &self.sessions[at];
        let activity = &self.activities[at];
        let fold = &session.fold;
        let status = match &activity.registration {
            Some(registration) if registration.prompt.is_some() => "waiting",
            Some(registration) if registration.is_running() => "running",
            None if fold.tail == Tail::Open && activity.occupancy == Occupancy::Open => "running",
            _ if fold.tail == Tail::Failed => "failed",
            _ => "idle",
        };
        let rename_block_reason = if fold.version < MANAGED_VERSION {
            Some("旧版 Pi 会话格式（v1-v2）为只读，不支持改名".to_owned())
        } else if fold.version > MANAGED_VERSION {
            Some(format!("暂不支持为 v{} 格式的 Pi 会话改名", fold.version))
        } else if fold.read_error.is_some() {
            Some("会话文件未能完整读取，不支持改名".to_owned())
        } else if !fold.ends_with_newline {
            Some("会话文件的最后一条记录尚未写完，请稍后再改名".to_owned())
        } else {
            activity.block_reason("改名")
        };
        let delete_block_reason = activity.block_reason("删除");
        ProviderSessionSummary {
            storage_size: None,
            id: fold.id.clone(),
            session_key: session.key.clone(),
            title: title(fold),
            workspace_root: crate::workspace_root::resolve_workspace_root(&fold.cwd),
            cwd: fold.cwd.clone(),
            path: session.path.clone(),
            archived: false,
            updated_at: fold
                .updated_ms
                .or_else(|| modified_millis(&session.path))
                .and_then(rfc3339),
            message_count: fold.message_count,
            last_message: fold.last_message.clone(),
            status: status.into(),
            format_version: format!("pi-v{}", fold.version),
            can_rename: rename_block_reason.is_none(),
            rename_block_reason,
            can_archive: false,
            archive_block_reason: Some("Pi 不支持归档".into()),
            can_delete: delete_block_reason.is_none(),
            delete_block_reason,
            read_error: fold.read_error.clone(),
            read_warning: fold.read_warning.clone(),
        }
    }

    fn summary_with_storage(&self, at: usize) -> ProviderSessionSummary {
        let mut summary = self.summary(at);
        summary.storage_size = Some(session_storage::file_size(&self.root, &summary.path));
        summary
    }
}

/// The session name, else the start of the first user message, else the id.
fn title(fold: &Fold) -> String {
    fold.name
        .clone()
        .or_else(|| {
            fold.first_user_text
                .as_deref()
                .map(|text| clip_chars(text, 60))
        })
        .unwrap_or_else(|| fold.id.clone())
}

fn modified_millis(path: &Path) -> Option<i64> {
    let modified = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(jiff::Timestamp::try_from(modified).ok()?.as_millisecond())
}

pub fn list_sessions(
    paths: &PiPaths,
    request: &ProviderListRequest,
) -> Result<Vec<ProviderSessionSummary>> {
    list(paths, request, true)
}

pub(crate) fn list_sessions_without_storage(
    paths: &PiPaths,
    request: &ProviderListRequest,
) -> Result<Vec<ProviderSessionSummary>> {
    list(paths, request, false)
}

fn list(
    paths: &PiPaths,
    request: &ProviderListRequest,
    with_storage: bool,
) -> Result<Vec<ProviderSessionSummary>> {
    // Pi has no archive, so the archived view is always empty.
    let Some(catalog) = Catalog::read(paths, false)?.filter(|_| request.archived != Some(true))
    else {
        return Ok(Vec::new());
    };
    let mut items: Vec<_> = (0..catalog.sessions.len())
        .map(|at| catalog.summary(at))
        .filter(|item| matches_query(item, request.q.as_deref()))
        .collect();
    items.sort_by_cached_key(|item| {
        (
            std::cmp::Reverse(crate::timestamps::sort_key_nanos(
                item.updated_at.as_deref(),
            )),
            item.session_key.clone(),
        )
    });
    items.truncate(request.limit.unwrap_or(200).clamp(1, 1000));
    if with_storage {
        for item in &mut items {
            item.storage_size = Some(session_storage::file_size(&catalog.root, &item.path));
        }
    }
    Ok(items)
}

pub fn session_summary(paths: &PiPaths, key: &str) -> Result<ProviderSessionSummary> {
    let (catalog, at) = Catalog::require(paths, false, key)?;
    Ok(catalog.summary_with_storage(at))
}

pub(crate) fn session_summary_without_storage(
    paths: &PiPaths,
    key: &str,
) -> Result<ProviderSessionSummary> {
    let (catalog, at) = Catalog::require(paths, false, key)?;
    Ok(catalog.summary(at))
}

pub fn session_detail(
    paths: &PiPaths,
    request: &ProviderDetailRequest,
) -> Result<ProviderSessionDetail> {
    ensure!(request.agent_id.is_none(), "Pi 没有子智能体详情");
    let (catalog, at) = Catalog::require(paths, false, &request.session_key)?;
    let session = &catalog.sessions[at];
    let snapshot = cached_events(&session.path)?;
    let mut detail =
        paginate_provider_detail(catalog.summary_with_storage(at), &snapshot, request)?;
    if let Some(history) = &mut detail.history {
        history.epoch = format!("{}#{}", history.epoch, history_epoch(session));
    }
    Ok(detail)
}

/// Changes when a reader has to drop the events it holds instead of merging:
/// the active branch moved to another fork, the format was upgraded, or a
/// different file now has the session's name. Appends keep it.
fn history_epoch(session: &Session) -> String {
    #[cfg(unix)]
    let inode = FileStamp::of_nofollow(&session.path).map_or(0, |stamp| stamp.identity.1);
    #[cfg(not(unix))]
    let inode = 0;
    format!("{inode}:{}", session.fold.branch_epoch)
}

pub fn read_attachment(
    paths: &PiPaths,
    request: &crate::user_message::SessionAttachmentRequest,
) -> Result<crate::user_message::SessionAttachmentResponse> {
    let root = session_root(paths)?.context("会话消息已变化或不存在，请刷新会话")?;
    let path = locate(&root, &request.session_key)?;
    let cwd = cached_fold(&path)?.cwd.clone();
    let mut message = cached_events(&path)?
        .events
        .iter()
        .filter_map(|event| event.user_message.as_ref())
        .find(|message| message.id == request.message_id)
        .cloned()
        .context("会话消息已变化或不存在，请刷新会话")?;
    message.refresh_files((!cwd.is_empty()).then_some(cwd.as_str()));
    message.read_attachment(&request.attachment_id)
}

pub fn load_all_events(paths: &PiPaths, key: &str) -> Result<Arc<Vec<ProviderHistoryEvent>>> {
    let root = session_root(paths)?.with_context(|| format!("未找到 Pi 会话：{key}"))?;
    Ok(cached_events(&locate(&root, key)?)?.events.clone())
}

/// Active-branch facts of one session for the notification scanner, cached
/// until the file changes.
pub(crate) fn branch_state(paths: &PiPaths, key: &str) -> Result<Arc<BranchState>> {
    let root = session_root(paths)?.with_context(|| format!("未找到 Pi 会话：{key}"))?;
    let path = locate(&root, key)?;
    BRANCH_CACHE.read(
        &path,
        |state, _| {
            (std::mem::size_of::<BranchState>()
                + state.entries.capacity() * std::mem::size_of::<BranchEntry>()
                + state
                    .entries
                    .iter()
                    .map(|entry| entry.id.capacity())
                    .sum::<usize>()
                + state.identity.capacity()
                + state.session_id.capacity()
                + state.cwd.capacity()
                + string_bytes(&[
                    &state.leaf_id,
                    &state.last_assistant_text,
                    &state.read_error,
                ])) as u64
        },
        || load(&path).map(|(_, branch)| branch),
    )
}

/// One session as the notification scanner sees it, from one catalog read.
pub(crate) struct NotificationSource {
    pub key: String,
    pub id: String,
    pub title: String,
    pub cwd: String,
    /// Entries in the whole file, the header excluded.
    pub record_count: usize,
    pub path: PathBuf,
    pub modified_ms: Option<i64>,
    pub activity: SessionActivity,
}

/// Every readable session with its occupancy, how many directories or
/// session files could not be read (a source missing for that reason is not
/// proof that it is gone), and whether a Pi run could end without waking the
/// monitor. `fresh` observes processes now; otherwise a snapshot up to two
/// seconds old may be reused.
pub(crate) fn notification_sources(
    paths: &PiPaths,
    fresh: bool,
) -> Result<(Vec<NotificationSource>, usize, bool)> {
    let Some(catalog) = Catalog::read(paths, fresh)? else {
        // A running `pi` process creates the root with its first session.
        let snapshot = if fresh {
            activity::Snapshot::capture(paths)
        } else {
            activity::Snapshot::capture_readonly(paths)
        };
        return Ok((Vec::new(), 0, snapshot.wake_gaps()));
    };
    let sources = catalog
        .sessions
        .into_iter()
        .zip(catalog.activities)
        .map(|(session, activity)| NotificationSource {
            id: session.fold.id.clone(),
            title: title(&session.fold),
            cwd: session.fold.cwd.clone(),
            record_count: session.fold.record_count,
            modified_ms: modified_millis(&session.path),
            key: session.key,
            path: session.path,
            activity,
        })
        .collect();
    Ok((sources, catalog.unreadable, catalog.wake_gaps))
}

/// The session that a live status registration names for `session_id`,
/// read on its own: the extension's wake-up names one session, so neither
/// the directory listing nor any other session file is read. `None` when no
/// live registration of this account names it inside the session root, or
/// the file holds another session; the caller then reads the catalog.
pub(crate) fn registered_notification_source(
    paths: &PiPaths,
    session_id: &str,
) -> Result<Option<NotificationSource>> {
    let Some(root) = session_root(paths)? else {
        return Ok(None);
    };
    let snapshot = activity::Snapshot::capture(paths);
    let Some(key) = snapshot
        .registered_session_file(&root, session_id)
        .and_then(|file| file.strip_prefix(&root).ok())
        .and_then(Path::to_str)
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    let Ok(path) = locate(&root, &key) else {
        return Ok(None);
    };
    let fold = cached_fold(&path)?;
    if fold.id != session_id {
        return Ok(None);
    }
    Ok(lone_source(&root, &snapshot, key, path, &fold)
        .filter(|source| source.activity.registration.is_some()))
}

/// The session file at `key`, read on its own for the delivery queue's
/// recheck of one queued event: neither the directory listing nor any other
/// session file is read, and processes are observed now. `None` when the
/// file is gone, is not one the catalog would list, or holds another session
/// than `session_id`; an error when it cannot be read, which is no proof
/// that it is gone.
pub(crate) fn keyed_notification_source(
    paths: &PiPaths,
    key: &str,
    session_id: &str,
) -> Result<Option<NotificationSource>> {
    let Some(root) = session_root(paths)? else {
        return Ok(None);
    };
    if validate_session_key(key).is_err() {
        return Ok(None);
    }
    if let Err(error) = fs::symlink_metadata(root.join(key)) {
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).context("无法读取 Pi 会话文件");
    }
    // Links, and files below a linked directory, are not listed either.
    let Ok(path) = locate(&root, key) else {
        return Ok(None);
    };
    let fold = match cached_fold(&path) {
        Ok(fold) => fold,
        Err(error) if unreadable_session(&error) => return Err(error),
        Err(_) => return Ok(None),
    };
    if fold.id != session_id {
        return Ok(None);
    }
    let snapshot = activity::Snapshot::capture(paths);
    Ok(lone_source(&root, &snapshot, key.to_owned(), path, &fold))
}

/// One session with its occupancy, judged without the other sessions of the
/// root. They only decide whether an unregistered process in the same
/// directory counts as holding this session or as possibly holding it; both
/// keep it from being inactive, which is all its notifications depend on.
fn lone_source(
    root: &Path,
    snapshot: &activity::Snapshot,
    key: String,
    path: PathBuf,
    fold: &Fold,
) -> Option<NotificationSource> {
    let attribute = snapshot.has_pi_processes();
    let cwd = fold.cwd.as_str();
    let facts = SessionFacts {
        path: path.clone(),
        session_id: fold.id.clone(),
        cwd: (attribute && !cwd.is_empty()).then(|| {
            Path::new(cwd)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(cwd))
        }),
        modified_ms: attribute.then(|| modified_millis(&path)).flatten(),
    };
    let activity = snapshot.assess(root, &[facts]).pop()?;
    Some(NotificationSource {
        id: fold.id.clone(),
        title: title(fold),
        cwd: fold.cwd.clone(),
        record_count: fold.record_count,
        modified_ms: modified_millis(&path),
        key,
        path,
        activity,
    })
}

/// Pi stores a name as one trimmed line. Other control characters would
/// garble its session selector.
fn normalize_title(raw: &str) -> Result<String> {
    let mut title = String::with_capacity(raw.len());
    let mut in_break = false;
    for ch in raw.chars() {
        let line_break = matches!(ch, '\r' | '\n');
        if line_break && !in_break {
            title.push(' ');
        } else if !ch.is_control() {
            title.push(ch);
        }
        in_break = line_break;
    }
    let title = title.trim();
    ensure!(!title.is_empty(), "会话名称不能为空");
    ensure!(
        title.chars().count() <= MAX_TITLE_CHARS,
        "会话名称不能超过 {MAX_TITLE_CHARS} 个字符"
    );
    Ok(title.to_owned())
}

/// Renames by appending the `session_info` entry Pi's own selector writes
/// (`SessionManager.appendSessionInfo`): child of the current leaf, read back
/// by Pi as the latest name on its next load.
pub fn rename_session(
    paths: &PiPaths,
    key: &str,
    raw_title: &str,
) -> Result<ProviderSessionSummary> {
    let title = normalize_title(raw_title)?;
    let (catalog, at) = Catalog::require(paths, true, key)?;
    if let Some(reason) = catalog.activities[at].block_reason("改名") {
        bail!(reason);
    }
    let path = &catalog.sessions[at].path;
    let before = FileStamp::read_regular_nofollow(path, "Pi 会话必须是普通文件")?;
    let index = read_index(&mut open_regular_nofollow(path)?)?.context("不是 Pi 会话文件")?;
    ensure!(
        index.header.version == MANAGED_VERSION,
        "仅支持为 v3 格式的 Pi 会话改名"
    );
    ensure!(
        index.read_error.is_none(),
        "会话文件未能完整读取，不支持改名"
    );
    ensure!(
        index.ends_with_newline,
        "会话文件的最后一条记录尚未写完，请稍后再改名"
    );
    // Same shape as Pi's `generateId`: eight hex digits unless they collide.
    let id = (0..100)
        .map(|_| uuid::Uuid::new_v4().simple().to_string()[..8].to_owned())
        .find(|id| !index.by_id.contains_key(id))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let leaf = index.entries.last().map(|entry| entry.id.as_str());
    let timestamp = format!("{:.3}", jiff::Timestamp::now());
    // Written field by field to keep Pi's key order.
    let line = format!(
        "{{\"type\":\"session_info\",\"id\":{},\"parentId\":{},\"timestamp\":{},\"name\":{}}}\n",
        serde_json::to_string(&id)?,
        serde_json::to_string(&leaf)?,
        serde_json::to_string(&timestamp)?,
        serde_json::to_string(&title)?,
    );
    let mut options = OpenOptions::new();
    options.append(true);
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).context("无法写入 Pi 会话文件")?;
    let opened = file.metadata().context("无法核验 Pi 会话文件状态")?;
    ensure!(
        opened.is_file() && FileStamp::from_metadata(&opened) == before,
        "Pi 会话已变化，请刷新后重试"
    );
    file.write_all(line.as_bytes())?;
    file.sync_all()?;
    drop(file);
    session_summary(paths, key)
}

/// Identifies one state of a session file between a preview and its execution.
fn fingerprint(key: &str, path: &Path) -> Result<String> {
    let stamp = FileStamp::read_regular_nofollow(path, "Pi 会话必须是普通文件")?;
    let modified = stamp
        .modified
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default();
    Ok(crate::sha256_hex(format!(
        "pi:v1\0{key}\0{}\0{}\0{}\0{}\0{}",
        stamp.identity.0,
        stamp.identity.1,
        stamp.len,
        modified.as_secs(),
        modified.subsec_nanos()
    )))
}

pub fn preview_delete_batch(paths: &PiPaths, keys: &[String]) -> Vec<Result<SessionBatchItem>> {
    let catalog = Catalog::read(paths, true);
    keys.iter()
        .map(|key| {
            validate_session_key(key)?;
            let catalog = catalog
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            let (catalog, at) = catalog
                .as_ref()
                .and_then(|catalog| {
                    let at = catalog.sessions.iter().position(|s| s.key == *key)?;
                    Some((catalog, at))
                })
                .with_context(|| format!("未找到 Pi 会话：{key}"))?;
            if let Some(reason) = catalog.activities[at].block_reason("删除") {
                bail!(reason);
            }
            let summary = catalog.summary(at);
            let (_, bytes) = session_delete::size(std::slice::from_ref(&summary.path));
            Ok(SessionBatchItem {
                fingerprint: Some(fingerprint(key, &summary.path)?),
                session_key: summary.session_key,
                id: summary.id,
                title: summary.title,
                paths: vec![summary.path],
                bytes,
                allowed: true,
                reason: None,
                descendants: Vec::new(),
                warnings: Vec::new(),
            })
        })
        .collect()
}

/// Removes one session file, then its project directory if that left it empty.
fn remove_session(root: &Path, path: &Path) -> Outcome {
    let mut outcome = Outcome::default();
    if outcome.remove_strict(path) {
        if let Some(directory) = path.parent().filter(|directory| *directory != root) {
            let _ = fs::remove_dir(directory);
        }
    }
    outcome.finish();
    outcome
}

/// How long one catalog serves the items of a batch before sessions and
/// processes are observed again.
const BATCH_CATALOG_TTL: std::time::Duration = std::time::Duration::from_secs(1);

/// One catalog shared by the items of a delete or cleanup batch. Each item is
/// still judged against a process observation at most a second old, without
/// rescanning every session and the process table for every item.
pub struct DeleteBatch<'a> {
    paths: &'a PiPaths,
    catalog: Option<(Option<Catalog>, std::time::Instant)>,
}

impl<'a> DeleteBatch<'a> {
    pub fn new(paths: &'a PiPaths) -> Self {
        Self {
            paths,
            catalog: None,
        }
    }

    fn require(&mut self, key: &str) -> Result<(&Catalog, usize)> {
        validate_session_key(key)?;
        let stale = |catalog: &Option<(Option<Catalog>, std::time::Instant)>| {
            catalog.as_ref().is_none_or(|(read, at)| {
                at.elapsed() >= BATCH_CATALOG_TTL
                    || read
                        .as_ref()
                        .is_none_or(|read| !read.sessions.iter().any(|s| s.key == key))
            })
        };
        // A session the shared catalog does not know yet gets one fresh look.
        if stale(&self.catalog) {
            self.catalog = Some((Catalog::read(self.paths, true)?, std::time::Instant::now()));
        }
        let catalog = self
            .catalog
            .as_ref()
            .and_then(|(catalog, _)| catalog.as_ref())
            .with_context(|| format!("未找到 Pi 会话：{key}"))?;
        let at = catalog
            .sessions
            .iter()
            .position(|session| session.key == key)
            .with_context(|| format!("未找到 Pi 会话：{key}"))?;
        Ok((catalog, at))
    }

    /// Whether the session file is certainly gone.
    fn gone(&self, key: &str) -> Result<bool> {
        validate_session_key(key)?;
        Ok(match session_root(self.paths)? {
            None => true,
            Some(root) => fs::symlink_metadata(root.join(key))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
        })
    }

    /// Deletes one session. Occupancy is judged again here, whatever the
    /// preview said: Pi would recreate a deleted file it still holds as a
    /// headerless stub. A file that is already gone counts as deleted.
    pub fn delete(&mut self, key: &str) -> Result<SessionBatchItemResult> {
        let deleted = |residuals: Vec<String>| {
            let deleted = residuals.is_empty();
            SessionBatchItemResult {
                session_key: key.to_owned(),
                status: if deleted { "succeeded" } else { "failed" }.into(),
                message: (!deleted).then(|| "Pi 会话文件未能删除".into()),
                deleted_ids: if deleted {
                    vec![key.to_owned()]
                } else {
                    Vec::new()
                },
                residuals,
            }
        };
        if self.gone(key)? {
            return Ok(deleted(Vec::new()));
        }
        let (catalog, at) = self.require(key)?;
        if let Some(reason) = catalog.activities[at].block_reason("删除") {
            bail!(reason);
        }
        let path = locate(&catalog.root, key)?;
        Ok(deleted(remove_session(&catalog.root, &path).residuals))
    }
}

/// Deletes one session; see [`DeleteBatch::delete`].
pub fn execute_batch_item(paths: &PiPaths, key: &str) -> Result<SessionBatchItemResult> {
    DeleteBatch::new(paths).delete(key)
}

/// Empty means every line was read: a corrupt line or an unfinished last
/// line may be the very message that makes the session worth keeping.
fn is_empty_residue(session: &Session, activity: &SessionActivity) -> bool {
    let fold = &session.fold;
    !fold.has_conversation
        && fold.read_error.is_none()
        && fold.read_warning.is_none()
        && fold.ends_with_newline
        && activity.occupancy == Occupancy::Inactive
}

/// Sessions with a valid header but no user or assistant message anywhere in
/// the file, not held by any Pi process: summary, preview fingerprint, bytes.
pub(crate) fn find_empty_inactive_sessions(
    paths: &PiPaths,
) -> Result<Vec<(ProviderSessionSummary, String, u64)>> {
    let Some(catalog) = Catalog::read(paths, true)? else {
        return Ok(Vec::new());
    };
    Ok((0..catalog.sessions.len())
        .filter(|&at| is_empty_residue(&catalog.sessions[at], &catalog.activities[at]))
        .filter_map(|at| {
            let summary = catalog.summary(at);
            let fingerprint = fingerprint(&summary.session_key, &summary.path).ok()?;
            let (_, bytes) = session_delete::size(std::slice::from_ref(&summary.path));
            Some((summary, fingerprint, bytes))
        })
        .collect())
}

pub(crate) fn empty_cleanup_block_reason(paths: &PiPaths, key: &str) -> Option<String> {
    let (catalog, at) = Catalog::require(paths, true, key).ok()?;
    catalog.activities[at].block_reason("清理")
}

pub(crate) struct EmptyCleanupRequest {
    pub key: String,
    pub confirmed: bool,
    pub fingerprint: String,
}

pub(crate) struct EmptyCleanupResult {
    pub deleted: bool,
    pub bytes: u64,
    pub residuals: Vec<String>,
}

/// Deletes previewed empty sessions. Each one is checked again right before
/// removal: still unoccupied, still empty, and unchanged since the preview.
pub(crate) fn execute_empty_cleanup_batch(
    paths: &PiPaths,
    requests: Vec<EmptyCleanupRequest>,
) -> Vec<Result<EmptyCleanupResult>> {
    let mut batch = DeleteBatch::new(paths);
    requests
        .into_iter()
        .map(|request| {
            ensure!(request.confirmed, "Pi 清理需要明确确认");
            let expected = request.fingerprint.trim();
            ensure!(!expected.is_empty(), "Pi 清理缺少预览指纹，请重新预览");
            let (catalog, at) = batch
                .require(&request.key)
                .context("Pi 会话文件已不存在，请重新预览")?;
            if let Some(reason) = catalog.activities[at].block_reason("清理") {
                bail!(reason);
            }
            let session = &catalog.sessions[at];
            ensure!(
                is_empty_residue(session, &catalog.activities[at]),
                "Pi 会话已有对话内容，请重新预览"
            );
            ensure!(
                fingerprint(&request.key, &session.path)? == expected,
                "Pi 会话已变化，请重新预览"
            );
            let outcome = remove_session(&catalog.root, &session.path);
            Ok(EmptyCleanupResult {
                deleted: outcome.residuals.is_empty(),
                bytes: outcome.bytes,
                residuals: outcome.residuals,
            })
        })
        .collect()
}
