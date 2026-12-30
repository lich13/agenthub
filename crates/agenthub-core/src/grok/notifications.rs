//! Finished turns, and the background work they leave running, read from the
//! two journals Grok keeps per session: `events.jsonl` has the turn
//! boundaries, `updates.jsonl` what each turn said and which tasks it started.
use super::{
    activity, locate_sessions, read_summary_metadata, session_directories, session_workspaces,
    GrokPaths, SessionDirectories,
};
use crate::{
    file_stamp::FileStamp,
    native_probe::{
        file_identity, notification_title, timestamp, BackgroundWork, NativeProvider, NativeScan,
        NativeStreamSnapshot, NativeTurnEvent, BACKGROUND_HOLD_CAP_MS,
    },
    security::redact_output,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

#[cfg(test)]
mod tests;

/// One journal row the notifications use, without the rest of its JSON.
#[derive(Clone)]
struct Record {
    /// Rows of the journal up to and including this one.
    position: u64,
    at: Option<i64>,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Started {
        /// A turn of this session itself, not of a subagent, in a known format.
        own: bool,
        number: String,
    },
    Ended {
        outcome: Box<str>,
    },
    Retry,
    ToolCall {
        prompt: Box<str>,
    },
    Text {
        prompt: Box<str>,
        chunk: Option<Box<str>>,
        text: Box<str>,
    },
    Completed {
        prompt: Option<Box<str>>,
        stop: Box<str>,
    },
    User {
        /// The tasks a batched wake-up prompt reports on.
        tasks: Vec<Box<str>>,
        /// Typed into a turn already running, so no prompt ID of its own.
        interjected: bool,
    },
    Backgrounded(Box<str>),
    TaskCompleted {
        task: Box<str>,
        /// Grok queued a wake-up turn for it.
        wakes: bool,
    },
    Tasks {
        /// Each listed task and whether it still runs.
        listed: Vec<(Box<str>, bool)>,
        truncated: bool,
    },
}

impl Record {
    fn weight(&self) -> u64 {
        let text = match &self.kind {
            Kind::Started { number, .. } => number.len(),
            Kind::Ended { outcome } => outcome.len(),
            Kind::Retry => 0,
            Kind::ToolCall { prompt } => prompt.len(),
            Kind::Text {
                prompt,
                chunk,
                text,
            } => prompt.len() + chunk.as_ref().map_or(0, |v| v.len()) + text.len(),
            Kind::Completed { prompt, stop } => prompt.as_ref().map_or(0, |v| v.len()) + stop.len(),
            Kind::User { tasks, .. } => tasks.iter().map(|v| 16 + v.len()).sum(),
            Kind::Backgrounded(task) | Kind::TaskCompleted { task, .. } => task.len(),
            Kind::Tasks { listed, .. } => listed.iter().map(|(v, _)| 24 + v.len()).sum(),
        };
        (std::mem::size_of::<Self>() + text) as u64
    }
}

fn boxed(value: &Value) -> Option<Box<str>> {
    value.as_str().map(Into::into)
}

/// The tasks a wake-up prompt names: finished commands and monitors by their
/// headline, monitor events by their tag.
fn named_tasks(text: &str) -> Vec<Box<str>> {
    ["Background task \"", "Monitor \"", "task_id=\""]
        .iter()
        .flat_map(|marker| text.split(marker).skip(1))
        .filter_map(|rest| Some(rest.split_once('"')?.0.into()))
        .collect()
}

fn record(row: &Value, id: &str) -> Option<(Option<i64>, Kind)> {
    if let Some(kind) = row["type"].as_str() {
        let kind = match kind {
            "turn_started" => Kind::Started {
                own: row["session_id"].as_str() == Some(id)
                    && row["session_relationship"].as_str() == Some("primary")
                    && row["schema_version"].as_str().is_none_or(|v| v == "1.0"),
                number: row["turn_number"].to_string(),
            },
            "turn_ended" => Kind::Ended {
                outcome: boxed(&row["outcome"]).unwrap_or_default(),
            },
            _ => return None,
        };
        return Some((timestamp(&row["ts"]), kind));
    }
    let params = &row["params"];
    if params["sessionId"].as_str() != Some(id) {
        return None;
    }
    let meta = &params["_meta"];
    let at = meta
        .get("agentTimestampMs")
        .or_else(|| row.get("timestamp"))
        .and_then(timestamp)?;
    let update = &params["update"];
    let kind = match update["sessionUpdate"].as_str()? {
        "retry_state" => Kind::Retry,
        "tool_call" => Kind::ToolCall {
            prompt: boxed(&meta["promptId"])?,
        },
        "agent_message_chunk" if update["content"]["type"] == "text" => Kind::Text {
            prompt: boxed(&meta["promptId"])?,
            chunk: boxed(&meta["chunkId"]),
            text: boxed(&update["content"]["text"])?,
        },
        "turn_completed" => Kind::Completed {
            prompt: boxed(&update["prompt_id"]),
            stop: boxed(&update["stop_reason"]).unwrap_or_default(),
        },
        "user_message_chunk" => Kind::User {
            tasks: named_tasks(update["content"]["text"].as_str().unwrap_or_default()),
            interjected: update["_meta"]["interjection"] == true,
        },
        "task_backgrounded" => Kind::Backgrounded(boxed(&update["task_id"])?),
        "task_completed" => Kind::TaskCompleted {
            task: boxed(&update["task_snapshot"]["task_id"])?,
            wakes: update["will_wake"] == true,
        },
        "background_tasks" => Kind::Tasks {
            listed: update["tasks"]
                .as_array()?
                .iter()
                .filter_map(|task| Some((boxed(&task["task_id"])?, task["status"] == "running")))
                .collect(),
            truncated: update["truncated"] == true,
        },
        _ => return None,
    };
    Some((Some(at), kind))
}

#[derive(Default)]
struct Journal {
    /// Every row, including those not kept.
    count: u64,
    records: Arc<Vec<Record>>,
    weight: u64,
}

static JOURNALS: crate::jsonl_cache::JsonlCache<Journal> =
    crate::jsonl_cache::JsonlCache::new(crate::resource_limits::NATIVE_PROBE_CACHE_BYTES)
        .with_line_limit(8 * 1024 * 1024);

fn read_journal(path: &Path, id: &str) -> Result<(u64, Arc<Vec<Record>>)> {
    JOURNALS.read(
        path,
        |size| {
            ensure!(
                size <= 128 * 1024 * 1024,
                "notification source exceeds size limit"
            );
            Ok(0)
        },
        false,
        |journal, line, _, _| {
            if line.iter().all(u8::is_ascii_whitespace) {
                return Ok(());
            }
            let row: Value =
                serde_json::from_slice(line).context("invalid native notification record")?;
            journal.count += 1;
            if let Some((at, kind)) = record(&row, id) {
                ensure!(
                    journal.records.len() < 200_000,
                    "notification source exceeds record limit"
                );
                let record = Record {
                    position: journal.count,
                    at,
                    kind,
                };
                journal.weight += record.weight();
                Arc::make_mut(&mut journal.records).push(record);
            }
            Ok(())
        },
        |journal, _| Ok((journal.count, journal.records.clone())),
        |journal| 64 + journal.weight,
    )
}

/// Prompt IDs Grok gives the turns it starts by itself; any other is the user's.
const AUTOMATIC_PROMPTS: [&str; 9] = [
    "task-completed-",
    "subagent-completed-",
    "workflow-completed-",
    "notifications-",
    "goal-summary-",
    "goal-classifier-nudge-",
    "scheduler-fired-",
    "plan-resume-",
    "parent-agent-message-",
];

/// The tasks around one turn's end.
struct TurnWork {
    /// Still running, or finished with their wake-up turn yet to come.
    pending: Vec<Box<str>>,
    /// One of those holds the completion.
    waits: bool,
    /// Those whose news started this turn.
    woken: Vec<Box<str>>,
}

/// Background commands and monitors replayed in file order. Subagents and
/// `/loop` schedules are recorded elsewhere and do not count.
#[derive(Default)]
struct Ledger {
    running: HashSet<Box<str>>,
    waking: Vec<Box<str>>,
    /// The position that first named each task.
    started: HashMap<Box<str>, u64>,
    /// The position where the user last spoke: a completion waits only for the
    /// tasks started since.
    asked: u64,
    /// When the last such task ended.
    ended_ms: i64,
    /// When the user, or a wake-up prompt, last wrote.
    user_ms: i64,
    /// Keyed by the position of each `turn_completed`.
    turns: HashMap<u64, TurnWork>,
}

impl Ledger {
    fn replay(updates: &[Record]) -> Self {
        let mut ledger = Self::default();
        let mut named: Vec<Box<str>> = Vec::new();
        // Wake-ups queued before the current turn's prompt.
        let mut queued = None;
        // The latest prompt, until the end of its turn tells who wrote it.
        let mut prompted = None;
        for row in updates {
            let at = row.at.unwrap_or_default();
            match &row.kind {
                Kind::User { tasks, interjected } => {
                    if *interjected {
                        ledger.asked = row.position;
                    } else {
                        prompted = Some(row.position);
                    }
                    ledger.user_ms = at;
                    queued.get_or_insert(ledger.waking.len());
                    named.extend(tasks.iter().cloned());
                }
                Kind::Backgrounded(task) => {
                    ledger.start(task, row.position);
                }
                Kind::TaskCompleted { task, wakes } => {
                    ledger.running.remove(task);
                    if ledger.waits_for(task) {
                        ledger.ended_ms = at;
                    }
                    if *wakes && !ledger.waking.contains(task) {
                        ledger.waking.push(task.clone());
                    }
                }
                Kind::Tasks { listed, truncated } => {
                    let before = ledger.running.clone();
                    if !truncated {
                        ledger.running.clear();
                    }
                    for (task, running) in listed {
                        if *running {
                            ledger.start(task, row.position);
                        } else {
                            ledger.running.remove(task);
                        }
                    }
                    let mut ended = before.difference(&ledger.running);
                    if ended.any(|task| ledger.waits_for(task)) {
                        ledger.ended_ms = at;
                    }
                }
                Kind::Completed { prompt, .. } => {
                    let prompt = prompt.as_deref().unwrap_or_default();
                    let prompted = prompted.take().unwrap_or_default();
                    if !prompt.is_empty()
                        && !AUTOMATIC_PROMPTS
                            .iter()
                            .any(|kind| prompt.starts_with(kind))
                    {
                        ledger.asked = ledger.asked.max(prompted);
                    }
                    let named = std::mem::take(&mut named);
                    let woken = match prompt {
                        prompt if prompt.starts_with("notifications-") => named,
                        prompt => prompt
                            .strip_prefix("task-completed-")
                            .map(|task| vec![task.into()])
                            .unwrap_or_default(),
                    };
                    let queued = queued.take().unwrap_or_default();
                    if woken.is_empty() {
                        // A turn the user started after them: their wake-ups
                        // were folded into it or are not coming.
                        ledger.waking.drain(..queued);
                    } else {
                        ledger.waking.retain(|task| !woken.contains(task));
                    }
                    let pending = ledger.running.iter().chain(&ledger.waking);
                    let work = TurnWork {
                        waits: pending.clone().any(|task| ledger.waits_for(task)),
                        pending: pending.cloned().collect(),
                        woken,
                    };
                    ledger.turns.insert(row.position, work);
                }
                _ => {}
            }
        }
        ledger
    }

    fn start(&mut self, task: &str, position: u64) {
        self.running.insert(task.into());
        self.started.entry(task.into()).or_insert(position);
    }

    /// A task whose start is unknown counts as started since the user spoke.
    fn waits_for(&self, task: &str) -> bool {
        self.started.get(task).is_none_or(|at| *at > self.asked)
    }
}

/// The answer of a held completion, for a wake-up turn that ends without one:
/// that turn drops the held completion, so it has to speak for it.
struct Carried<'a> {
    body: String,
    tasks: &'a [Box<str>],
    ended_ms: i64,
}

