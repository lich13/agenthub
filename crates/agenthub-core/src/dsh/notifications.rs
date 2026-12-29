//! Read-only v4 event folding. Compressed logs append independent Zstandard frames.
use super::*;
use crate::native_probe::{
    self, BackgroundWork, NativeProvider, NativeScan, NativeStreamSnapshot, NativeTurnEvent,
};
use std::{
    collections::VecDeque,
    io::{Seek, SeekFrom},
};

const FILE_LIMIT: u64 = 128 * 1024 * 1024;
const LINE_LIMIT: usize = 8 * 1024 * 1024;
const EVENT_LIMIT: usize = 1024;
static CACHE: crate::lru::ByteBoundedLru<Cached> =
    crate::lru::ByteBoundedLru::new(usize::MAX, crate::resource_limits::NATIVE_PROBE_CACHE_BYTES);

struct Cached {
    path: PathBuf,
    stamp: FileStamp,
    identity: String,
    offset: u64,
    anchor: [u8; 32],
    state: State,
    bytes: usize,
    last_accessed: std::time::Instant,
}

pub(crate) fn evict_idle_cache(max_idle: std::time::Duration) {
    CACHE.evict_idle(
        max_idle,
        |entry| entry.last_accessed,
        |entry| entry.bytes as u64,
    );
}
#[derive(Default)]
struct State {
    header: Option<Value>,
    next_seq: u64,
    inherited: u64,
    open_turn: Option<u64>,
    last_text: String,
    title: String,
    timed: bool,
    pending: BTreeMap<String, (NativeTurnEvent, bool, bool)>,
    events: VecDeque<NativeTurnEvent>,
    /// This session's own shell commands that have not settled.
    commands: BTreeSet<String>,
    /// When the last of them settled.
    settled_ms: Option<i64>,
    /// Position of the last turn start or message a person sent.
    resumed: u64,
}

