//! Pi terminal turns and open dialogs for Probe notifications.
//!
//! A Pi run is over only once it settles: retries, compaction retries, and
//! queued follow-ups all come before that. The managed extension records the
//! moment in its status registration, so a registered session reports its
//! last reply only when the reported settle covers it. Without a registration
//! (no extension, or Pi already exited) the reply is final once no Pi process
//! can hold the session, or once the file has been quiet for long enough.
//!
//! Dialogs come only from registrations: Pi writes nothing to the session
//! file while an extension waits for the user.
use super::{
    activity::{self, Occupancy, RegisteredPrompt, Registration, SessionActivity},
    sessions::{self, BranchEntry, BranchState, NotificationSource, Role, StopReason},
    PiPaths,
};
use crate::native_probe::{
    self, NativeProvider, NativeScan, NativeStreamSnapshot, NativeTurnEvent,
};
use anyhow::Result;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

/// Quiet time before an unregistered `stop` reply counts as final. Pi appends
/// queued follow-up messages and `agent_before_settle` continuations right
/// after the reply, so a short pause rules them out.
const STOP_QUIET_MS: i64 = 15_000;
/// Quiet time before an unregistered `error` or `length` reply counts as
/// final. Pi 1.9 (`dist/core/agent-session.js`: `_prepareRetry`, and the
/// overflow branch of `_checkCompaction`) appends a `context_edit` that
/// retracts the failed attempt before it waits or compacts, which marks the
/// reply as superseded at once; the pause covers the moment before that edit
/// and Pi versions that never wrote it. Each retry waits
/// `retryDelayMs(settings, attempt)` (pi-ai `dist/utils/retry.js`): 2 s
/// doubling per attempt from `retry.baseDelayMs`, capped at
/// `retry.maxAgentDelayMs`, 60 s by default (`dist/core/settings-defaults.js`).
/// 75 s outlasts the longest default wait.
const FAILURE_QUIET_MS: i64 = 75_000;
/// Unregistered sessions untouched for longer are reported without events,
/// so a scan does not read the branch of every old session.
pub(super) const RECENT_MS: i64 = 24 * 60 * 60 * 1000;
const BODY_CHARS: usize = 1200;
const PROMPT_ID_BYTES: usize = 128;

pub fn scan(paths: &PiPaths) -> Result<NativeScan> {
    scan_matching(paths, true, |_| true)
}

/// `selected` is a session id, looked up in the whole catalog.
pub fn scan_selected(paths: &PiPaths, selected: Option<&str>) -> Result<NativeScan> {
    scan_matching(paths, true, |source| {
        selected.is_none_or(|id| id == source.id)
    })
}

/// The session a queued event came from, located by the key it was staged
/// under: the delivery queue rechecks one event right before sending it, so
/// only that file is read, against processes observed now. A file that is
/// gone or now holds another session yields no stream; one that cannot be
/// read is a scan error, which keeps the event pending.
pub(crate) fn scan_key(paths: &PiPaths, key: &str, session_id: &str) -> NativeScan {
    let mut scan = NativeScan::default();
    match sessions::keyed_notification_source(paths, key, session_id) {
        Ok(Some(source)) => match stream(paths, &source, jiff::Timestamp::now().as_millisecond()) {
            Ok((stream, _)) => scan.streams.push(stream),
            Err(_) => scan.errors = 1,
        },
        Ok(None) => {}
        Err(_) => scan.errors = 1,
    }
    scan
}

/// Whether a Pi run could end, or a dialog open, without waking the monitor:
/// a `pi` process runs without a live registration, a live registration comes
/// from an extension that does not wake it, or the process list is
/// unavailable. Reads only the process table and the registration files, no
/// session, so the monitor asks before every reconciliation scan it skips.
pub fn wake_gaps(paths: &PiPaths) -> bool {
    activity::Snapshot::capture(paths).wake_gaps()
}