/// Completion needs both a native main-turn ending and its matching prompt.
/// The event stream alone excludes tool, background, retry and cancel events.
fn finished_turns(
    count: u64,
    events: &[Record],
    updates: &[Record],
    ledger: &Ledger,
) -> (Vec<NativeTurnEvent>, u64) {
    // Range lookup uses time, while reduction still follows native file order
    // (timestamps may arrive out of order).
    let mut timed = updates
        .iter()
        .filter_map(|row| Some((row.at?, row)))
        .collect::<Vec<_>>();
    timed.sort_by_key(|(at, _)| *at);
    let mut result = Vec::new();
    let mut settled = count;
    let mut start: Option<(&Record, &str)> = None;
    let mut carried: Option<Carried> = None;
    for (index, event) in events.iter().enumerate() {
        let outcome = match &event.kind {
            Kind::Started { own, number } => {
                start = own.then_some((event, number));
                continue;
            }
            Kind::Ended { outcome } => &**outcome,
            _ => continue,
        };
        let Some((begin, number)) = start.take() else {
            continue;
        };
        let held = carried.take();
        if !matches!(outcome, "completed" | "error") {
            continue;
        }
        let (Some(start_ms), Some(end_ms)) = (begin.at, event.at) else {
            continue;
        };
        if end_ms < start_ms {
            continue;
        }
        let next_start = events[index + 1..]
            .iter()
            .find(|row| matches!(row.kind, Kind::Started { .. }))
            .and_then(|row| row.at);
        let first = timed.partition_point(|(at, _)| *at < start_ms);
        let last = timed.partition_point(|(at, _)| {
            *at <= end_ms.saturating_add(2_000) && next_start.is_none_or(|next| *at < next)
        });
        let mut rows = timed[first..last.max(first)]
            .iter()
            .map(|(_, row)| *row)
            .collect::<Vec<_>>();
        rows.sort_unstable_by_key(|row| row.position);
        let endings = rows
            .iter()
            .filter_map(|row| match &row.kind {
                Kind::Completed { prompt, stop } => Some((row.position, prompt.as_deref(), stop)),
                _ => None,
            })
            .collect::<Vec<_>>();
        // Multiple distinct terminal prompts cannot be safely correlated
        // using timestamps alone; wait for an unambiguous native snapshot.
        let prompts = endings
            .iter()
            .filter_map(|(_, prompt, _)| *prompt)
            .collect::<HashSet<_>>();
        let unsettled = event.position - 1;
        let Some((ending, prompt, stop)) = endings.last().filter(|_| prompts.len() == 1) else {
            settled = settled.min(unsettled);
            continue;
        };
        if &***stop == "cancelled" {
            continue;
        }
        let Some(prompt) = prompt.filter(|prompt| !prompt.is_empty()) else {
            settled = settled.min(unsettled);
            continue;
        };
        let mut kind = match (outcome, &***stop) {
            ("completed", "end_turn") => "completion",
            ("error", "error") => "failure",
            _ => continue,
        };
        let mut body = String::new();
        let mut seen_chunks = HashSet::new();
        for row in &rows {
            match &row.kind {
                Kind::Retry => body.clear(),
                Kind::ToolCall { prompt: owner } if &**owner == prompt => body.clear(),
                Kind::Text {
                    prompt: owner,
                    chunk,
                    text,
                } if &**owner == prompt
                    && chunk.as_ref().is_none_or(|chunk| seen_chunks.insert(chunk)) =>
                {
                    body.push_str(text)
                }
                _ => {}
            }
        }
        if kind == "failure" {
            body = "Grok 主回合已明确终止失败，请打开线程查看详情。".into();
        }
        let work = &ledger.turns[ending];
        let mut answered_ms = end_ms;
        if body.trim().is_empty() {
            // A turn that starts past the cap finds the held completion sent.
            let Some(held) = held.filter(|held| {
                work.woken.iter().any(|task| held.tasks.contains(task))
                    && start_ms - held.ended_ms < BACKGROUND_HOLD_CAP_MS
            }) else {
                settled = settled.min(unsettled);
                continue;
            };
            body = held.body;
            answered_ms = held.ended_ms;
        }
        if kind == "completion" && crate::codex::assistant_feedback_request(&body).is_some() {
            kind = "reply_needed";
        }
        let background = kind == "completion" && work.waits;
        result.push(NativeTurnEvent {
            prompt_id: None,
            position: event.position,
            turn_id: format!("{number}:{prompt}"),
            kind: kind.into(),
            body: redact_output(&body),
            timestamp_ms: end_ms,
            background,
        });
        if background {
            carried = Some(Carried {
                body,
                tasks: &work.pending,
                ended_ms: answered_ms,
            });
        }
    }
    (result, settled)
}

