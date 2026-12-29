//! Native provider terminal-turn detection. Provider files are only read here
//! and no provider CLI is started. The Claude hook carries the event itself;
//! the Grok, Antigravity, and Pi hooks name the session whose files this
//! module then reads, and the monitor's scans reconcile whatever they missed.
use crate::config::Config;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(crate) fn notification_title(title: &str, id: &str, cwd: &str) -> String {
    if !title.trim().is_empty()
        && title != id
        && !matches!(title.trim(), "未命名会话" | "未命名线程")
    {
        title.into()
    } else {
        Path::new(cwd)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeProvider {
    Grok,
    GrokBot,
    #[serde(rename = "claude_code")]
    Claude,
    Antigravity,
    Dsh,
    Pi,
}
impl NativeProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grok => "grok",
            Self::GrokBot => "grokbot",
            Self::Claude => "claude_code",
            Self::Antigravity => "antigravity",
            Self::Dsh => "dsh",
            Self::Pi => "pi",
        }
    }
    pub fn local_only(self) -> bool {
        matches!(self, Self::Dsh | Self::GrokBot)
    }
    pub(crate) fn tracks_settled_claims(self) -> bool {
        matches!(
            self,
            Self::Antigravity | Self::Dsh | Self::GrokBot | Self::Pi
        )
    }
    pub fn enabled(self, config: &Config) -> bool {
        config.probe.enabled
            && config.probe.notifications.enabled
            && match self {
                Self::Grok => config.probe.notifications.notify_grok,
                Self::GrokBot => config.probe.notifications.notify_grokbot,
                Self::Claude => config.probe.notifications.notify_claude,
                Self::Antigravity => config.probe.notifications.notify_antigravity,
                Self::Dsh => config.probe.notifications.notify_dsh,
                Self::Pi => config.probe.notifications.notify_pi,
            }
    }
    pub fn event_enabled(self, config: &Config, kind: &str) -> bool {
        match (self, kind) {
            (Self::GrokBot, "completion" | "reply_needed" | "authorization") => {
                config.probe.notifications.notify_grokbot
            }
            (Self::Claude, "completion") => config.probe.notifications.notify_claude_completion,
            (Self::Claude, "failure") => config.probe.notifications.notify_claude_failure,
            (Self::Claude, "reply_needed" | "authorization") => {
                config.probe.notifications.notify_claude_reply_needed
            }
            (Self::Grok, "completion") => config.probe.notifications.notify_grok_completion,
            (Self::Grok, "failure") => config.probe.notifications.notify_grok_failure,
            (Self::Grok, "reply_needed" | "authorization") => {
                config.probe.notifications.notify_grok_reply_needed
            }
            (Self::Antigravity, "completion") => {
                config.probe.notifications.notify_antigravity_completion
            }
            (Self::Antigravity, "failure") => config.probe.notifications.notify_antigravity_failure,
            (Self::Antigravity, "reply_needed") => {
                config.probe.notifications.notify_antigravity_reply_needed
            }
            (Self::Antigravity, "authorization") => {
                config.probe.notifications.notify_antigravity_authorization
            }
            (Self::Dsh, "completion") => config.probe.notifications.notify_dsh_completion,
            (Self::Dsh, "failure") => config.probe.notifications.notify_dsh_failure,
            (Self::Dsh, "reply_needed") => config.probe.notifications.notify_dsh_reply_needed,
            (Self::Dsh, "authorization") => config.probe.notifications.notify_dsh_authorization,
            (Self::Pi, "completion") => config.probe.notifications.notify_pi_completion,
            (Self::Pi, "failure") => config.probe.notifications.notify_pi_failure,
            (Self::Pi, "reply_needed") => config.probe.notifications.notify_pi_reply_needed,
            (Self::Pi, "authorization") => config.probe.notifications.notify_pi_authorization,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeTurnEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    pub position: u64,
    pub turn_id: String,
    pub kind: String,
    pub body: String,
    pub timestamp_ms: i64,
    /// A completed turn whose session still ran background work of its own:
    /// the notification is held until [`background_work`] says otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
}

/// Longest time a completion waits for the background work its turn left
/// running, from the end of that turn. A server started in the background may
/// never end.
pub const BACKGROUND_HOLD_CAP_MS: i64 = 4 * 60 * 60 * 1000;
/// How long the work has to be over before the completion is sent: most
/// providers wake the session with a new turn, which reports for itself.
const BACKGROUND_QUIET_MS: i64 = 15_000;

/// What the session's own records say about the background work a completed
/// turn left running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundWork {
    Running,
    /// Nothing is left running; the last work ended at this time.
    Finished {
        at_ms: i64,
    },
    /// The process that owned the session is verifiably gone, and its work
    /// with it.
    Exited,
    /// The session moved on: another turn started or the user wrote again.
    Superseded,
    /// The records cannot answer right now. Never read as an exit.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldDecision {
    Keep,
    Release,
    Drop,
}