/// The session the extension's wake-up names. A live registration locates
/// it, and only that file is read; without one the catalog is read for it.
/// The flag is false while the registration reports a settled run whose
/// reply has not reached the file yet.
pub(crate) fn scan_registered(paths: &PiPaths, session_id: &str) -> Result<(NativeScan, bool)> {
    let Some(source) = sessions::registered_notification_source(paths, session_id)? else {
        return Ok((scan_selected(paths, Some(session_id))?, true));
    };
    let mut scan = NativeScan::default();
    let settled = match stream(paths, &source, jiff::Timestamp::now().as_millisecond()) {
        Ok((stream, unwritten)) => {
            // A running turn or an open dialog is what the wake-up reported;
            // only a settle whose reply is missing is worth reading again.
            let reported = source
                .activity
                .registration
                .as_ref()
                .is_some_and(|registration| {
                    registration.is_running() || run_prompt(registration).is_some()
                });
            let settled = reported || (!unwritten && stream.settled_count >= stream.record_count);
            scan.needs_followup = unwritten;
            scan.streams.push(stream);
            settled
        }
        Err(_) => {
            scan.errors = 1;
            false
        }
    };
    Ok((scan, settled))
}

/// Streams of the given session keys for Probe's live view, which may reuse
/// a process snapshot up to two seconds old.
pub(crate) fn scan_keys(paths: &PiPaths, keys: &HashSet<&str>) -> Result<NativeScan> {
    scan_matching(paths, false, |source| keys.contains(source.key.as_str()))
}

fn scan_matching(
    paths: &PiPaths,
    fresh: bool,
    selected: impl Fn(&NotificationSource) -> bool,
) -> Result<NativeScan> {
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let (sources, unreadable, wake_gaps) = sessions::notification_sources(paths, fresh)?;
    let mut scan = NativeScan {
        errors: unreadable,
        needs_followup: wake_gaps,
        ..NativeScan::default()
    };
    for source in sources {
        if !selected(&source) {
            continue;
        }
        match stream(paths, &source, now_ms) {
            Ok((stream, unwritten)) => {
                scan.needs_followup |= unwritten;
                scan.streams.push(stream);
            }
            Err(_) => scan.errors += 1,
        }
    }
    Ok(scan)
}

/// The session's stream, and whether its registration reports a settled run
/// whose end has not reached the file yet (see [`settle_unwritten`]).
fn stream(
    paths: &PiPaths,
    source: &NotificationSource,
    now_ms: i64,
) -> Result<(NativeStreamSnapshot, bool)> {
    let recent = source.activity.registration.is_some()
        || source
            .modified_ms
            .is_some_and(|ms| now_ms.saturating_sub(ms) <= RECENT_MS);
    let mut unwritten = false;
    let (identity, record_count, settled_count, events) = if recent {
        let branch = sessions::branch_state(paths, &source.key)?;
        // A file replaced since the catalog read it, or one read only in
        // part, cannot say whether its last reply is still the last one: the
        // stream counts as an error and its cursor stays where it is.
        anyhow::ensure!(
            branch.session_id == source.id,
            "Pi 会话文件在扫描期间被替换"
        );
        if let Some(error) = &branch.read_error {
            anyhow::bail!("{error}");
        }
        unwritten = settle_unwritten(&branch, &source.activity);
        let (events, settled) = evaluate(&branch, &source.activity, source.modified_ms, now_ms);
        (
            branch.identity.clone(),
            branch.record_count as u64,
            settled,
            events,
        )
    } else {
        let count = source.record_count as u64;
        (
            native_probe::file_identity(&source.path)?,
            count,
            count,
            Vec::new(),
        )
    };
    let stream = NativeStreamSnapshot {
        provider: NativeProvider::Pi,
        session_key: source.key.clone(),
        id: source.id.clone(),
        title: native_probe::notification_title(&source.title, &source.id, &source.cwd),
        identity,
        record_count,
        settled_count,
        events: events.into(),
    };
    Ok((stream, unwritten))
}