fn text(value: &Value) -> String {
    let s = value.as_str().map(str::to_owned).unwrap_or_else(|| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    });
    crate::security::redact_output(&s)
        .chars()
        .take(1200)
        .collect()
}
fn question_body(args: &Value) -> Result<String> {
    let args = if let Some(s) = args.as_str() {
        serde_json::from_str(s)?
    } else {
        args.clone()
    };
    let questions = args["questions"]
        .as_array()
        .context("invalid DSH questions")?;
    ensure!(!questions.is_empty(), "empty DSH questions");
    let body = questions
        .iter()
        .map(|q| q["question"].as_str().context("invalid DSH question"))
        .collect::<Result<Vec<_>>>()?
        .join("\n");
    Ok(text(&Value::String(body)))
}
fn pending_result(content: &Value) -> bool {
    content
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["type"] == "text")
        .and_then(|b| b["text"].as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .is_some_and(|v| v["pending"] == true)
}
impl State {
    fn consume(&mut self, line: &[u8]) -> Result<()> {
        let row: Value = serde_json::from_slice(line).context("invalid DSH event")?;
        if self.header.is_none() {
            ensure!(
                row["type"] == "session" && row["version"] == 4,
                "unsupported DSH format"
            );
            valid_id(row["id"].as_str().context("missing DSH identity")?)?;
            ensure!(
                row.get("origin").is_none() || row["origin"] == "subagent",
                "unknown DSH origin"
            );
            self.inherited = if row["isSeeded"] == true {
                row["inheritedEventCount"]
                    .as_u64()
                    .context("missing DSH inherited boundary")?
            } else {
                0
            };
            self.header = Some(row);
            return Ok(());
        }
        let seq = row["seq"].as_u64().context("missing DSH sequence")?;
        ensure!(seq < 200_000, "DSH source exceeds record limit");
        ensure!(seq == self.next_seq, "DSH sequence changed");
        self.next_seq = seq.checked_add(1).context("invalid DSH sequence")?;
        if seq < self.inherited {
            return Ok(());
        }
        let kind = row["type"].as_str().context("missing DSH event type")?;
        let data = &row["data"];
        let turn = data["turn"].as_u64();
        let make = |category: &str, identity: String, body: String| -> Result<NativeTurnEvent> {
            Ok(NativeTurnEvent {
                prompt_id: None,
                position: seq + 1,
                turn_id: identity,
                kind: category.into(),
                body,
                timestamp_ms: native_probe::timestamp(&row["time"])
                    .context("missing DSH event time")?,
                background: false,
            })
        };
        match kind {
            "turn/start" => {
                let turn = turn.context("missing DSH turn")?;
                ensure!(self.open_turn.is_none(), "overlapping DSH turns");
                self.open_turn = Some(turn);
                self.resumed = seq + 1;
                self.last_text.clear();
                self.events.retain(|e| e.kind != "failure");
            }
            "user/message" => {
                self.events.retain(|e| e.kind != "failure");
                let source = data["source"]["kind"].as_str();
                // DSH adds context, skills and job results as user messages too.
                if matches!(source, None | Some("user" | "user-question-reply")) {
                    self.resumed = seq + 1;
                }
                if source == Some("user-question-reply") {
                    if let Some(id) = data["source"]["callId"].as_str() {
                        self.pending.remove(&format!("question:{id}"));
                    }
                }
            }
            "step/start" | "llm/retry-started" => {
                self.events.retain(|e| e.kind != "failure");
            }
            "assistant/message" if turn == self.open_turn && turn.is_some() => {
                let body = text(&data["message"]["content"]);
                if !body.trim().is_empty() {
                    self.last_text = body;
                }
            }
            "session/title" => {
                self.title = text(&data["title"]);
            }
            "request/header" => {
                self.timed = data["header"]["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| {
                        t["name"] == "ask_user_question"
                            && t["parameters"]["properties"].get("timeout").is_some()
                    });
            }
            "tool/call" if data["name"] == "ask_user_question" => {
                let turn = turn
                    .filter(|value| Some(*value) == self.open_turn)
                    .context("DSH question outside turn")?;
                let id = data["callId"]
                    .as_str()
                    .context("missing DSH question identity")?;
                let event = make(
                    "reply_needed",
                    format!("turn:{turn}:question:{id}"),
                    question_body(&data["arguments"])?,
                )?;
                self.pending
                    .insert(format!("question:{id}"), (event, self.timed, false));
            }
            "tool/result" => {
                if let Some(id) = data["message"]["toolCallId"].as_str() {
                    let key = format!("question:{id}");
                    let continued = self.pending.get(&key).is_some_and(|(_, timed, _)| *timed)
                        && (pending_result(&data["message"]["content"])
                            || data["error"]["code"] == "TOOL_OUTCOME_UNKNOWN");
                    if continued {
                        if let Some((_, _, was_continued)) = self.pending.get_mut(&key) {
                            *was_continued = true;
                        }
                    } else {
                        self.pending.remove(&key);
                    }
                }
            }
            "tool/ptc-dispatch"
                if data["name"] == "ask_user_question"
                    && data["isError"] != true
                    && pending_result(&data["content"]) =>
            {
                let id = data["subCallId"]
                    .as_str()
                    .context("missing DSH question identity")?;
                let turn = self.open_turn.context("DSH question outside turn")?;
                let event = make(
                    "reply_needed",
                    format!("turn:{turn}:question:{id}"),
                    question_body(&data["arguments"])?,
                )?;
                self.pending
                    .insert(format!("question:{id}"), (event, true, true));
            }
            "approval/asked" => {
                let turn = self.open_turn.context("DSH approval outside turn")?;
                let id = data["id"]
                    .as_str()
                    .context("missing DSH approval identity")?;
                let body = if let Some(reason) = data["reason"].as_str().filter(|s| !s.is_empty()) {
                    text(&Value::String(reason.into()))
                } else {
                    "工具操作需要授权，请打开 DSH 处理。".into()
                };
                let event = make("authorization", format!("turn:{turn}:approval:{id}"), body)?;
                self.pending
                    .insert(format!("approval:{id}"), (event, false, false));
            }
            "approval/decided" => {
                let id = data["id"]
                    .as_str()
                    .context("missing DSH approval identity")?;
                self.pending.remove(&format!("approval:{id}"));
            }
            // Subagents and other tools register jobs as well; only a shell
            // command of this session is work its completion waits for.
            "job/registered" => {
                let own = self
                    .header
                    .as_ref()
                    .is_some_and(|header| header["id"] == data["owner"]);
                if own && data["kind"] == "bash" {
                    if let Some(id) = data["jobId"].as_str() {
                        self.commands.insert(id.to_owned());
                    }
                }
            }
            "job/settled" => {
                if data["jobId"]
                    .as_str()
                    .is_some_and(|id| self.commands.remove(id))
                {
                    self.settled_ms = native_probe::timestamp(&data["finishedAt"])
                        .or_else(|| native_probe::timestamp(&row["time"]))
                        .max(self.settled_ms);
                }
            }
            "turn/end" => {
                let turn = turn
                    .filter(|value| Some(*value) == self.open_turn)
                    .context("unmatched DSH turn end")?;
                self.open_turn = None;
                self.pending.retain(|_, (_, _, continued)| *continued);
                let reason = data["reason"]["kind"]
                    .as_str()
                    .context("missing DSH turn outcome")?;
                let event = match reason {
                    "completed" => Some(NativeTurnEvent {
                        background: !self.commands.is_empty(),
                        ..make("completion", format!("turn:{turn}"), self.last_text.clone())?
                    }),
                    "error" | "max-tokens" => Some(make(
                        "failure",
                        format!("turn:{turn}"),
                        "主回合未能完成，请打开 DSH 查看详情。".into(),
                    )?),
                    "aborted" | "blocked" => None,
                    _ => anyhow::bail!("unknown DSH turn outcome"),
                };
                if let Some(event) = event {
                    self.events.push_back(event);
                }
                while self.events.len() > EVENT_LIMIT {
                    self.events.pop_front();
                }
            }
            // Released v4 events that do not alter these four notification states.
            "action-cards/decision"
            | "agent-preset/selected"
            | "agent/inbox/spliced"
            | "approval/policy"
            | "assistant/attempt"
            | "assistant/message"
            | "command/done"
            | "command/run"
            | "compaction/end"
            | "compaction/prune"
            | "compaction/start"
            | "compaction/summary"
            | "deliverables/presented"
            | "developer/message"
            | "environment/change"
            | "feedback/message-delete"
            | "feedback/message-put"
            | "feedback/record"
            | "goal/change"
            | "hook/invoked"
            | "hook/result"
            | "image/offload"
            | "llm/retry"
            | "model/selection"
            | "permission/preset"
            | "plan/mode"
            | "request/context"
            | "sandbox/mode"
            | "schedule/change"
            | "session-log-deepseek/delivery-accepted"
            | "session/end-seed"
            | "session/title-llm-request"
            | "step/end"
            | "subagent/catalog"
            | "subagent/descriptor"
            | "subagent/model-selection-policy"
            | "system/message"
            | "team/member"
            | "team/message/delivered"
            | "team/message/queued"
            | "team/mode"
            | "team/task"
            | "todo/write"
            | "tool-workflow/agent-end"
            | "tool-workflow/agent-start"
            | "tool-workflow/run-end"
            | "tool-workflow/run-start"
            | "tool/call"
            | "tool/ptc-dispatch"
            | "tool/ptc-dispatch-start"
            | "web/deepseek-search-llm-request"
            | "working-directory/change"
            | "workspace-root/change"
            | "workspace/changes" => {}
            _ => ensure!(row["ignorable"] == true, "unknown required DSH event"),
        }
        ensure!(
            self.pending.len() <= EVENT_LIMIT,
            "too many DSH pending requests"
        );
        Ok(())
    }
    fn snapshot(
        &self,
        id: &str,
        session_key: &str,
        identity: &str,
    ) -> Result<Option<NativeStreamSnapshot>> {
        let header = self.header.as_ref().context("missing DSH header")?;
        ensure!(header["id"] == id, "DSH identity mismatch");
        if header["origin"] == "subagent" {
            return Ok(None);
        }
        let title =
            native_probe::notification_title(&self.title, id, header["cwd"].as_str().unwrap_or(""));
        let mut events = self.events.iter().cloned().collect::<Vec<_>>();
        events.extend(self.pending.values().map(|(e, _, _)| e.clone()));
        Ok(Some(NativeStreamSnapshot {
            provider: NativeProvider::Dsh,
            session_key: session_key.into(),
            id: id.into(),
            title,
            identity: identity.into(),
            record_count: self.next_seq,
            settled_count: self.next_seq,
            events: events.into(),
        }))
    }
}