impl BackgroundWork {
    /// What to do with a completion that ended at `ended_ms`.
    pub fn decide(self, ended_ms: i64, now_ms: i64) -> HoldDecision {
        match self {
            Self::Superseded => HoldDecision::Drop,
            Self::Exited => HoldDecision::Release,
            Self::Finished { at_ms } if now_ms - at_ms >= BACKGROUND_QUIET_MS => {
                HoldDecision::Release
            }
            _ if now_ms - ended_ms >= BACKGROUND_HOLD_CAP_MS => HoldDecision::Release,
            _ => HoldDecision::Keep,
        }
    }
}

/// The background work behind a held completion of a provider whose session
/// files this module reads. Antigravity answers through its live endpoints.
pub fn background_work(
    provider: NativeProvider,
    session_key: &str,
    id: &str,
    event: &NativeTurnEvent,
) -> Result<BackgroundWork> {
    match provider {
        NativeProvider::Claude => crate::claude::background_work(session_key, event),
        NativeProvider::Grok => {
            crate::grok::background_work(&crate::grok::GrokPaths::default_for_user()?, id, event)
        }
        NativeProvider::Dsh => crate::dsh::notifications::background_work(session_key, id, event),
        // These providers never leave work of their own behind a completed turn.
        NativeProvider::GrokBot | NativeProvider::Pi | NativeProvider::Antigravity => {
            Ok(BackgroundWork::Unknown)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeStreamSnapshot {
    pub provider: NativeProvider,
    pub session_key: String,
    pub id: String,
    pub title: String,
    pub identity: String,
    pub record_count: u64,
    pub settled_count: u64,
    pub events: std::sync::Arc<Vec<NativeTurnEvent>>,
}
impl NativeStreamSnapshot {
    pub fn key(&self) -> String {
        hex::encode(Sha256::digest(format!(
            "{}\0{}\0{}",
            self.provider.as_str(),
            self.session_key,
            self.identity
        )))
    }
    pub fn prompt_event_key(&self, prompt: &str, kind: &str, instance: &str) -> String {
        hex::encode(Sha256::digest(format!(
            "claude-prompt\0{instance}\0{}\0{prompt}\0{kind}",
            self.key()
        )))
    }
    pub fn event_key(&self, event: &NativeTurnEvent) -> String {
        hex::encode(Sha256::digest(format!(
            "{}\0{}\0{}",
            self.key(),
            event.turn_id,
            event.kind
        )))
    }
}

#[derive(Debug, Clone, Default)]
pub struct NativeScan {
    pub streams: Vec<NativeStreamSnapshot>,
    pub errors: usize,
    /// Something this scan saw can end a turn that no hook will report: a
    /// Grok turn ended while its terminal records were still being written,
    /// a Pi process runs without a registration that wakes the monitor, or a
    /// Pi run settled before its end reached the session file. A turn merely
    /// in progress does not count.
    pub needs_followup: bool,
}

pub fn event_category(event: &NativeTurnEvent) -> &str {
    if event.kind == "reply_needed" && event.turn_id.contains(":permission:") {
        "authorization"
    } else {
        &event.kind
    }
}
pub fn same_event(current: &NativeTurnEvent, queued: &NativeTurnEvent) -> bool {
    current.position == queued.position
        && current.turn_id == queued.turn_id
        && event_category(current) == event_category(queued)
        && current.body == queued.body
        && current.timestamp_ms == queued.timestamp_ms
        && queued
            .prompt_id
            .as_ref()
            .is_none_or(|p| current.prompt_id.as_ref() == Some(p))
}

pub fn file_identity(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "notification source must be a regular file"
    );
    let canonical = path.canonicalize()?;
    let mut digest = Sha256::new();
    digest.update(canonical.as_os_str().as_encoded_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        digest.update(metadata.dev().to_le_bytes());
        digest.update(metadata.ino().to_le_bytes());
    }
    Ok(hex::encode(digest.finalize()))
}

/// Rechecks one queued event right before it is sent. `session_key` and `id`
/// are those it was staged under; Pi reads only the session file at the key.
pub fn scan_event(
    provider: NativeProvider,
    session_key: &str,
    id: &str,
    event: &NativeTurnEvent,
) -> Result<NativeScan> {
    match provider {
        NativeProvider::Grok => crate::grok::notification_for_event(
            &crate::grok::GrokPaths::default_for_user()?,
            id,
            event,
        ),
        NativeProvider::Dsh => crate::dsh::notifications::scan_selected(
            &crate::dsh::DshPaths::default_for_user()?,
            Some(id),
        ),
        NativeProvider::GrokBot => crate::grokbot::scan_selected(
            &crate::grokbot::GrokBotPaths::default_for_user()?,
            Some(id),
        ),
        NativeProvider::Pi => Ok(crate::pi::notifications::scan_key(
            &crate::pi::PiPaths::default_for_user()?,
            session_key,
            id,
        )),
        NativeProvider::Claude | NativeProvider::Antigravity => {
            anyhow::bail!("native event scan is not supported for {provider:?}")
        }
    }
}

/// The one session a hook names, read without the provider's other sessions.
/// The flag is false while the session's terminal records are still being
/// written, so the hook may read it again within its time budget.
pub fn scan_session(provider: NativeProvider, id: &str) -> Result<(NativeScan, bool)> {
    match provider {
        NativeProvider::Grok => {
            crate::grok::notification_for_session(&crate::grok::GrokPaths::default_for_user()?, id)
        }
        NativeProvider::Pi => {
            crate::pi::notifications::scan_registered(&crate::pi::PiPaths::default_for_user()?, id)
        }
        _ => anyhow::bail!("native session scan is not supported for {provider:?}"),
    }
}

pub fn scan(provider: NativeProvider) -> Result<NativeScan> {
    match provider {
        NativeProvider::GrokBot => {
            crate::grokbot::scan(&crate::grokbot::GrokBotPaths::default_for_user()?)
        }
        NativeProvider::Claude => {
            crate::claude::notification_snapshots(&crate::claude::ClaudePaths::default_for_user()?)
        }
        NativeProvider::Grok => {
            crate::grok::notification_snapshots(&crate::grok::GrokPaths::default_for_user()?)
        }
        NativeProvider::Dsh => {
            crate::dsh::notifications::scan(&crate::dsh::DshPaths::default_for_user()?)
        }
        NativeProvider::Pi => {
            crate::pi::notifications::scan(&crate::pi::PiPaths::default_for_user()?)
        }
        NativeProvider::Antigravity => {
            anyhow::bail!("Antigravity requires the local native transport")
        }
    }
}

pub fn timestamp(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .map(|n| {
            if n.abs() < 100_000_000_000 {
                n.saturating_mul(1000)
            } else {
                n
            }
        })
        .or_else(|| {
            value
                .as_str()
                .and_then(|s| (s).parse::<jiff::Timestamp>().ok())
                .map(|ts| ts.as_millisecond())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_subject_uses_project_when_native_title_is_missing() {
        for title in ["", "fixture-id", "未命名会话", "未命名线程"] {
            assert_eq!(
                notification_title(title, "fixture-id", "/fixture/project"),
                "project"
            );
        }
        assert_eq!(
            notification_title("Named session", "fixture-id", "/fixture/project"),
            "Named session"
        );
    }

    #[test]
    fn a_hold_ends_on_quiet_exit_new_turn_or_cap_but_never_on_missing_evidence() {
        use {BackgroundWork::*, HoldDecision::*, BACKGROUND_HOLD_CAP_MS as CAP};
        let ended = 1_000_000;
        for (work, now, expected) in [
            (Running, ended + 1, Keep),
            (Unknown, ended + CAP - 1, Keep),
            (Running, ended + CAP, Release),
            (Unknown, ended + CAP, Release),
            (
                Finished {
                    at_ms: ended + 60_000,
                },
                ended + 74_999,
                Keep,
            ),
            (
                Finished {
                    at_ms: ended + 60_000,
                },
                ended + 75_000,
                Release,
            ),
            (Exited, ended + 1, Release),
            (Superseded, ended + 1, Drop),
            (Superseded, ended + CAP, Drop),
        ] {
            assert_eq!(work.decide(ended, now), expected, "{work:?} at {now}");
        }
    }
}