/// Whether the registration reports a settled run whose leaf entry is not on
/// the branch yet: the wake-up got ahead of the file, and the run's reply may
/// still be on its way. Until it arrives the last entry on file can be the
/// user message that started the run, which leaves nothing to report, so the
/// session has to be read again. An entry newer than the settle shows that
/// the file has moved past it, as when Pi continued from another entry; a
/// settle without a leaf id cannot tell, and an aborted run reports nothing.
fn settle_unwritten(branch: &BranchState, activity: &SessionActivity) -> bool {
    let Some(registration) = &activity.registration else {
        return false;
    };
    let Some(settled) = registration
        .settled
        .as_ref()
        .filter(|settled| !registration.is_running() && !settled.aborted)
    else {
        return false;
    };
    settled.leaf_id.as_ref().is_some_and(|leaf| {
        branch.entries.iter().all(|entry| {
            &entry.id != leaf && entry.timestamp_ms.is_none_or(|at| at <= settled.at_ms)
        })
    })
}

/// Events of one session, and how many entries are settled: a reply still
/// waiting for its run to settle, or an open dialog, keeps the count below
/// its own position so the staging cursor cannot pass it.
fn evaluate(
    branch: &BranchState,
    activity: &SessionActivity,
    modified_ms: Option<i64>,
    now_ms: i64,
) -> (Vec<NativeTurnEvent>, u64) {
    let mut events = Vec::new();
    let mut settled = branch.record_count as u64;
    if let Some(reply) = last_reply(&branch.entries) {
        match verdict(reply, &branch.entries, activity, modified_ms, now_ms) {
            Verdict::Final(kind) => events.extend(terminal_event(reply, kind, branch)),
            Verdict::Pending => settled = settled.min((reply.seq as u64).saturating_sub(1)),
            Verdict::Nothing => {}
        }
    }
    if let Some(event) = activity
        .registration
        .as_ref()
        .and_then(run_prompt)
        .and_then(|prompt| prompt_event(prompt, &branch.entries))
    {
        settled = settled.min(event.position - 1);
        events.push(event);
    }
    (events, settled)
}

