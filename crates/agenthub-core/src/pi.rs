//! Pi coding agent (`pi`) native sessions: read-only history, occupancy, and
//! guarded management of `<sessions>/[--<cwd>--/]<timestamp>_<id>.jsonl`.
pub mod activity;
pub mod extension;
pub mod notifications;
pub mod sessions;

use anyhow::{ensure, Result};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug)]
pub struct PiPaths {
    /// Pi agent directory (`PI_CODING_AGENT_DIR`, default `~/.pi/agent`).
    pub agent_dir: PathBuf,
    /// Session root (`PI_CODING_AGENT_SESSION_DIR`, default `<agent_dir>/sessions`).
    pub sessions: PathBuf,
    /// Per-process status registrations written by the managed extension.
    /// AgentHub only reads this directory.
    pub status_dir: PathBuf,
}

impl PiPaths {
    pub fn default_for_user() -> Result<Self> {
        let agent_dir = expand_tilde(crate::platform::provider_root(
            "PI_CODING_AGENT_DIR",
            ".pi/agent",
        )?)?;
        let sessions = match std::env::var_os("PI_CODING_AGENT_SESSION_DIR")
            .filter(|value| !value.is_empty())
        {
            Some(dir) => expand_tilde(PathBuf::from(dir))?,
            None => agent_dir.join("sessions"),
        };
        Ok(Self {
            status_dir: agent_dir.join("agenthub-status"),
            agent_dir,
            sessions,
        })
    }

    /// Standard layout below one agent directory.
    pub fn at(agent_dir: impl Into<PathBuf>) -> Self {
        let agent_dir = agent_dir.into();
        Self {
            sessions: agent_dir.join("sessions"),
            status_dir: agent_dir.join("agenthub-status"),
            agent_dir,
        }
    }
}

/// Pi expands a leading `~` in both directory variables.
fn expand_tilde(path: PathBuf) -> Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) if rest.as_os_str().is_empty() => crate::platform::current_home(),
        Ok(rest) => Ok(crate::platform::current_home()?.join(rest)),
        Err(_) => Ok(path),
    }
}

/// A session key is the file path relative to the session root: `<file>.jsonl`
/// for a flat custom directory, or `<project dir>/<file>.jsonl`.
pub(crate) fn validate_session_key(key: &str) -> Result<()> {
    let segments: Vec<&str> = key.split('/').collect();
    ensure!(
        !key.is_empty()
            && key.len() <= 512
            && segments.len() <= 2
            && !key.chars().any(|c| c.is_control() || c == '\\')
            && key.ends_with(".jsonl")
            && segments.iter().all(|segment| {
                let mut components = Path::new(segment).components();
                matches!(components.next(), Some(Component::Normal(name)) if name == *segment)
                    && components.next().is_none()
            }),
        "无效的 Pi 会话定位键"
    );
    Ok(())
}

pub(crate) fn evict_idle_caches(max_idle: std::time::Duration) {
    sessions::evict_idle_fold_cache(max_idle);
    activity::evict_idle_cache(max_idle);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_keys_accept_only_one_or_two_plain_jsonl_segments() {
        for key in [
            "2026-01-01T00-00-00-000Z_0190aaaa.jsonl",
            "--Users-example-project--/2026-01-01T00-00-00-000Z_0190aaaa.jsonl",
        ] {
            validate_session_key(key).unwrap_or_else(|error| panic!("{key}: {error}"));
        }
        for key in [
            "",
            "session.json",
            "/absolute.jsonl",
            "../escape.jsonl",
            "dir/../escape.jsonl",
            "./session.jsonl",
            "dir//session.jsonl",
            "dir/",
            "a/b/c.jsonl",
            "dir\\session.jsonl",
            "dir/line\nbreak.jsonl",
            "dir/nul\0.jsonl",
        ] {
            assert!(
                validate_session_key(key).is_err(),
                "{key:?} must be rejected"
            );
        }
    }

    #[test]
    fn tilde_expands_like_pi_and_other_paths_are_kept() {
        let home = crate::platform::current_home().unwrap();
        assert_eq!(expand_tilde(PathBuf::from("~")).unwrap(), home);
        assert_eq!(
            expand_tilde(PathBuf::from("~/custom/agent")).unwrap(),
            home.join("custom/agent")
        );
        for kept in ["/fixture/agent", "~other/agent", "relative/agent"] {
            assert_eq!(
                expand_tilde(PathBuf::from(kept)).unwrap(),
                PathBuf::from(kept)
            );
        }
        let paths = PiPaths::at("/fixture/agent");
        assert_eq!(paths.sessions, PathBuf::from("/fixture/agent/sessions"));
        assert_eq!(
            paths.status_dir,
            PathBuf::from("/fixture/agent/agenthub-status")
        );
    }
}