fn read(path: &Path, id: &str, key: &str) -> Result<Option<NativeStreamSnapshot>> {
    with_state(path, FILE_LIMIT, |state, identity| {
        state.snapshot(id, key, identity)
    })
}

/// Folds the log up to its last complete record and hands the result, with
/// the identity of the file, to `use_state`.
fn with_state<T>(
    path: &Path,
    file_limit: u64,
    use_state: impl FnOnce(&State, &str) -> Result<T>,
) -> Result<T> {
    let before = file_stamp(path)?;
    ensure!(
        before.len <= file_limit,
        "DSH notification source exceeds size limit"
    );
    let identity = native_probe::file_identity(path)?;
    let old = CACHE.take(|c| c.path == path, |c| c.bytes as u64);
    let old = match old {
        Some(mut old) if old.stamp == before && old.identity == identity => {
            old.last_accessed = std::time::Instant::now();
            let result = use_state(&old.state, &identity);
            CACHE.insert(old, |c| c.path == path, |c| c.bytes as u64);
            return result;
        }
        other => other,
    };
    let mut file = regular_file(path)?;
    let mut current = old
        .filter(|c| {
            c.identity == identity
                && before.len > c.stamp.len
                && crate::jsonl_cache::file_anchor(&mut file, c.offset).ok() == Some(c.anchor)
        })
        .unwrap_or_else(|| Cached {
            path: path.into(),
            stamp: before,
            identity: identity.clone(),
            offset: 0,
            anchor: [0; 32],
            state: State::default(),
            bytes: 0,
            last_accessed: std::time::Instant::now(),
        });
    file.seek(SeekFrom::Start(current.offset))?;
    let mut bytes = Vec::new();
    file.take(file_limit + 1).read_to_end(&mut bytes)?;
    let compressed = path.extension().is_some_and(|x| x == "zstd");
    let mut consumed = 0;
    if compressed {
        while consumed < bytes.len() {
            let tail = &bytes[consumed..];
            // A writer may have flushed only part of its next frame. Publish
            // no bytes from that frame; consume it once its checksum is complete.
            let magic = [0x28, 0xb5, 0x2f, 0xfd];
            ensure!(
                tail[..tail.len().min(4)] == magic[..tail.len().min(4)],
                "invalid DSH compressed frame"
            );
            let size = match zstd::zstd_safe::find_frame_compressed_size(tail) {
                Ok(size) => size,
                Err(error) if zstd::zstd_safe::get_error_name(error) == "Src size is incorrect" => {
                    break
                }
                Err(_) => anyhow::bail!("invalid DSH compressed frame"),
            };
            ensure!(
                size > 0 && size <= tail.len(),
                "invalid DSH compressed frame"
            );
            let mut decoded = Vec::new();
            zstd::stream::read::Decoder::new(&tail[..size])?
                .take(file_limit + 1)
                .read_to_end(&mut decoded)?;
            ensure!(
                decoded.len() as u64 <= file_limit && decoded.ends_with(b"\n"),
                "invalid DSH compressed records"
            );
            consume_lines(&mut current.state, &decoded)?;
            consumed += size;
        }
    } else if let Some(last) = bytes.iter().rposition(|b| *b == b'\n') {
        consumed = last + 1;
        consume_lines(&mut current.state, &bytes[..consumed])?;
    }
    current.offset += consumed as u64;
    let mut file = regular_file(path)?;
    current.anchor = crate::jsonl_cache::file_anchor(&mut file, current.offset)?;
    let after = file_stamp(path)?;
    ensure!(
        after == before && native_probe::file_identity(path)? == identity,
        "DSH source changed during read"
    );
    current.stamp = after;
    current.last_accessed = std::time::Instant::now();
    let result = use_state(&current.state, &identity);
    current.bytes = 512
        + current.path.as_os_str().len()
        + current.identity.len()
        + current.anchor.len()
        + current.state.last_text.len()
        + current.state.title.len()
        + current
            .state
            .events
            .iter()
            .chain(current.state.pending.values().map(|(e, _, _)| e))
            .map(|e| e.body.len() + e.turn_id.len() + 256)
            .sum::<usize>()
        + current
            .state
            .header
            .as_ref()
            .map_or(0, |h| h.to_string().len())
        + current
            .state
            .commands
            .iter()
            .map(|id| id.len() + 64)
            .sum::<usize>();
    CACHE.insert(current, |c| c.path == path, |c| c.bytes as u64);
    result
}
fn consume_lines(state: &mut State, bytes: &[u8]) -> Result<()> {
    for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        ensure!(line.len() <= LINE_LIMIT, "DSH record exceeds size limit");
        state.consume(line)?;
    }
    Ok(())
}