/// The last assistant reply of the branch, unless a user message follows it
/// and a newer turn has begun.
fn last_reply(entries: &[BranchEntry]) -> Option<&BranchEntry> {
    for entry in entries.iter().rev() {
        match entry.role {
            Some(Role::User) => return None,
            Some(Role::Assistant) => return Some(entry),
            _ => {}
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// The run ended with this reply.
    Final(&'static str),
    /// The reply may still be retried or followed up.
    Pending,
    /// The reply ends nothing worth a notification.
    Nothing,
}

fn verdict(
    reply: &BranchEntry,
    entries: &[BranchEntry],
    activity: &SessionActivity,
    modified_ms: Option<i64>,
    now_ms: i64,
) -> Verdict {
    // A retracted reply was a failed attempt that Pi retried or recovered.
    let kind = match reply.stop_reason {
        _ if reply.retracted => return Verdict::Nothing,
        Some(StopReason::Stop) => "completion",
        Some(StopReason::Length | StopReason::Error) => "failure",
        _ => return Verdict::Nothing,
    };
    if let Some(registration) = &activity.registration {
        return reported(reply, kind, registration, entries);
    }
    if activity.occupancy == Occupancy::Inactive {
        return Verdict::Final(kind);
    }
    let quiet = if kind == "completion" {
        STOP_QUIET_MS
    } else {
        FAILURE_QUIET_MS
    };
    if modified_ms.is_some_and(|ms| now_ms.saturating_sub(ms) >= quiet) {
        Verdict::Final(kind)
    } else {
        Verdict::Pending
    }
}

/// Binds the reply to the last settle the extension reported.
fn reported(
    reply: &BranchEntry,
    kind: &'static str,
    registration: &Registration,
    entries: &[BranchEntry],
) -> Verdict {
    if registration.is_running() {
        return Verdict::Pending;
    }
    // No run settled since this process registered: the reply is older.
    let Some(settled) = &registration.settled else {
        return Verdict::Nothing;
    };
    if settled.aborted {
        return Verdict::Nothing;
    }
    let covered = match &settled.leaf_id {
        Some(leaf) => entries
            .iter()
            .find(|entry| &entry.id == leaf)
            .map(|leaf| leaf.seq >= reply.seq),
        None => reply.timestamp_ms.map(|at| at <= settled.at_ms),
    };
    // A reply past the reported leaf belongs to a run whose start has not
    // been recorded yet.
    if covered == Some(true) {
        Verdict::Final(kind)
    } else {
        Verdict::Pending
    }
}

fn clip(text: &str) -> Option<String> {
    let text: String = crate::security::redact_output(text.trim())
        .chars()
        .take(BODY_CHARS)
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

fn terminal_event(
    reply: &BranchEntry,
    kind: &'static str,
    branch: &BranchState,
) -> Option<NativeTurnEvent> {
    let body = match reply.stop_reason {
        Some(StopReason::Stop) => branch
            .last_assistant_text
            .as_deref()
            .and_then(clip)
            .unwrap_or_else(|| "Pi 已完成本轮任务，请打开 Pi 查看结果。".into()),
        Some(StopReason::Length) => "Pi 回复因长度上限而中断，请打开 Pi 查看详情。".into(),
        _ => "Pi 回合未能完成，请打开 Pi 查看详情。".into(),
    };
    Some(NativeTurnEvent {
        prompt_id: None,
        position: reply.seq as u64,
        turn_id: format!("turn:{}", reply.id),
        kind: kind.into(),
        body,
        timestamp_ms: reply.timestamp_ms?,
        background: false,
    })
}

/// The open dialog, if a run opened it. Whatever opens while Pi is idle, such as
/// the menu of an extension command, the user has just asked for. A dialog that
/// outlives its run started before the settle.
fn run_prompt(registration: &Registration) -> Option<&RegisteredPrompt> {
    registration.prompt.as_ref().filter(|prompt| {
        registration.is_running()
            || registration
                .settled
                .as_ref()
                .is_some_and(|settled| prompt.started_at_ms <= settled.at_ms)
    })
}

/// The dialog sits right after the entry it opened on: the leaf the extension
/// recorded, else the last entry written before it. Entries appended later
/// do not move it, so a recheck finds the same position.
fn prompt_event(prompt: &RegisteredPrompt, entries: &[BranchEntry]) -> Option<NativeTurnEvent> {
    let id = prompt.id.as_str();
    if id.is_empty() || id.len() > PROMPT_ID_BYTES || id.chars().any(char::is_control) {
        return None;
    }
    let opened_after = prompt
        .leaf_id
        .as_deref()
        .and_then(|leaf| entries.iter().find(|entry| entry.id == leaf))
        .or_else(|| {
            entries.iter().rev().find(|entry| {
                entry
                    .timestamp_ms
                    .is_some_and(|at| at <= prompt.started_at_ms)
            })
        });
    let authorization = prompt.kind == "confirm";
    let body = prompt.title.as_deref().and_then(clip).unwrap_or_else(|| {
        if authorization {
            "Pi 正在等待你确认操作，请打开 Pi 处理。".into()
        } else {
            "Pi 正在等待你的回复，请打开 Pi 处理。".into()
        }
    });
    Some(NativeTurnEvent {
        prompt_id: None,
        position: opened_after.map_or(0, |entry| entry.seq as u64) + 1,
        turn_id: format!("prompt:{id}"),
        kind: if authorization {
            "authorization"
        } else {
            "reply_needed"
        }
        .into(),
        body,
        timestamp_ms: prompt.started_at_ms,
        background: false,
    })
}
