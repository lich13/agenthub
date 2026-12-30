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
    /// Where this session's own records start. A fork tells by a marker that
    /// follows everything it inherited.
    own_from: Option<u64>,
    open_turn: Option<u64>,
    last_text: String,
    title: String,
    timed: bool,
    pending: BTreeMap<String, (NativeTurnEvent, bool, bool)>,
    events: VecDeque<NativeTurnEvent>,
    /// This session's own shell commands that have not settled, with the
    /// position of their registration.
    commands: BTreeMap<String, u64>,
    /// When the last one a completion waits for settled.
    settled_ms: Option<i64>,
    /// Position of the last turn start or message a person sent.
    resumed: u64,
    /// Position of the last message a person sent.
    asked: u64,
    /// A skipped record may have changed what this session waits for.
    unrecognized: bool,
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
            self.own_from = if row["isSeeded"] == true {
                // Older logs name the boundary here.
                row["inheritedEventCount"].as_u64()
            } else {
                Some(0)
            };
            self.header = Some(row);
            return Ok(());
        }
        let seq = row["seq"].as_u64().context("missing DSH sequence")?;
        ensure!(seq < 200_000, "DSH source exceeds record limit");
        ensure!(seq == self.next_seq, "DSH sequence changed");
        self.next_seq = seq.checked_add(1).context("invalid DSH sequence")?;
        if self.own_from.is_some_and(|from| seq < from) {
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
                    self.asked = seq + 1;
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
                if own && matches!(data["kind"].as_str(), Some("bash" | "pwsh" | "pty-send")) {
                    if let Some(id) = data["jobId"].as_str() {
                        self.commands.insert(id.to_owned(), seq + 1);
                    }
                }
            }
            "job/settled" => {
                let started = data["jobId"]
                    .as_str()
                    .and_then(|id| self.commands.remove(id));
                if started.is_some_and(|at| at > self.asked) {
                    self.settled_ms = native_probe::timestamp(&data["finishedAt"])
                        .or_else(|| native_probe::timestamp(&row["time"]))
                        .max(self.settled_ms);
                }
            }
            "session/end-seed" if data["inherited"] == true => {
                // Everything so far belongs to the session this one was
                // forked from. Its title and tools still hold.
                *self = Self {
                    header: self.header.take(),
                    next_seq: self.next_seq,
                    own_from: Some(seq),
                    title: std::mem::take(&mut self.title),
                    timed: self.timed,
                    ..Self::default()
                };
            }
            "session/end-seed" => {
                // DSH opened the session again: what the process before left
                // open ended with it, and what it reported stays.
                self.open_turn = None;
                self.pending.clear();
                if self.waits() {
                    self.settled_ms = native_probe::timestamp(&row["time"]).max(self.settled_ms);
                }
                self.commands.clear();
            }
            "turn/end" => {
                let reason = data["reason"]["kind"]
                    .as_str()
                    .context("missing DSH turn outcome")?;
                // DSH closes a turn after the fact when it reopens a session
                // or forks one inside a turn. The fork inherited its start.
                let late = matches!(reason, "interrupted" | "forked");
                let turn = turn
                    .filter(|value| late || Some(*value) == self.open_turn)
                    .context("unmatched DSH turn end")?;
                self.open_turn = None;
                self.pending.retain(|_, (_, _, continued)| *continued);
                let event = match reason {
                    "completed" => Some(NativeTurnEvent {
                        background: self.waits(),
                        ..make("completion", format!("turn:{turn}"), self.last_text.clone())?
                    }),
                    "error" | "max-tokens" => Some(make(
                        "failure",
                        format!("turn:{turn}"),
                        "主回合未能完成，请打开 DSH 查看详情。".into(),
                    )?),
                    "aborted" | "blocked" | "interrupted" | "forked" => None,
                    _ => {
                        self.unrecognized = true;
                        None
                    }
                };
                if let Some(event) = event {
                    self.events.push_back(event);
                }
                while self.events.len() > EVENT_LIMIT {
                    self.events.pop_front();
                }
            }
            // No other record alters these four notification states. A new one
            // among the families that do is worth a look.
            _ => {
                self.unrecognized |= row["ignorable"] != true
                    && kind != "approval/policy"
                    && ["turn/", "approval/", "job/", "user/"]
                        .iter()
                        .any(|family| kind.starts_with(family));
            }
        }
        ensure!(
            self.pending.len() <= EVENT_LIMIT,
            "too many DSH pending requests"
        );
        Ok(())
    }
    /// Whether a command started since the user last wrote is still running.
    /// An older one, such as a server, was already running when they asked.
    fn waits(&self) -> bool {
        self.commands.values().any(|at| *at > self.asked)
    }
    fn snapshot(
        &self,
        id: &str,
        session_key: &str,
        identity: &str,
    ) -> Result<Option<NativeStreamSnapshot>> {
        let header = self.header.as_ref().context("missing DSH header")?;
        ensure!(header["id"] == id, "DSH identity mismatch");
        if matches!(origin(header), Origin::Child(_)) {
            return Ok(None);
        }
        self.own_from.context("missing DSH inherited boundary")?;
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
            .keys()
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
    ensure!(paths.home.is_absolute(), "DSH_HOME 必须是绝对路径");
    let root = paths.home.join("sessions");
    if !directory(&paths.home)? || !directory(&root)? {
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

/// Every session's log, plain or compressed, and the index with the archive
/// list.
pub(crate) fn watch(paths: &DshPaths) -> crate::watch::WatchList {
    let mut list = crate::watch::WatchList::default();
    let root = list.root(&paths.home.join("sessions"));
    list.file(archive_index(paths));
    for project in fs::read_dir(&root).into_iter().flatten().flatten() {
        if project.file_type().is_ok_and(|kind| kind.is_dir()) {
            list.depends_on(project.path());
        }
    }
    let (dirs, _) = session_directories(paths).unwrap_or_default();
    list.sessions(
        dirs.into_iter()
            .map(|dir| LOG_NAMES.map(|name| dir.path.join(name)).into()),
    );
    list
}

/// [`scan`] of the sessions with changed logs alone; a changed index can
/// concern any session.
pub(crate) fn scan_changes(paths: &DshPaths, changed: &[PathBuf]) -> Result<NativeScan> {
    if changed.contains(&archive_index(paths)) {
        return scan(paths);
    }
    let ids: BTreeSet<_> = changed
        .iter()
        .filter_map(|path| path.parent()?.file_name()?.to_str())
        .collect();
    let (dirs, _) = session_directories(paths)?;
    Ok(scan_directories(&dirs, &archived(paths).ids, |id| {
        ids.contains(id)
    }))
}

pub fn scan(paths: &DshPaths) -> Result<NativeScan> {
    scan_selected(paths, None)
}

pub fn scan_selected(paths: &DshPaths, selected: Option<&str>) -> Result<NativeScan> {
    let (dirs, count) = session_directories(paths)?;
    ensure!(count <= 10_000, "DSH source inventory exceeds limit");
    Ok(scan_directories(&dirs, &archived(paths).ids, |id| {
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
        let read = session_log(&dir.path).and_then(|log| {
            with_state(&log, FILE_LIMIT, |state, identity| {
                Ok((state.snapshot(id, &key, identity)?, state.unrecognized))
            })
        });
        match read {
            Ok((Some(stream), unrecognized)) => {
                scan.streams.push(stream);
                scan.errors += usize::from(unrecognized);
            }
            Ok((None, _)) => {}
            Err(_) => scan.errors += 1,
        }
    }
    scan.streams.retain(|s| !duplicates.contains(&s.id));
    scan
}

const LOG_NAMES: [&str; 2] = ["session.v4.jsonl", "session.v4.jsonl.zstd"];

fn session_log(directory: &Path) -> Result<PathBuf> {
    let mut logs = LOG_NAMES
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
        } else if state.waits() {
            BackgroundWork::Running
        } else {
            BackgroundWork::Finished {
                at_ms: state.settled_ms.unwrap_or(event.timestamp_ms),
            }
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
