//! Reports a finished Codex turn whose Stop hook did not.
use super::{build_probe_event, question_monitor::CodexThread, record_probe_event_with_bark};
use agenthub_core::{
    codex::{self, CompletedTurn, RolloutMessageSelection, ThreadSummary},
    config::Config,
    db::{CodexTurnClaim, PanelDb, CODEX_COMPLETION_BASELINE},
    file_stamp::FileStamp,
    probe::{ProbeBuiltEvent, ProbeEventInput},
    read_tasks::spawn_blocking,
};
use anyhow::Result;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::UNIX_EPOCH,
};

/// The Stop hook runs before Codex records the end of the turn, and its helper
/// ends within five seconds. Claims, not this wait, keep a turn from being
/// reported twice.
const HOOK_GRACE_MS: i64 = 6_000;
/// Older turns stay unreported. Claims are kept for at least seven days, so
/// none is gone while its turn could still be found here.
const MAX_AGE_MS: i64 = 24 * 60 * 60 * 1_000;

/// The rollouts of the last round that have nothing left to report.
static SETTLED: Mutex<Option<HashMap<PathBuf, FileStamp>>> = Mutex::new(None);

/// The claim the Stop hook and this monitor share on a completed turn.
pub(crate) fn turn_claim(event: &ProbeBuiltEvent) -> Option<CodexTurnClaim> {
    if event.kind != "completion" {
        return None;
    }
    let (thread_id, turn_id) = event.thread_id.as_deref().zip(event.turn_id.as_deref())?;
    Some(CodexTurnClaim {
        key: claim_key(thread_id, turn_id),
        monitor: event.payload["scan_source"] == "completion-monitor",
    })
}

fn claim_key(thread_id: &str, turn_id: &str) -> String {
    format!(
        "probe_completion_delivery:{}",
        hex::encode(Sha256::digest(format!("{thread_id}:{turn_id}").as_bytes()))
    )
}

/// None when the turn's reply waits for the user, which the question monitors
/// report, or is no reply at all.
fn event_for(
    config: &Config,
    thread: &ThreadSummary,
    path: &Path,
    turn: &CompletedTurn,
    reply: &RolloutMessageSelection,
) -> Option<ProbeBuiltEvent> {
    let mut event = build_probe_event(
        config,
        ProbeEventInput::hook_stop_with_context(
            Some(&thread.id),
            Some(&turn.turn_id),
            Some(&thread.id),
            path.to_str(),
            Some(&reply.message),
            "hook-stop",
        )
        .with_body_source(Some(&reply.source))
        .with_thread_title(Some(&thread.title))
        .with_completion_monitor_source(),
    );
    event.payload["notification_source_ms"] = json!(turn.completed_at_ms);
    (event.kind == "completion" && codex::assistant_feedback_request(&event.bark_body).is_none())
        .then_some(event)
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Reads the rollouts that changed since the last round. Returns whether a
/// finished turn is still left to its Stop hook: only another round reports
/// it, as its rollout may not change again.
pub(crate) async fn run_with_threads(
    tick_config: &super::notification_delivery::ConfigLoader<'_>,
    fresh_config: &super::notification_delivery::ConfigLoader<'_>,
    db: &PanelDb,
    threads: &[CodexThread],
) -> Result<bool> {
    let synced_config = db.sync_notification_channels_from_config(fresh_config)?;
    let config = &tick_config()?;
    let Some(since) = db
        .current_notification_baseline(CODEX_COMPLETION_BASELINE)?
        .filter(|_| {
            config.probe.codex_completions_enabled()
                && synced_config.probe.codex_completions_enabled()
        })
    else {
        return Ok(false);
    };
    let oldest = since.max(now_ms() - MAX_AGE_MS);
    let settled = SETTLED
        .lock()
        .ok()
        .and_then(|mut settled| settled.take())
        .unwrap_or_default();
    let candidates: Vec<(usize, String, PathBuf)> = threads
        .iter()
        .take(config.probe.recent_limit.clamp(1, 200))
        .enumerate()
        .filter(|(_, (_, identity))| identity.suppression_reason().is_none())
        .filter_map(|(index, (thread, _))| {
            Some((index, thread.id.clone(), thread.rollout_path.clone()?))
        })
        .collect();
    let scanned = spawn_blocking(move || {
        candidates
            .into_iter()
            .filter_map(|(index, id, path)| {
                // Taken before the read, so a later change is read again.
                let stamp = FileStamp::of_followed(&path)?;
                let modified_ms = stamp
                    .modified
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(i64::MAX, |time| time.as_millis() as i64);
                let turn = if settled.get(&path) == Some(&stamp) || modified_ms < oldest {
                    None
                } else {
                    // An unreadable rollout is read again on the next round.
                    codex::rollout_completed_turn(&path, &id).ok()?
                };
                Some((index, path, stamp, turn))
            })
            .collect::<Vec<_>>()
    })
    .await?;
    let mut settled = HashMap::new();
    let mut waiting = false;
    for (index, path, stamp, turn) in scanned {
        let (thread, _) = &threads[index];
        if let Some(turn) = turn.filter(|turn| turn.completed_at_ms > oldest) {
            if now_ms() - turn.completed_at_ms < HOOK_GRACE_MS {
                waiting = true;
                continue;
            }
            if db
                .get_setting(&claim_key(&thread.id, &turn.turn_id))?
                .is_none()
            {
                let (rollout, turn_id) = (path.clone(), turn.turn_id.clone());
                let reply = spawn_blocking(move || {
                    codex::rollout_hook_stop_message_selection(&rollout, Some(&turn_id))
                })
                .await?;
                let Ok(reply) = reply else {
                    continue;
                };
                if let Some(event) =
                    reply.and_then(|reply| event_for(config, thread, &path, &turn, &reply))
                {
                    record_probe_event_with_bark(fresh_config, db, event).await?;
                }
            }
        }
        settled.insert(path, stamp);
    }
    if let Ok(mut last) = SETTLED.lock() {
        *last = Some(settled);
    }
    Ok(waiting)
}

#[cfg(test)]
mod tests;