/// What both journals say about one session, from one read of them.
#[derive(Clone)]
struct Probe {
    snapshot: NativeStreamSnapshot,
    /// The latest turn has ended. A hook fires as a turn ends, possibly
    /// before Grok has written that record.
    ended: bool,
    /// Position of the last turn boundary.
    last_turn: u64,
    /// Tasks started since the user spoke still run, when the last of them
    /// ended, when anything last prompted a turn.
    running: bool,
    ended_ms: i64,
    user_ms: i64,
}

impl Probe {
    /// The queued turn is still the session's latest.
    fn latest(&self, position: u64) -> bool {
        self.last_turn <= position && position <= self.snapshot.record_count
    }
}

static PROBE_CACHE: crate::file_stamp::StampedCache<(FileStamp, FileStamp, String), Probe> =
    crate::file_stamp::StampedCache::new(
        crate::resource_limits::CLAUDE_SUMMARY_ENTRIES,
        crate::resource_limits::NATIVE_PROBE_CACHE_BYTES,
    );

pub(super) fn evict_idle_cache(max_idle: Duration) {
    JOURNALS.evict_idle(max_idle);
    PROBE_CACHE.evict_idle(max_idle);
}

#[cfg(test)]
thread_local! { static PROBE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

struct ProbeRead {
    probe: Probe,
    /// Neither file changed while it was read.
    stable: bool,
    written: Option<SystemTime>,
}

fn read_probe(root: &Path, id: &str, dirs: &[std::path::PathBuf]) -> Result<Option<ProbeRead>> {
    if dirs.is_empty() {
        return Ok(None);
    }
    uuid::Uuid::parse_str(id).context("invalid Grok session ID")?;
    let [dir] = dirs else {
        anyhow::bail!("ambiguous Grok session ID");
    };
    ensure!(
        !std::fs::symlink_metadata(dir)?.file_type().is_symlink(),
        "Grok session must not be a symlink"
    );
    let dir = dir.canonicalize()?;
    ensure!(
        dir.parent().and_then(Path::parent) == Some(root),
        "Grok session escaped sessions root"
    );
    let summary = read_summary_metadata(&dir)?.context("Grok session summary unavailable")?;
    let event_path = dir.join("events.jsonl");
    let updates_path = dir.join("updates.jsonl");
    let stamps = || -> Result<_> {
        let stamp = |path| {
            FileStamp::read_regular_nofollow(path, "notification source must be a regular file")
        };
        Ok((stamp(&event_path)?, stamp(&updates_path)?))
    };
    let (events_at, updates_at) = stamps()?;
    let written = events_at.modified.max(updates_at.modified);
    let title = notification_title(&summary.title, &summary.id, &summary.cwd);
    let stamp = (events_at, updates_at, title.clone());
    if let Some(probe) = PROBE_CACHE.get(&dir, &stamp) {
        return Ok(Some(ProbeRead {
            probe,
            stable: true,
            written,
        }));
    }
    #[cfg(test)]
    PROBE_READS.with(|c| c.set(c.get() + 1));
    let (record_count, events) = read_journal(&event_path, id)?;
    let (_, updates) = read_journal(&updates_path, id)?;
    let ledger = Ledger::replay(&updates);
    let (turns, settled_count) = finished_turns(record_count, &events, &updates, &ledger);
    let last = events.last();
    let probe = Probe {
        snapshot: NativeStreamSnapshot {
            provider: NativeProvider::Grok,
            session_key: id.into(),
            id: id.into(),
            title,
            identity: format!(
                "{}:{}",
                file_identity(&event_path)?,
                file_identity(&updates_path)?
            ),
            record_count,
            settled_count,
            events: turns.into(),
        },
        ended: last.is_some_and(|row| matches!(row.kind, Kind::Ended { .. })),
        last_turn: last.map_or(0, |row| row.position),
        running: ledger.running.iter().any(|task| ledger.waits_for(task)),
        ended_ms: ledger.ended_ms,
        user_ms: ledger.user_ms,
    };
    let stable = stamps()? == (events_at, updates_at);
    if stable {
        let snapshot = &probe.snapshot;
        let bytes = 512
            + (snapshot.id.len()
                + snapshot.title.len()
                + snapshot.identity.len()
                + snapshot
                    .events
                    .iter()
                    .map(|e| 256 + e.turn_id.len() + e.body.len())
                    .sum::<usize>()) as u64;
        PROBE_CACHE.insert(dir, stamp, probe.clone(), bytes);
    }
    Ok(Some(ProbeRead {
        probe,
        stable,
        written,
    }))
}

/// How long after its last write a Grok session whose turn ended without all
/// of its terminal records keeps asking for another scan. Records that never
/// arrive (an ambiguous or empty ending) stop costing scans after this.
const UNSETTLED_FOLLOWUP: Duration = Duration::from_secs(300);

/// The flag is true when every session read has a latest turn that ended with
/// all of its terminal records on disk; a file written during its read leaves
/// it false.
pub(super) fn scan_directories(
    root: &Path,
    by_id: SessionDirectories,
    current_position: Option<u64>,
) -> (NativeScan, bool) {
    let mut scan = NativeScan::default();
    let mut settled = true;
    for (id, dirs) in by_id {
        let read = match read_probe(root, &id, &dirs) {
            Ok(Some(read)) => read,
            Ok(None) => continue,
            Err(_) => {
                scan.errors += 1;
                continue;
            }
        };
        if current_position.is_some_and(|position| !read.probe.latest(position)) {
            continue;
        }
        let stream = read.probe.snapshot;
        let complete = stream.settled_count >= stream.record_count;
        settled &= read.probe.ended && read.stable && complete;
        // A turn ended but its prompt, reply, or ending is still
        // missing; a later read may complete it.
        if !complete
            && !read
                .written
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age >= UNSETTLED_FOLLOWUP)
        {
            scan.needs_followup = true;
        }
        scan.streams.push(stream);
    }
    (scan, settled)
}