pub(super) struct SessionDirectory {
    pub project: String,
    pub id: String,
    pub path: PathBuf,
}

pub(super) fn session_directories(paths: &DshPaths) -> Result<(Vec<SessionDirectory>, usize)> {
    let root = paths.home.join("sessions");
    if !directory(&root)? {
        return Ok((Vec::new(), 0));
    }
    let mut dirs = Vec::new();
    let mut count = 0;
    for project in fs::read_dir(root)? {
        let project = project?;
        if !project.file_type()?.is_dir() || project.file_name() == RESUME_PINS {
            continue;
        }
        for entry in fs::read_dir(project.path())? {
            let entry = entry?;
            count += 1;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().into_owned();
            if valid_id(&id).is_ok() {
                dirs.push(SessionDirectory {
                    project: project.file_name().to_string_lossy().into_owned(),
                    id,
                    path: entry.path(),
                });
            }
        }
    }
    Ok((dirs, count))
}

pub fn scan(paths: &DshPaths) -> Result<NativeScan> {
    scan_selected(paths, None)
}

pub fn scan_selected(paths: &DshPaths, selected: Option<&str>) -> Result<NativeScan> {
    let index = registry(paths)?;
    let (dirs, count) = session_directories(paths)?;
    ensure!(count <= 10_000, "DSH source inventory exceeds limit");
    let archived = index.map(|r| r.archived).unwrap_or_default();
    Ok(scan_directories(&dirs, &archived, |id| {
        selected.is_none_or(|selected| selected == id)
    }))
}