fn sessions_root(paths: &GrokPaths) -> Result<Option<std::path::PathBuf>> {
    match paths.sessions().canonicalize() {
        Ok(root) => Ok(Some(root)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn scan_session(
    paths: &GrokPaths,
    id: &str,
    current_position: Option<u64>,
) -> Result<(NativeScan, bool)> {
    let Some(root) = sessions_root(paths)? else {
        return Ok(Default::default());
    };
    let by_id = SessionDirectories::from([(id.to_owned(), locate_sessions(paths, id)?)]);
    Ok(scan_directories(&root, by_id, current_position))
}

pub(crate) fn notification_snapshots(paths: &GrokPaths) -> Result<NativeScan> {
    let Some(root) = sessions_root(paths)? else {
        return Ok(NativeScan::default());
    };
    Ok(scan_directories(&root, session_directories(&root)?, None).0)
}

/// Both journals and the summary of each session, and the registry of the
/// running processes.
pub(crate) fn notification_watch(paths: &GrokPaths) -> crate::watch::WatchList {
    let mut list = crate::watch::WatchList::default();
    let root = list.root(&paths.sessions());
    list.index(paths.home.join("active_sessions.json"));
    for workspace in session_workspaces(paths).into_iter().flatten() {
        list.depends_on(workspace);
    }
    let by_id = session_directories(&root).unwrap_or_default();
    list.sessions(by_id.into_values().flatten().map(|dir| {
        ["summary.json", "events.jsonl", "updates.jsonl"]
            .map(|name| dir.join(name))
            .into()
    }));
    list
}

/// [`notification_snapshots`] of the sessions with changed files alone.
pub(crate) fn notification_changes(
    paths: &GrokPaths,
    changed: &[std::path::PathBuf],
) -> Result<NativeScan> {
    let ids: HashSet<&str> = changed
        .iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name != "active_sessions.json")
        })
        .filter_map(|path| path.parent()?.file_name()?.to_str())
        .collect();
    let Some(root) = sessions_root(paths)?.filter(|_| !ids.is_empty()) else {
        return Ok(NativeScan::default());
    };
    let mut by_id = SessionDirectories::new();
    for id in ids {
        by_id.insert(id.to_owned(), locate_sessions(paths, id)?);
    }
    Ok(scan_directories(&root, by_id, None).0)
}

pub(crate) fn notification_for_event(
    paths: &GrokPaths,
    id: &str,
    event: &NativeTurnEvent,
) -> Result<NativeScan> {
    Ok(scan_session(paths, id, Some(event.position))?.0)
}

/// The session a Grok hook names, located without listing the others. The
/// flag is true once its latest turn has ended and that turn's terminal
/// records are all on disk, judged from the records the snapshot was built
/// from.
pub(crate) fn notification_for_session(paths: &GrokPaths, id: &str) -> Result<(NativeScan, bool)> {
    let (scan, settled) = scan_session(paths, id, None)?;
    let settled = settled && scan.errors == 0 && !scan.streams.is_empty();
    Ok((scan, settled))
}

/// The background work the turn behind a held completion left running.
pub(crate) fn background_work(
    paths: &GrokPaths,
    id: &str,
    event: &NativeTurnEvent,
) -> Result<BackgroundWork> {
    let Some(root) = sessions_root(paths)? else {
        return Ok(BackgroundWork::Unknown);
    };
    let dirs = locate_sessions(paths, id)?;
    let Some(ProbeRead { probe, .. }) = read_probe(&root, id, &dirs)? else {
        return Ok(BackgroundWork::Unknown);
    };
    if event.position > probe.snapshot.record_count {
        return Ok(BackgroundWork::Unknown);
    }
    if probe.last_turn > event.position || probe.user_ms > event.timestamp_ms {
        return Ok(BackgroundWork::Superseded);
    }
    if !probe.running {
        // A task that ended during the turn wakes the session after it.
        return Ok(BackgroundWork::Finished {
            at_ms: probe.ended_ms.max(event.timestamp_ms),
        });
    }
    // The journals do not change when the process dies, so ask every time.
    let session = read_summary_metadata(&dirs[0])?.context("Grok session summary unavailable")?;
    Ok(match activity::host(paths, &session) {
        activity::Ownership::Open => BackgroundWork::Running,
        activity::Ownership::Inactive => BackgroundWork::Exited,
        activity::Ownership::Unknown => BackgroundWork::Unknown,
    })
}