pub(super) fn scan_directories(
    dirs: &[SessionDirectory],
    archived: &BTreeSet<String>,
    selected: impl Fn(&str) -> bool,
) -> NativeScan {
    let mut scan = NativeScan::default();
    let mut ids = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    for dir in dirs {
        let id = &dir.id;
        if archived.contains(id) || !selected(id) {
            continue;
        }
        if !ids.insert(id.clone()) {
            duplicates.insert(id.clone());
            scan.errors += 1;
            continue;
        }
        let key = format!("{}/{id}", dir.project);
        match session_log(&dir.path).and_then(|log| read(&log, id, &key)) {
            Ok(Some(stream)) => scan.streams.push(stream),
            Ok(None) => {}
            Err(_) => scan.errors += 1,
        }
    }
    scan.streams.retain(|s| !duplicates.contains(&s.id));
    scan
}

fn session_log(directory: &Path) -> Result<PathBuf> {
    let mut logs = ["session.v4.jsonl", "session.v4.jsonl.zstd"]
        .map(|name| directory.join(name))
        .into_iter()
        .filter(|path| path.exists());
    match (logs.next(), logs.next()) {
        (Some(log), None) => Ok(log),
        _ => anyhow::bail!("missing or ambiguous DSH event log"),
    }
}

/// The background work the turn behind a held completion left running.
pub(crate) fn background_work(
    session_key: &str,
    id: &str,
    event: &NativeTurnEvent,
) -> Result<BackgroundWork> {
    background_work_in(&DshPaths::default_for_user()?, session_key, id, event)
}

fn background_work_in(
    paths: &DshPaths,
    session_key: &str,
    id: &str,
    event: &NativeTurnEvent,
) -> Result<BackgroundWork> {
    valid_id(id)?;
    let project = session_key
        .strip_suffix(id)
        .and_then(|key| key.strip_suffix('/'))
        .filter(|project| !matches!(*project, "" | "." | "..") && !project.contains('/'))
        .context("invalid DSH session key")?;
    let project = paths.home.join("sessions").join(project);
    let session = project.join(id);
    ensure!(
        directory(&project)? && directory(&session)?,
        "DSH session is gone"
    );
    let work = with_state(&session_log(&session)?, FILE_LIMIT, |state, _| {
        ensure!(
            state
                .header
                .as_ref()
                .is_some_and(|header| header["id"] == id)
                && event.position <= state.next_seq,
            "DSH session was replaced"
        );
        Ok(if state.resumed > event.position {
            BackgroundWork::Superseded
        } else if state.commands.is_empty() {
            BackgroundWork::Finished {
                at_ms: state.settled_ms.unwrap_or(event.timestamp_ms),
            }
        } else {
            BackgroundWork::Running
        })
    })?;
    if work != BackgroundWork::Running {
        return Ok(work);
    }
    // Commands die with the DSH process, which need not record their end.
    // The process holds this lock for as long as it can write the session;
    // DSH never removes the file, so its absence proves nothing.
    let lock = session.join("session.lock");
    if fs::symlink_metadata(&lock).is_err() {
        return Ok(BackgroundWork::Unknown);
    }
    Ok(
        match crate::file_stamp::probe_advisory_lock(&lock, libc::LOCK_EX) {
            Ok(true) => BackgroundWork::Running,
            Ok(false) => BackgroundWork::Exited,
            Err(_) => BackgroundWork::Unknown,
        },
    )
}

#[cfg(test)]
mod tests;
