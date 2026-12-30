//! Shared by the Linux service and the desktop's port-free monitor helper.
use super::notification_delivery::{self, ConfigLoader};
use agenthub_core::{
    config::Config,
    db::PanelDb,
    native_probe::{self, NativeProvider, NativeScan},
    watch::{Changes, Watch, WatchList},
};
use anyhow::Result;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::Notify;

const PROVIDERS: [NativeProvider; 6] = [
    NativeProvider::Grok,
    NativeProvider::GrokBot,
    NativeProvider::Claude,
    NativeProvider::Antigravity,
    NativeProvider::Dsh,
    NativeProvider::Pi,
];
/// Shortest interval between two complete reads of a source whose files did
/// not change.
const RECONCILE_FLOOR_MS: i64 = 300_000;
/// An event whose source stays unreadable for this long is old news.
const UNREADABLE_LIFETIME_MS: i64 = 3_600_000;
/// A turn whose session has not settled this long after its end will not do
/// so on its own; until then its event is looked at on every wake-up.
const SETTLING_MS: i64 = 10_000;
/// How often a hook reads its session while the session's terminal records
/// are still being written, and how long it waits in between: the bound
/// Antigravity's `scan_one` uses.
pub(crate) const HOOK_READS: usize = 8;
pub(crate) const HOOK_REREAD_DELAY: Duration = Duration::from_millis(250);

/// The configured interval, for whatever has no file to watch.
pub(crate) fn poll_ms(config: &Config) -> i64 {
    config.probe.poll_seconds.clamp(5, 3_600) as i64 * 1000
}

/// A wall-clock deadline. The monotonic clock stops while macOS sleeps, and
/// a deadline that passed meanwhile has to be due on waking.
#[derive(Default)]
pub(crate) struct Timer {
    set_ms: i64,
    due_ms: i64,
}

impl Timer {
    /// A clock set back also ends the wait.
    pub(crate) fn due(&self, now_ms: i64) -> bool {
        now_ms >= self.due_ms || now_ms < self.set_ms
    }

    pub(crate) fn set(&mut self, now_ms: i64, wait_ms: i64) {
        self.set_ms = now_ms;
        self.due_ms = now_ms.saturating_add(wait_ms);
    }

    /// Whether the wait is over. If so, the next one of `wait_ms` starts.
    pub(crate) fn lapsed(&mut self, now_ms: i64, wait_ms: i64) -> bool {
        let due = self.due(now_ms);
        if due {
            self.set(now_ms, wait_ms);
        }
        due
    }

    /// Ends the wait after `wait_ms` at the latest.
    pub(crate) fn shorten(&mut self, now_ms: i64, wait_ms: i64) {
        self.due_ms = self.due_ms.min(now_ms.saturating_add(wait_ms));
    }
}

/// When one source is read: once a watched file differs from what the last
/// read started from, and completely when the timer is due. A new source is
/// due at once.
#[derive(Default)]
pub(crate) struct Source {
    watch: Watch,
    timer: Timer,
}

/// What a source has to read now.
pub(crate) struct Due {
    now_ms: i64,
    /// The timer is due: read everything, not only what changed.
    pub(crate) complete: bool,
    /// State of the changed files from before the read. A write during the
    /// read is another change.
    changes: Changes,
}

impl Due {
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        self.changes.iter().map(|(path, _)| path.clone()).collect()
    }
}

impl Source {
    /// Whether the watched files have to be listed again first.
    pub(crate) fn needs_list(&self, now_ms: i64) -> bool {
        self.timer.due(now_ms) || self.watch.outdated()
    }

    pub(crate) fn list(&mut self, list: WatchList) {
        self.watch.replace(list);
    }

    pub(crate) fn due(&self, now_ms: i64) -> Option<Due> {
        let complete = self.timer.due(now_ms);
        let changes = self.watch.changes();
        (complete || !changes.is_empty()).then_some(Due {
            now_ms,
            complete,
            changes,
        })
    }

    /// The read is over and its result stored. When it failed, or left
    /// something open that no file will announce, everything is read again
    /// after `again_ms`, or earlier if a file changes.
    pub(crate) fn done(&mut self, due: Due, again_ms: Option<i64>, poll_ms: i64) {
        self.watch.record(due.changes);
        if due.complete {
            self.timer.set(due.now_ms, poll_ms.max(RECONCILE_FLOOR_MS));
        }
        if let Some(wait_ms) = again_ms {
            self.retry(due.now_ms, wait_ms);
        }
    }

    /// Reads everything again after `wait_ms` at the latest.
    pub(crate) fn retry(&mut self, now_ms: i64, wait_ms: i64) {
        self.timer.shorten(now_ms, wait_ms);
    }
}

/// The native providers as the monitor's scan loop reads them. Kept in
/// memory only: a new process, or a changed configuration or database,
/// starts with a complete read of each.
pub(crate) struct NativeSources {
    config_path: PathBuf,
    sources: HashMap<NativeProvider, (Option<PathBuf>, Source)>,
}

impl NativeSources {
    pub(crate) fn new(config_path: &Path) -> Self {
        Self {
            config_path: config_path.to_path_buf(),
            sources: HashMap::new(),
        }
    }

    /// Reads and stages what is due, announcing each result to the delivery
    /// loop. One provider's failure does not hold up the others.
    pub(crate) async fn scan(
        &mut self,
        config: &Config,
        fresh_config: &ConfigLoader<'_>,
        db: &PanelDb,
        now_ms: i64,
        found: &Notify,
    ) {
        for provider in PROVIDERS {
            if provider.local_only() && !cfg!(target_os = "macos") {
                continue;
            }
            match self
                .scan_provider(provider, config, fresh_config, db, now_ms)
                .await
            {
                Ok(true) => found.notify_one(),
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    provider = provider.as_str(),
                    "native provider notification scan failed: {}",
                    super::safe_probe_monitor_error(&error.to_string())
                ),
            }
        }
    }

    /// Returns whether anything was read.
    async fn scan_provider(
        &mut self,
        provider: NativeProvider,
        config: &Config,
        fresh_config: &ConfigLoader<'_>,
        db: &PanelDb,
        now_ms: i64,
    ) -> Result<bool> {
        let poll_ms = poll_ms(config);
        let root = provider_root(provider);
        let (known_root, source) = self.sources.entry(provider).or_default();
        if *known_root != root {
            (*known_root, *source) = (root, Source::default());
        }
        if !provider.enabled(config) {
            // Nothing is watched, so this runs for a new configuration and
            // at each reconciliation.
            let Some(due) = source.due(now_ms) else {
                return Ok(false);
            };
            let stored = db.stage_native_notifications_with_precheck(
                provider,
                &NativeScan::default(),
                Some(config),
                fresh_config,
                false,
                false,
            );
            source.done(due, stored.is_err().then_some(poll_ms), poll_ms);
            return stored.map(|_| false);
        }
        if source.needs_list(now_ms) {
            // Without a list the timer alone decides; the scan it starts
            // meets and counts the same failure.
            let list = agenthub_core::read_tasks::spawn_blocking(move || {
                native_probe::watch_list(provider)
            });
            source.list(list.await.ok().and_then(Result::ok).unwrap_or_default());
        }
        let Some(due) = source.due(now_ms) else {
            return Ok(false);
        };
        let (scan, complete) = if due.complete {
            (scan(provider).await, true)
        } else {
            scan_changes(provider, due.paths()).await
        };
        let scan = scan.unwrap_or(NativeScan {
            errors: 1,
            ..NativeScan::default()
        });
        // A partial scan leaves the provider's scan statistics alone: they
        // keep describing its last complete one.
        let news = if complete {
            Ok(true)
        } else {
            db.native_scan_has_news(provider, &scan)
        };
        let stored = news.and_then(|news| {
            if !news {
                return Ok(0);
            }
            db.stage_native_notifications_with_precheck(
                provider,
                &scan,
                Some(config),
                fresh_config,
                provider == NativeProvider::Claude && claude_hooked(&self.config_path),
                complete,
            )
        });
        // The Antigravity app tells nothing through files.
        let again = stored.is_err()
            || scan.errors > 0
            || scan.needs_followup
            || (due.complete && provider == NativeProvider::Antigravity);
        source.done(due, again.then_some(poll_ms), poll_ms);
        stored.map(|_| true)
    }
}

/// The data root a provider's scan reads.
fn provider_root(provider: NativeProvider) -> Option<PathBuf> {
    match provider {
        NativeProvider::Claude => agenthub_core::claude::ClaudePaths::default_for_user()
            .ok()
            .map(|paths| paths.projects),
        NativeProvider::Grok => agenthub_core::grok::GrokPaths::default_for_user()
            .ok()
            .map(|paths| paths.home),
        NativeProvider::GrokBot => agenthub_core::grokbot::GrokBotPaths::default_for_user()
            .ok()
            .map(|paths| paths.persistence),
        NativeProvider::Antigravity => {
            agenthub_core::antigravity::sessions::AntigravityPaths::default_for_user()
                .ok()
                .and_then(|paths| paths.cli_home)
        }
        NativeProvider::Dsh => agenthub_core::dsh::DshPaths::default_for_user()
            .ok()
            .map(|paths| paths.home),
        NativeProvider::Pi => agenthub_core::pi::PiPaths::default_for_user()
            .ok()
            .map(|paths| paths.sessions),
    }
}

/// Whether the managed Claude hook reports to this instance: it runs the
/// same binary, which the monitor itself is, with this configuration file.
/// A scan then stages its events under the keys the hook claims.
fn claude_hooked(config_path: &Path) -> bool {
    use agenthub_core::claude::hooks::{
        manage_provider, ClaudeHooksAction, ClaudeHooksRequest, HookProvider,
    };
    std::env::current_exe().is_ok_and(|binary| {
        manage_provider(
            HookProvider::Claude,
            &binary,
            config_path,
            ClaudeHooksRequest {
                action: ClaudeHooksAction::Status,
                confirmed: false,
            },
        )
        .is_ok_and(|status| status.installed)
    })
}

/// Runs a Grok, Pi, or Antigravity hook. A hook that names its session reads
/// only that session and delivers only its notifications, ahead of any
/// backlog; other sessions wait for the monitor. Without a session the hook
/// scans and delivers the whole provider.
pub(crate) async fn run_provider_hook(
    config_path: &Path,
    provider: NativeProvider,
    selected: Option<&str>,
) -> Result<()> {
    let cache = super::monitor_start::DaemonMonitorCache::default();
    let load_config = || cache.load_config(config_path);
    let config = load_config()?;
    if !provider.enabled(&config) {
        return Ok(());
    }
    let db = super::open_panel_db(&config)?;
    let selected = selected.map(str::trim).filter(|id| !id.is_empty());
    // A named session recovers only its own interrupted sends; the monitor
    // recovers the others on every tick.
    let retired = db.recover_interrupted_native_thread_deliveries(Some(provider), selected)?;
    if retired > 0 {
        tracing::warn!(retired, "retired unreadable interrupted native deliveries");
    }
    let scan = match selected {
        Some(id) => scan_session(provider, id).await,
        None => scan(provider).await,
    }
    .unwrap_or(NativeScan {
        errors: 1,
        ..NativeScan::default()
    });
    db.stage_native_notifications_from_config(
        provider,
        &scan,
        &load_config,
        false,
        selected.is_none(),
    )?;
    deliver_pending(&load_config, &db, Some(provider), selected).await?;
    Ok(())
}

/// Reads the session a hook names. Grok and Pi read it again while its
/// terminal records are still being written, as Antigravity's `scan_one`
/// does for its own sessions.
async fn scan_session(provider: NativeProvider, id: &str) -> Result<NativeScan> {
    if provider == NativeProvider::Antigravity {
        return super::antigravity::scan_one(id).await;
    }
    let mut reads = 0;
    loop {
        let session = id.to_owned();
        let (scan, settled) = agenthub_core::read_tasks::spawn_blocking(move || {
            native_probe::scan_session(provider, &session)
        })
        .await??;
        reads += 1;
        if settled || reads >= HOOK_READS {
            return Ok(scan);
        }
        tokio::time::sleep(HOOK_REREAD_DELAY).await;
    }
}

/// Returns whether an event was left whose session only needs a moment more.
pub(crate) async fn deliver_pending(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    provider: Option<NativeProvider>,
    thread_id: Option<&str>,
) -> Result<bool> {
    let (deliveries, retired) =
        db.pending_native_thread_deliveries_with_retired(100, provider, thread_id)?;
    if retired > 0 {
        tracing::warn!(retired, "retired unreadable pending native deliveries");
    }
    let mut settling = false;
    for delivery in deliveries {
        let config = &load_config()?;
        // One unreadable source must not hold back the other notifications.
        let provider = delivery.provider.as_str();
        let (key, event_ms) = (delivery.event_key.clone(), delivery.event.timestamp_ms);
        match deliver_one(load_config, config, db, delivery).await {
            Ok(Delivered::Done) => {}
            Ok(Delivered::Waiting) => {
                settling |= jiff::Timestamp::now().as_millisecond() - event_ms < SETTLING_MS;
            }
            Ok(Delivered::Unreachable) => break,
            Err(error) => {
                tracing::warn!(
                    provider,
                    "native notification delivery failed: {}",
                    super::safe_probe_monitor_error(&error.to_string())
                );
                if jiff::Timestamp::now().as_millisecond() - event_ms > UNREADABLE_LIFETIME_MS {
                    db.skip_unclaimed_native_delivery(&key)?;
                }
            }
        }
    }
    Ok(settling)
}

enum Delivered {
    /// Handed to the delivery queue, or no longer wanted.
    Done,
    /// The session may still be ending the turn; the event stays pending.
    Waiting,
    /// The push server was unreachable, so the remaining events stay pending
    /// as well.
    Unreachable,
}

/// Everything that reads the source comes before the claim: until then an
/// error leaves the event pending. After it the delivery queue owns the
/// retries.
async fn deliver_one(
    load_config: &ConfigLoader<'_>,
    config: &Config,
    db: &PanelDb,
    mut delivery: agenthub_core::db::NativeDelivery,
) -> Result<Delivered> {
    let enabled = delivery.provider.enabled(config)
        && delivery
            .provider
            .event_enabled(config, &delivery.event.kind);
    if enabled && delivery.provider == NativeProvider::Claude && delivery.event.kind == "completion"
    {
        use agenthub_core::claude::ClaudeHandover;
        match notification_delivery::claude_handover(db, &delivery).await {
            Ok(ClaudeHandover::Wait) => return Ok(Delivered::Waiting),
            Ok(ClaudeHandover::Superseded) => {
                if db.skip_unclaimed_native_delivery(&delivery.event_key)? {
                    return Ok(Delivered::Done);
                }
            }
            Ok(state) => delivery.event.background = state == ClaudeHandover::Hold,
            // Read errors still enter the existing bounded delivery retry path.
            Err(_) => {}
        }
    }
    let prepared = notification_delivery::prepare_native(load_config, db, &delivery).await?;
    if !db.claim_native_delivery(&delivery.event_key)? {
        return Ok(Delivered::Done);
    }
    let outcome =
        notification_delivery::native(load_config, db, &prepared, Duration::from_secs(8)).await?;
    let delivered = if outcome.unreachable() {
        Delivered::Unreachable
    } else {
        Delivered::Done
    };
    db.finish_native_delivery(&delivery, serde_json::to_value(outcome)?)?;
    Ok(delivered)
}

pub(super) async fn scan(provider: NativeProvider) -> Result<NativeScan> {
    if provider == NativeProvider::Antigravity {
        super::antigravity::scan().await
    } else {
        agenthub_core::read_tasks::spawn_blocking(move || native_probe::scan(provider)).await?
    }
}

/// The sessions behind changed files, and whether that was a complete scan:
/// some providers can only be read as a whole.
async fn scan_changes(
    provider: NativeProvider,
    changed: Vec<PathBuf>,
) -> (Result<NativeScan>, bool) {
    if provider == NativeProvider::Antigravity {
        // The changed files belong to the command line; the app is asked on
        // the timer alone.
        return (super::antigravity::scan_cli().await, false);
    }
    if provider == NativeProvider::Claude
        && changed
            .iter()
            .any(|path| path.extension().is_some_and(|x| x == "json"))
    {
        // An event may wait for just this state of its session's process.
        agenthub_core::claude::refresh_notification_owner();
    }
    let changes = agenthub_core::read_tasks::spawn_blocking(move || {
        native_probe::scan_changes(provider, &changed)
    })
    .await
    .map_err(anyhow::Error::from)
    .flatten();
    match changes.transpose() {
        Some(scan) => (scan, false),
        None => (scan(provider).await, true),
    }
}

pub(super) fn native_event_current(
    scan: &NativeScan,
    delivery: &agenthub_core::db::NativeDelivery,
) -> Result<bool> {
    if let Some(stream) = scan.streams.iter().find(|s| {
        s.provider == delivery.provider
            && s.id == delivery.thread_id
            && s.session_key == delivery.session_key
    }) {
        return Ok(stream.event_key(&delivery.event) == delivery.event_key
            && stream.events.iter().any(|e| {
                if delivery.provider == NativeProvider::GrokBot {
                    e.turn_id == delivery.event.turn_id && e.kind == delivery.event.kind
                } else {
                    native_probe::same_event(e, &delivery.event)
                }
            }));
    }
    anyhow::ensure!(scan.errors == 0, "native notification source pending");
    Ok(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn grokbot_rechecks_request_identity_and_stops_after_resolution_or_account_switch() {
        let event = agenthub_core::native_probe::NativeTurnEvent {
            position: 1000,
            turn_id: "request".into(),
            kind: "authorization".into(),
            body: "fixture".into(),
            timestamp_ms: 1000,
            prompt_id: Some("request".into()),
            background: false,
        };
        let mut stream = agenthub_core::native_probe::NativeStreamSnapshot {
            provider: NativeProvider::GrokBot,
            session_key: "account:thread".into(),
            id: "thread".into(),
            title: "Fixture".into(),
            identity: "account:thread".into(),
            record_count: 1000,
            settled_count: 0,
            events: vec![event.clone()].into(),
        };
        let delivery = agenthub_core::db::NativeDelivery {
            event_key: stream.event_key(&event),
            provider: NativeProvider::GrokBot,
            session_key: stream.session_key.clone(),
            thread_id: stream.id.clone(),
            title: stream.title.clone(),
            event,
        };
        std::sync::Arc::make_mut(&mut stream.events)[0].timestamp_ms = 2000;
        std::sync::Arc::make_mut(&mut stream.events)[0].body = "updated native prompt".into();
        let mut scan = NativeScan {
            streams: vec![stream],
            errors: 0,
            needs_followup: false,
        };
        assert!(native_event_current(&scan, &delivery).unwrap());
        let mut old_completion = delivery.clone();
        old_completion.event.kind = "completion".into();
        old_completion.event.turn_id = "old-message-id".into();
        old_completion.event_key = scan.streams[0].event_key(&old_completion.event);
        assert!(!native_event_current(&scan, &old_completion).unwrap());
        std::sync::Arc::make_mut(&mut scan.streams[0].events).clear();
        assert!(!native_event_current(&scan, &delivery).unwrap());
        std::sync::Arc::make_mut(&mut scan.streams[0].events).push(delivery.event.clone());
        scan.streams[0].session_key = "another:thread".into();
        assert!(!native_event_current(&scan, &delivery).unwrap());
    }

    use super::*;
    use crate::api::test_support::sandboxed_test_config;
    use native_probe::{NativeStreamSnapshot, NativeTurnEvent};
    use serde_json::json;

    #[tokio::test]
    async fn grok_read_failure_stays_queued_and_recovers_without_a_second_native_claim() {
        let server = crate::tests::TestHttpServer::start_n(1, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"code\":200}");
        let (mut config, root) = sandboxed_test_config();
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = server.url();
        let grok_root = root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let db = PanelDb::open_with_secret_box(
            root.join("pending.sqlite"),
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let scan = crate::api::test_support::write_grok_notification_fixture(
            &grok_root,
            "completion",
            "Recovered fixture",
            jiff::Timestamp::now().as_millisecond() + 1000,
        );
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &scan,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let path = grok_root
            .join("sessions/workspace")
            .join(&scan.streams[0].id)
            .join("events.jsonl");
        let saved = path.with_extension("saved");
        std::fs::rename(&path, &saved).unwrap();
        std::fs::create_dir(&path).unwrap();
        deliver_pending(&|| Ok(config.clone()), &db, None, None)
            .await
            .unwrap();
        let events = db.list_probe_events(10).unwrap();
        assert_eq!(events[0].payload["bark"]["reason"], "native_source_pending");
        assert_eq!(events[0].payload["bark_status"], "queued");
        assert!(db
            .pending_native_deliveries_with_retired(100, None)
            .unwrap()
            .0
            .is_empty());
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&saved, &path).unwrap();
        rusqlite::Connection::open(db.path())
            .unwrap()
            .execute("UPDATE probe_notification_deliveries SET next_ms=0", [])
            .unwrap();
        notification_delivery::retry_pending_with_config(&db, &|| Ok(config.clone()))
            .await
            .unwrap();
        assert!(server.request().contains("Recovered fixture"));
        assert_eq!(
            db.list_probe_events(10).unwrap()[0].payload["bark_status"],
            "sent"
        );
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap(),
            0
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    use serde_json::Value;

    /// A Claude session owned by a real process with a verified registration.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    struct LiveClaude {
        owner: std::process::Child,
        server: Option<crate::tests::TestHttpServer>,
        config: Config,
        root: PathBuf,
        cwd: PathBuf,
        db: PanelDb,
        transcript: PathBuf,
        registration: PathBuf,
        registered: Value,
        _env: crate::api::test_support::AsyncEnvGuard,
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    impl Drop for LiveClaude {
        fn drop(&mut self) {
            self.exit();
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    impl LiveClaude {
        async fn start() -> Self {
            use std::{fs, process::Command};
            let server = crate::tests::TestHttpServer::start_n(1, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"code\":200}");
            let (mut config, root) = sandboxed_test_config();
            config.probe.notifications.enabled = true;
            config.probe.notifications.server_url = server.url();
            let claude_root = root.join("claude");
            let env = crate::api::test_support::AsyncEnvGuard::set_many(&[(
                "CLAUDE_CONFIG_DIR",
                &claude_root,
            )])
            .await;
            let paths = agenthub_core::claude::ClaudePaths::default_for_user().unwrap();
            fs::create_dir_all(paths.projects.join("fixture")).unwrap();
            fs::create_dir_all(paths.config.join("sessions")).unwrap();
            let cwd = root.canonicalize().unwrap();
            let executable = cwd.join("claude-owner/claude");
            fs::create_dir_all(executable.parent().unwrap()).unwrap();
            fs::copy("/bin/sleep", &executable).unwrap();
            // macOS kills a relocated copy of a platform binary on launch; an ad-hoc
            // signature turns the copy into an ordinary executable.
            #[cfg(target_os = "macos")]
            assert!(Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(&executable)
                .output()
                .unwrap()
                .status
                .success());
            let owner = Command::new(&executable)
                .arg("60")
                .current_dir(&cwd)
                .spawn()
                .unwrap();
            let output = Command::new("/bin/ps")
                .args(["-p", &owner.id().to_string(), "-o", "lstart="])
                .env("LC_ALL", "C")
                .env("TZ", "UTC")
                .output()
                .unwrap();
            assert!(output.status.success());
            let proc_start = String::from_utf8(output.stdout).unwrap().trim().to_owned();
            let domain = if cfg!(target_os = "macos") {
                "darwin".to_owned()
            } else {
                format!(
                    "linux:{}:{}",
                    fs::read_to_string("/etc/machine-id").unwrap().trim(),
                    fs::read_link("/proc/self/ns/pid").unwrap().display()
                )
            };
            let registered = json!({"pid":owner.id(),"sessionId":"fixture","cwd":cwd,"procStart":proc_start,"startedAt":jiff::Timestamp::now().as_millisecond(),"pidDomain":domain});
            let db = PanelDb::open_with_secret_box(
                root.join("pending.sqlite"),
                agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
                .unwrap();
            db.stage_native_notifications_from_config(
                NativeProvider::Claude,
                &NativeScan::default(),
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            Self {
                owner,
                server: Some(server),
                config,
                cwd,
                db,
                transcript: paths.projects.join("fixture/fixture.jsonl"),
                registration: paths.config.join("sessions/fixture.json"),
                registered,
                root,
                _env: env,
            }
        }

        fn load(&self) -> impl Fn() -> Result<Config> + Send + Sync + use<> {
            let config = self.config.clone();
            move || Ok(config.clone())
        }

        fn exit(&mut self) {
            let _ = self.owner.kill();
            let _ = self.owner.wait();
            agenthub_core::evict_idle_detail_caches(Duration::ZERO);
        }

        /// Appends transcript records written at `at_ms`.
        fn record(&self, at_ms: i64, rows: impl IntoIterator<Item = Value>) {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.transcript)
                .unwrap();
            let timestamp = jiff::Timestamp::from_millisecond(at_ms)
                .unwrap()
                .to_string();
            for mut row in rows {
                row.as_object_mut().unwrap().extend(
                    json!({"sessionId":"fixture","cwd":self.cwd,"version":"2.1.322","timestamp":timestamp})
                        .as_object()
                        .unwrap()
                        .clone(),
                );
                writeln!(file, "{row}").unwrap();
            }
            drop(file);
            agenthub_core::evict_idle_detail_caches(Duration::ZERO);
        }

        /// A finished turn of `prompt`.
        fn finish_turn(&self, at_ms: i64, prompt: &str) {
            self.record(at_ms, [
                json!({"type":"user","uuid":"user","promptId":prompt,"message":{"role":"user","content":"Fixture request"}}),
                json!({"type":"assistant","uuid":"answer","parentUuid":"user","message":{"role":"assistant","content":"Fixture ready","stop_reason":"end_turn"}}),
            ]);
        }

        fn report(&mut self, status: &str, at_ms: Option<i64>) {
            self.registered["status"] = status.into();
            if let Some(at_ms) = at_ms {
                self.registered["statusUpdatedAt"] = at_ms.into();
            }
            std::fs::write(&self.registration, self.registered.to_string()).unwrap();
            agenthub_core::evict_idle_detail_caches(Duration::ZERO);
        }

        /// Scans and stages like the monitor; returns the newly queued events.
        fn poll(&self, hooks: bool) -> usize {
            let scan = native_probe::scan(NativeProvider::Claude).unwrap();
            self.db
                .stage_native_notifications_from_config(
                    NativeProvider::Claude,
                    &scan,
                    &self.load(),
                    hooks,
                    true,
                )
                .unwrap()
        }

        async fn deliver(&self) {
            deliver_pending(&self.load(), &self.db, None, None)
                .await
                .unwrap();
        }

        async fn tick(&self) {
            let load = self.load();
            notification_delivery::review_held(&self.db, &load)
                .await
                .unwrap();
            notification_delivery::retry_pending_with_config(&self.db, &load)
                .await
                .unwrap();
            self.deliver().await;
        }

        async fn hook(&self, prompt: &str, mut value: Value) {
            value.as_object_mut().unwrap().extend(
                json!({"session_id":"fixture","prompt_id":prompt,"transcript_path":self.transcript,"last_assistant_message":"Fixture ready"})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            let hook = crate::claude_hook::parse(&value).unwrap().unwrap();
            notification_delivery::claude_hook(
                &self.load(),
                &self.db,
                hook,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        }

        fn pending(&self) -> usize {
            self.db
                .pending_native_deliveries_with_retired(100, None)
                .unwrap()
                .0
                .len()
        }

        /// State and requests of every event claimed for delivery.
        fn claims(&self) -> Vec<(String, u64)> {
            rusqlite::Connection::open(self.db.path())
                .unwrap()
                .prepare("SELECT status,attempts FROM probe_notification_deliveries WHERE event_key LIKE 'native:%'")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn busy_claude_waits_without_claiming_bark_and_ready_poll_or_hook_sends_once() {
        for (hook_first, revoked) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut claude = LiveClaude::start().await;
            let ended = jiff::Timestamp::now().as_millisecond() + 1000;
            claude.report("busy", None);
            claude.finish_turn(ended, "prompt-fixture");
            assert_eq!(claude.poll(true), 1);
            for _ in 0..4 {
                claude.deliver().await;
                assert_eq!(claude.pending(), 1);
                assert!(claude.db.list_probe_events(10).unwrap().is_empty());
                assert!(claude.claims().is_empty());
            }
            let prompt = if revoked {
                claude.record(
                    ended,
                    [json!({"type":"system","subtype":"turn_duration","pendingBackgroundAgentCount":1})],
                );
                claude.deliver().await;
                assert_eq!(claude.pending(), 0);
                assert!(claude.db.list_probe_events(10).unwrap().is_empty());
                claude.record(ended, [
                    json!({"type":"user","uuid":"wake","parentUuid":"answer","promptId":"prompt-wake","origin":{"kind":"task-notification"},"message":{"role":"user","content":"Background finished"}}),
                    json!({"type":"assistant","uuid":"final","parentUuid":"wake","message":{"role":"assistant","content":"Fixture ready","stop_reason":"end_turn"}}),
                ]);
                assert_eq!(claude.poll(true), 1);
                "prompt-wake"
            } else {
                "prompt-fixture"
            };
            if hook_first {
                claude
                    .hook(
                        prompt,
                        json!({"hook_event_name":"Stop","background_tasks":[]}),
                    )
                    .await;
            }
            claude.report("idle", None);
            claude.deliver().await;
            claude.deliver().await;
            assert!(claude
                .server
                .take()
                .unwrap()
                .request()
                .contains("Fixture ready"));
            assert_eq!(claude.claims(), [("sent".into(), 1)]);
            assert_eq!(claude.db.list_probe_events(10).unwrap().len(), 1);
            assert_eq!(claude.pending(), 0);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn a_claude_completion_waits_for_its_shell_under_one_claim() {
        // Which side reports the turn first, whether the hook is installed for
        // the scans before and after, and what ends the wait.
        for (hook_first, hooked, hooked_later, end) in [
            (false, false, false, "idle"),
            (false, false, true, "idle"),
            (true, true, true, "idle"),
            (true, true, false, "exit"),
            (false, false, true, "wake"),
            (true, true, true, "wake"),
        ] {
            let case = format!("hook first: {hook_first}, {hooked} to {hooked_later}, {end}");
            let mut claude = LiveClaude::start().await;
            rusqlite::Connection::open(claude.db.path())
                .unwrap()
                .execute("UPDATE native_probe_providers SET activated_ms=0", [])
                .unwrap();
            let ended = jiff::Timestamp::now().as_millisecond() - 60_000;
            claude.report("shell", Some(ended - 60_000));
            claude.finish_turn(ended, "prompt-fixture");
            let stop = json!({"hook_event_name":"Stop","background_tasks":[{"id":"task","type":"shell","status":"running","description":"Fixture wait"}]});
            if hook_first {
                claude.hook("prompt-fixture", stop).await;
            }
            assert_eq!(claude.poll(hooked), 1, "{case}");
            claude.tick().await;
            // Claude's idle reminder and later scans meet the same claim.
            claude
                .hook(
                    "prompt-fixture",
                    json!({"hook_event_name":"Notification","notification_type":"idle_prompt"}),
                )
                .await;
            assert_eq!(claude.poll(hooked_later), 0, "{case}");
            claude.tick().await;
            assert_eq!(claude.claims(), [("held".into(), 0)], "{case}");

            let expected = match end {
                "idle" => {
                    claude.report("idle", Some(ended + 40_000));
                    ("sent", 1)
                }
                "exit" => {
                    claude.exit();
                    ("sent", 1)
                }
                _ => {
                    claude.record(ended + 40_000, [
                        json!({"type":"user","uuid":"wake","parentUuid":"answer","promptId":"prompt-wake","origin":{"kind":"task-notification"},"message":{"role":"user","content":"<task-notification><task-id>task</task-id><status>completed</status></task-notification>"}}),
                    ]);
                    ("skipped", 0)
                }
            };
            claude.tick().await;
            claude.poll(hooked_later);
            claude.tick().await;
            assert_eq!(claude.claims(), [(expected.0.into(), expected.1)], "{case}");
            assert_eq!(claude.pending(), 0, "{case}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn a_waiting_claude_completion_goes_out_once_its_session_reports_idle() {
        let mut claude = LiveClaude::start().await;
        claude.report("busy", None);
        claude.finish_turn(
            jiff::Timestamp::now().as_millisecond() + 1000,
            "prompt-fixture",
        );
        let load = claude.load();
        let mut sources = NativeSources::new(&claude.root.join("config.toml"));
        let mut now_ms = jiff::Timestamp::now().as_millisecond();
        for (status, read, sent) in [
            ("busy", true, false),
            ("busy", false, false),
            ("idle", true, true),
        ] {
            // The transcript stays as it is, and only the scan may drop the
            // cached registration.
            if claude.registered["status"] != status {
                claude.registered["status"] = status.into();
                std::fs::write(&claude.registration, claude.registered.to_string()).unwrap();
            }
            let scanned = sources
                .scan_provider(
                    NativeProvider::Claude,
                    &claude.config,
                    &load,
                    &claude.db,
                    now_ms,
                )
                .await
                .unwrap();
            assert_eq!(scanned, read, "{status}");
            claude.deliver().await;
            assert_eq!(claude.pending(), usize::from(!sent), "{status}");
            now_ms += 2_000;
        }
        assert_eq!(claude.claims(), [("sent".into(), 1)]);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn a_completion_polled_after_its_shell_woke_the_session_leaves_the_news_to_the_new_turn()
    {
        let mut claude = LiveClaude::start().await;
        let ended = jiff::Timestamp::now().as_millisecond() + 1000;
        claude.report("idle", None);
        claude.finish_turn(ended, "prompt-fixture");
        claude.record(ended, [
            json!({"type":"user","uuid":"wake","parentUuid":"answer","promptId":"prompt-wake","origin":{"kind":"task-notification"},"message":{"role":"user","content":"<task-notification><task-id>task</task-id><status>completed</status></task-notification>"}}),
            json!({"type":"assistant","uuid":"final","parentUuid":"wake","message":{"role":"assistant","content":"Build finished","stop_reason":"end_turn"}}),
        ]);
        assert_eq!(claude.poll(false), 2);
        claude.tick().await;
        assert!(claude
            .server
            .take()
            .unwrap()
            .request()
            .contains("Build finished"));
        assert_eq!(claude.claims(), [("sent".into(), 1)]);
        assert_eq!(claude.pending(), 0);
    }

    #[tokio::test]
    async fn provider_hook_leaves_other_pending_notifications_and_bodies_intact() {
        let (mut config, sandbox_root) = sandboxed_test_config();
        config.probe.notifications.enabled = true;
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let scan = NativeScan {
            errors: 0,
            streams: vec![NativeStreamSnapshot {
                provider: NativeProvider::Grok,
                session_key: "fixture-grok".into(),
                id: "fixture-grok".into(),
                title: "Fixture".into(),
                identity: "fixture-file".into(),
                record_count: 1,
                settled_count: 1,
                events: vec![NativeTurnEvent {
                    prompt_id: None,
                    position: 1,
                    turn_id: "fixture-turn".into(),
                    kind: "completion".into(),
                    body: "Unrelated completion stays pending".into(),
                    timestamp_ms: jiff::Timestamp::now().as_millisecond() + 1000,
                    background: false,
                }]
                .into(),
            }],
            needs_followup: false,
        };
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap(),
            1
        );
        let before = serde_json::to_value(
            db.pending_native_deliveries_with_retired(100, None)
                .unwrap()
                .0,
        )
        .unwrap();
        deliver_pending(
            &|| Ok(config.clone()),
            &db,
            Some(NativeProvider::Antigravity),
            None,
        )
        .await
        .unwrap();
        let after = serde_json::to_value(
            db.pending_native_deliveries_with_retired(100, None)
                .unwrap()
                .0,
        )
        .unwrap();
        assert_eq!(before, after);
        assert!(db.list_probe_events(10).unwrap().is_empty());
        std::fs::remove_dir_all(sandbox_root).unwrap();
    }

    #[tokio::test]
    async fn claude_candidate_without_a_readable_source_stays_in_the_bounded_queue() {
        let _env_guard = crate::api::test_support::AsyncEnvGuard::lock_read_only().await;
        let (mut config, sandbox_root) = sandboxed_test_config();
        config.probe.notifications.enabled = true;
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Claude,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let stream = NativeStreamSnapshot {
            provider: NativeProvider::Claude,
            session_key: "fixture-session".into(),
            id: "fixture-native".into(),
            title: "Fixture completion".into(),
            identity: "fixture-file".into(),
            record_count: 2,
            settled_count: 2,
            events: vec![NativeTurnEvent {
                prompt_id: None,
                position: 2,
                turn_id: "fixture-turn".into(),
                kind: "completion".into(),
                body: "Fixture completed".into(),
                timestamp_ms: jiff::Timestamp::now().as_millisecond() + 1000,
                background: false,
            }]
            .into(),
        };
        let scan = NativeScan {
            streams: vec![stream],
            errors: 0,
            needs_followup: false,
        };
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Claude,
                &scan,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Claude,
                &scan,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap(),
            0
        );
        deliver_pending(&|| Ok(config.clone()), &db, None, None)
            .await
            .unwrap();
        let events = db.list_probe_events(10).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["bark_status"], "queued");
        assert_eq!(
            events[0].payload["bark"]["reason"],
            "claude_terminal_pending"
        );
        db.stage_native_notifications_from_config(
            NativeProvider::Claude,
            &scan,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        assert!(db
            .pending_native_deliveries_with_retired(100, None)
            .unwrap()
            .0
            .is_empty());
        let _ = std::fs::remove_dir_all(sandbox_root);
    }

    #[tokio::test]
    async fn native_deliveries_use_provider_identity_and_do_not_replay_after_send() {
        for (provider, kind) in [
            (NativeProvider::Grok, "completion"),
            (NativeProvider::Grok, "failure"),
            (NativeProvider::Grok, "completion"),
        ] {
            let server = crate::tests::TestHttpServer::start_n(1, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"code\":200}");
            let (mut config, sandbox_root) = sandboxed_test_config();
            config.probe.notifications.enabled = true;
            config.probe.notifications.server_url = server.url();
            let grok_root = sandbox_root.join("grok");
            let _env =
                crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)])
                    .await;
            let db = PanelDb::open_with_secret_box(
                ":memory:",
                agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
                .unwrap();
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan::default(),
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            let stream = crate::api::test_support::write_grok_notification_fixture(
                &grok_root,
                kind,
                "Final fixture answer",
                jiff::Timestamp::now().as_millisecond() + 1000,
            )
            .streams
            .remove(0);
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan {
                    streams: vec![stream.clone()],
                    errors: 0,
                    needs_followup: false,
                },
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            deliver_pending(&|| Ok(config.clone()), &db, None, None)
                .await
                .unwrap();
            let request = server.request();
            let capture: Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert!(capture["body"]
                .as_str()
                .unwrap()
                .contains(&stream.events[0].body));
            assert!(capture["title"].as_str().unwrap().contains(
                if provider == NativeProvider::Claude {
                    "Claude Code"
                } else {
                    "Grok"
                }
            ));
            let events = db.list_probe_events(10).unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].payload["provider"], provider.as_str());
            assert_eq!(events[0].payload["session_key"], stream.session_key);
            assert_eq!(events[0].payload["bark_status"], "sent");
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan {
                    streams: vec![stream.clone()],
                    errors: 0,
                    needs_followup: false,
                },
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            deliver_pending(&|| Ok(config.clone()), &db, None, None)
                .await
                .unwrap();
            assert_eq!(db.list_probe_events(10).unwrap().len(), 1);
            let _ = std::fs::remove_dir_all(sandbox_root);
        }
    }

    #[tokio::test]
    async fn an_unreachable_server_leaves_later_events_unclaimed_for_the_next_round() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (mut config, sandbox_root) = sandboxed_test_config();
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url =
            format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let grok_root = sandbox_root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        let load = || Ok(config.clone());
        let stage = |scan: &NativeScan| {
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                scan,
                &load,
                false,
                true,
            )
            .unwrap()
        };
        stage(&NativeScan::default());
        let first = crate::api::test_support::write_grok_notification_fixture(
            &grok_root,
            "completion",
            "Fixture reply",
            jiff::Timestamp::now().as_millisecond() + 1000,
        );
        let id = &first.streams[0].id;
        let other = "00000000-0000-4000-8000-000000000004";
        let sessions = grok_root.join("sessions/workspace");
        std::fs::create_dir(sessions.join(other)).unwrap();
        for file in ["summary.json", "events.jsonl", "updates.jsonl"] {
            let text = std::fs::read_to_string(sessions.join(id).join(file)).unwrap();
            std::fs::write(sessions.join(other).join(file), text.replace(id, other)).unwrap();
        }
        let scan = native_probe::scan(NativeProvider::Grok).unwrap();
        assert_eq!(stage(&scan), 2);
        for left in [1, 0] {
            deliver_pending(&load, &db, None, None).await.unwrap();
            let (pending, _) = db
                .pending_native_deliveries_with_retired(100, None)
                .unwrap();
            assert_eq!(pending.len(), left);
            assert_eq!(db.list_probe_events(10).unwrap().len(), 2 - left);
        }
        let _ = std::fs::remove_dir_all(sandbox_root);
    }

    #[tokio::test]
    async fn failed_transport_is_visible_and_changed_branch_is_not_delivered() {
        let server = crate::tests::TestHttpServer::start_n(
            1,
            "HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
        let (mut config, sandbox_root) = sandboxed_test_config();
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = server.url();
        let grok_root = sandbox_root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let mut stream = crate::api::test_support::write_grok_notification_fixture(
            &grok_root,
            "completion",
            "Fixture reply",
            jiff::Timestamp::now().as_millisecond() + 1000,
        )
        .streams
        .remove(0);
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan {
                streams: vec![stream.clone()],
                errors: 0,
                needs_followup: false,
            },
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        deliver_pending(&|| Ok(config.clone()), &db, None, None)
            .await
            .unwrap();
        assert!(server.request().contains("POST"));
        assert_eq!(
            db.list_probe_events(10).unwrap()[0].payload["bark_status"],
            "queued"
        );
        std::fs::write(
            grok_root
                .join("sessions/workspace")
                .join(&stream.id)
                .join("updates.jsonl"),
            "",
        )
        .unwrap();
        stream.record_count = 3;
        stream.settled_count = 3;
        std::sync::Arc::make_mut(&mut stream.events)[0].position = 3;
        std::sync::Arc::make_mut(&mut stream.events)[0].turn_id = "u:b".into();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan {
                streams: vec![stream],
                errors: 0,
                needs_followup: false,
            },
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        deliver_pending(&|| Ok(config.clone()), &db, None, None)
            .await
            .unwrap();
        let events = db.list_probe_events(10).unwrap();
        assert!(events
            .iter()
            .any(|event| event.payload["bark"]["reason"] == "source_changed_or_disabled"));
        let _ = std::fs::remove_dir_all(sandbox_root);
    }

    #[tokio::test]
    async fn claude_wake_turns_and_question_prompts_keep_one_claim_across_hook_and_polling() {
        let server = crate::tests::TestHttpServer::start_n(
            2,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"code\":200}",
        );
        let (mut config, sandbox_root) = sandboxed_test_config();
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = server.url();
        let n = &mut config.probe.notifications;
        n.notify_claude = true;
        n.notify_claude_completion = true;
        n.notify_claude_reply_needed = true;
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        let claude_config_dir = sandbox_root.join("claude");
        let _env_guard = crate::api::test_support::AsyncEnvGuard::set_many(&[(
            "CLAUDE_CONFIG_DIR",
            &claude_config_dir,
        )])
        .await;
        db.sync_notification_channels_from_config(&|| Ok(config.clone()))
            .unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Claude,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();

        let projects = agenthub_core::claude::ClaudePaths::default_for_user()
            .unwrap()
            .projects;
        std::fs::create_dir_all(projects.join("fixture")).unwrap();
        let at = |offset: i64| {
            jiff::Timestamp::from_millisecond(
                jiff::Timestamp::now().as_millisecond() + 1_000 + offset,
            )
            .unwrap()
            .to_string()
        };
        let row = |session: &str,
                   id: &str,
                   parent: Option<&str>,
                   kind: &str,
                   content: Value,
                   stop: &str,
                   offset: i64| {
            serde_json::json!({"type":kind,"uuid":id,"parentUuid":parent,"sessionId":session,"version":"2.1.322","cwd":"/fixture/project","timestamp":at(offset),"message":{"role":kind,"content":content,"stop_reason":stop}})
        };

        // The main turn ends while a delegated agent runs; its wake-up later
        // finishes the thread under the wake-up's own prompt identity.
        let wake_session = "00000000-0000-4000-8000-000000000011";
        let wake_path = projects.join("fixture/wake.jsonl");
        let mut request = row(
            wake_session,
            "request",
            None,
            "user",
            "Delegate fixture".into(),
            "",
            0,
        );
        request["promptId"] = "prompt-human".into();
        request["origin"] = serde_json::json!({"kind":"human"});
        let mut wake = row(
            wake_session,
            "wake",
            Some("launched"),
            "user",
            "<task-notification><status>completed</status></task-notification>".into(),
            "",
            3,
        );
        wake["promptId"] = "prompt-wake".into();
        wake["origin"] = serde_json::json!({"kind":"task-notification"});
        let rows = [
            request,
            row(
                wake_session,
                "launched",
                Some("request"),
                "assistant",
                "Agents launched".into(),
                "end_turn",
                1,
            ),
            serde_json::json!({"type":"system","subtype":"turn_duration","sessionId":wake_session,"durationMs":1,"pendingBackgroundAgentCount":1,"timestamp":at(2)}),
            wake,
            row(
                wake_session,
                "report",
                Some("wake"),
                "assistant",
                "Final fixture report".into(),
                "end_turn",
                4,
            ),
            serde_json::json!({"type":"system","subtype":"turn_duration","sessionId":wake_session,"durationMs":1,"timestamp":at(5)}),
        ];
        std::fs::write(
            &wake_path,
            rows.iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let stop = |prompt: &str, tasks: Value| {
            crate::claude_hook::parse(&serde_json::json!({
                "session_id": wake_session, "prompt_id": prompt, "transcript_path": wake_path,
                "hook_event_name": "Stop", "last_assistant_message": "Final fixture report",
                "background_tasks": tasks
            }))
            .unwrap()
        };
        assert!(stop(
            "prompt-human",
            serde_json::json!([{"id":"a1","type":"subagent","status":"running","description":"Fixture agent"}])
        )
        .is_none());
        let load = || Ok(config.clone());
        for prompt in ["prompt-human", "prompt-wake"] {
            crate::notification_delivery::claude_hook(
                &load,
                &db,
                stop(prompt, serde_json::json!([])).unwrap(),
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        }
        let events = db.list_probe_events(20).unwrap();
        assert_eq!(events.len(), 1, "the paused main turn must not notify");
        assert_eq!(events[0].kind, "completion");
        assert!(events[0]
            .message
            .as_deref()
            .unwrap()
            .contains("Final fixture report"));

        // An interactive question arrives as a permission prompt and is
        // claimed once, as the question itself.
        let ask_session = "00000000-0000-4000-8000-000000000012";
        let ask_path = projects.join("fixture/ask.jsonl");
        let mut prompt = row(
            ask_session,
            "request",
            None,
            "user",
            "Ask fixture".into(),
            "",
            0,
        );
        prompt["promptId"] = "prompt-ask".into();
        let ask = row(
            ask_session,
            "ask",
            Some("request"),
            "assistant",
            serde_json::json!([{"type":"tool_use","id":"ask-call","name":"AskUserQuestion","input":{"questions":[{"question":"Which fixture option?","options":[{"label":"One"},{"label":"Two"}]}]}}]),
            "tool_use",
            1,
        );
        std::fs::write(&ask_path, format!("{prompt}\n{ask}\n")).unwrap();
        let hook = crate::claude_hook::parse(&serde_json::json!({
            "session_id": ask_session, "prompt_id": "prompt-ask", "transcript_path": ask_path,
            "hook_event_name": "Notification", "notification_type": "permission_prompt",
            "message": "Permission fixture notice"
        }))
        .unwrap()
        .unwrap();
        assert_eq!(hook.kind, "authorization");
        crate::notification_delivery::claude_hook(&load, &db, hook, Duration::from_secs(3))
            .await
            .unwrap();
        let events = db.list_probe_events(20).unwrap();
        assert_eq!(events.len(), 2);
        let question = events.iter().find(|e| e.kind == "reply_needed").unwrap();
        assert!(question
            .message
            .as_deref()
            .unwrap()
            .contains("Which fixture option?"));
        assert!(events.iter().all(|e| e.kind != "authorization"));

        // Polling finds the same turn and question; both claims already exist,
        // so nothing is sent again (the Bark fixture accepts two requests only).
        let scan = scan(NativeProvider::Claude).await.unwrap();
        assert_eq!(scan.errors, 0);
        db.stage_native_notifications_from_config(NativeProvider::Claude, &scan, &load, true, true)
            .unwrap();
        deliver_pending(&load, &db, None, None).await.unwrap();
        let events = db.list_probe_events(20).unwrap();
        assert!(events.iter().all(|e| e.kind != "authorization"));
        assert!(
            events.iter().all(|e| e.payload["bark_status"] == "sent"),
            "a second claim would reach the closed Bark fixture and fail"
        );
        let _ = std::fs::remove_dir_all(sandbox_root);
    }

    #[tokio::test]
    async fn all_six_platforms_produce_probe_events_through_hook_or_poll_pipeline() {
        let server = crate::tests::TestHttpServer::start_n(
            5,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"code\":200}",
        );
        let (mut config, sandbox_root) = sandboxed_test_config();
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = server.url();
        let n = &mut config.probe.notifications;
        n.notify_completion = true;
        n.notify_claude = true;
        n.notify_claude_completion = true;
        n.notify_grok = true;
        n.notify_grok_completion = true;
        n.notify_antigravity = true;
        n.notify_antigravity_completion = true;
        n.notify_dsh = true;
        n.notify_dsh_completion = true;
        n.notify_pi = true;
        n.notify_pi_completion = true;

        let db = PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();

        // Saving activation precedes every first hook/poll; no baseline scan has run.
        let config_path = sandbox_root.join("config.toml");
        let mut before = config.clone();
        before.probe.notifications.enabled = false;
        before.security.secret_key = "11".repeat(32);
        std::fs::write(&config_path, toml::to_string(&before).unwrap()).unwrap();
        config = agenthub_core::services::settings::apply_probe_settings_save_plan(
            &config_path,
            &db,
            agenthub_core::services::settings::ProbeSettingsSavePlan {
                config_patch: serde_json::from_value(
                    serde_json::json!({"probe":{"notifications":{"enabled":true}}}),
                )
                .unwrap(),
                secret_write: None,
            },
        )
        .unwrap();

        // 1. Codex via hook_stop_event_input + record_probe_event_with_bark
        let (codex_config, _codex_identity) =
            crate::notification_accuracy_tests::test_notification_config(&[
                "codex-self-test-thread",
            ]);
        let mut codex_config = codex_config;
        codex_config.probe = config.probe.clone();
        let codex_transcript = sandbox_root.join("codex-rollout.jsonl");
        std::fs::write(
            &codex_transcript,
            serde_json::json!({
                "type": "event_msg",
                "payload": {
                    "type": "task_complete",
                    "turn_id": "codex-self-test-turn",
                    "last_agent_message": "Codex self-test completion."
                }
            })
            .to_string(),
        )
        .unwrap();
        let codex_input = crate::hook_stop_event_input(
            &codex_config,
            Some(&serde_json::json!({
                "thread_id": "codex-self-test-thread",
                "turn_id": "codex-self-test-turn",
                "transcript_path": codex_transcript,
            })),
            None,
            None,
            "hook-stop",
        )
        .unwrap();
        let codex_event = crate::build_probe_event(&codex_config, codex_input);
        let (codex_outcome, _) =
            crate::record_probe_event_with_bark(&|| Ok(codex_config.clone()), &db, codex_event)
                .await
                .unwrap();
        assert!(codex_outcome.recorded);

        // 2-6. Claude Code, Grok, Antigravity, DSH, and Pi via their real parsers and hook inputs
        let claude_config_dir = sandbox_root.join("claude");
        let grok_home_dir = sandbox_root.join("grok");
        let dsh_home_dir = sandbox_root.join("dsh");
        let pi_agent_dir = sandbox_root.join("pi-agent");
        let pi_sessions_dir = pi_agent_dir.join("sessions");
        let _env_guard = crate::api::test_support::AsyncEnvGuard::set_many(&[
            ("CLAUDE_CONFIG_DIR", &claude_config_dir),
            ("GROK_HOME", &grok_home_dir),
            ("DSH_HOME", &dsh_home_dir),
            ("PI_CODING_AGENT_DIR", &pi_agent_dir),
            ("PI_CODING_AGENT_SESSION_DIR", &pi_sessions_dir),
        ])
        .await;

        let start_ms = jiff::Timestamp::now().as_millisecond() + 1_000;
        let now_ms = start_ms + 1_000;
        let start_rfc3339 = jiff::Timestamp::from_millisecond(start_ms)
            .unwrap()
            .to_string();
        let now_rfc3339 = jiff::Timestamp::from_millisecond(now_ms)
            .unwrap()
            .to_string();

        // 2. Claude Code: real JSONL transcript + claude_hook::parse + notification_delivery::claude_hook
        let claude_paths = agenthub_core::claude::ClaudePaths::default_for_user().unwrap();
        let claude_transcript = claude_paths.projects.join("fixture/session.jsonl");
        std::fs::create_dir_all(claude_transcript.parent().unwrap()).unwrap();
        let claude_user = serde_json::json!({
            "type": "user",
            "uuid": "msg-user-1",
            "parentUuid": null,
            "promptId": "prompt-self-test-1",
            "sessionId": "00000000-0000-4000-8000-000000000002",
            "version": "2.1.284",
            "cwd": "/fixture/project",
            "timestamp": start_rfc3339,
            "message": { "role": "user", "content": "Claude self-test prompt" }
        });
        let claude_assistant = serde_json::json!({
            "type": "assistant",
            "uuid": "msg-assistant-1",
            "parentUuid": "msg-user-1",
            "sessionId": "00000000-0000-4000-8000-000000000002",
            "timestamp": now_rfc3339,
            "message": {
                "role": "assistant",
                "content": "Claude self-test completed.",
                "stop_reason": "end_turn"
            }
        });
        std::fs::write(
            &claude_transcript,
            format!("{claude_user}\n{claude_assistant}\n"),
        )
        .unwrap();
        let claude_hook_event = crate::claude_hook::parse(&serde_json::json!({
            "session_id": "00000000-0000-4000-8000-000000000002",
            "prompt_id": "prompt-self-test-1",
            "transcript_path": claude_transcript,
            "hook_event_name": "Notification",
            "notification_type": "idle_prompt",
            "message": "Claude is waiting"
        }))
        .unwrap()
        .expect("real claude hook parser must accept idle_prompt payload");
        assert_eq!(claude_hook_event.kind, "completion");
        crate::notification_delivery::claude_hook(
            &|| Ok(config.clone()),
            &db,
            claude_hook_event,
            Duration::from_secs(3),
        )
        .await
        .unwrap();

        // 3. Grok: real summary.json + events.jsonl + updates.jsonl + native_probe::scan(Grok)
        let grok_paths = agenthub_core::grok::GrokPaths::default_for_user().unwrap();
        let grok_id = "00000000-0000-4000-8000-000000000003";
        let grok_session_dir = grok_paths.home.join("sessions/%2Ffixture").join(grok_id);
        std::fs::create_dir_all(&grok_session_dir).unwrap();
        std::fs::write(
            grok_session_dir.join("summary.json"),
            serde_json::to_vec(&serde_json::json!({
                "info": { "id": grok_id, "cwd": "/fixture" },
                "generated_title": "Grok self-test",
                "num_messages": 2
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            grok_session_dir.join("events.jsonl"),
            format!(
                "{{\"type\":\"turn_started\",\"session_id\":\"{grok_id}\",\"session_relationship\":\"primary\",\"ts\":\"{start_rfc3339}\"}}\n{{\"type\":\"turn_ended\",\"outcome\":\"completed\",\"ts\":\"{now_rfc3339}\"}}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            grok_session_dir.join("updates.jsonl"),
            format!(
                "{{\"timestamp\":\"{start_rfc3339}\",\"params\":{{\"sessionId\":\"{grok_id}\",\"_meta\":{{\"promptId\":\"p-grok-1\"}},\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"Grok self-test completed.\"}}}}}}}}\n{{\"timestamp\":\"{now_rfc3339}\",\"params\":{{\"sessionId\":\"{grok_id}\",\"update\":{{\"sessionUpdate\":\"turn_completed\",\"prompt_id\":\"p-grok-1\",\"stop_reason\":\"end_turn\"}}}}}}\n"
            ),
        )
        .unwrap();
        let grok_scan = agenthub_core::native_probe::scan(NativeProvider::Grok).unwrap();
        assert_eq!(grok_scan.errors, 0);
        assert_eq!(grok_scan.streams.len(), 1);
        assert_eq!(grok_scan.streams[0].events.len(), 1);

        // 4. Antigravity: real trajectory parser antigravity::snapshot
        let ag_id = "00000000-0000-4000-8000-000000000005";
        let ag_summary = serde_json::json!({
            "trajectoryId": "traj-self-test",
            "createdTime": start_rfc3339,
            "lastModifiedTime": now_rfc3339,
            "summary": "Antigravity self-test",
            "status": "CASCADE_RUN_STATUS_IDLE",
            "trajectoryMetadata": { "rootConversationId": ag_id }
        });
        let ag_response = serde_json::json!({
            "status": "CASCADE_RUN_STATUS_IDLE",
            "numTotalSteps": 2,
            "trajectory": {
                "cascadeId": ag_id,
                "trajectoryId": "traj-self-test",
                "steps": [
                    {
                        "type": "CORTEX_STEP_TYPE_USER_INPUT",
                        "status": "CORTEX_STEP_STATUS_DONE",
                        "metadata": { "executionId": "exec-ag-1", "createdAt": start_rfc3339 }
                    },
                    {
                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                        "status": "CORTEX_STEP_STATUS_DONE",
                        "metadata": {
                            "executionId": "exec-ag-1",
                            "createdAt": start_rfc3339,
                            "completedAt": now_rfc3339
                        },
                        "plannerResponse": { "response": "Antigravity self-test completed." }
                    }
                ],
                "executorMetadatas": [
                    {
                        "executionId": "exec-ag-1",
                        "lastStepIdx": 1,
                        "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"
                    }
                ]
            }
        });
        let ag_stream =
            agenthub_core::antigravity::snapshot(ag_id, &ag_summary, &ag_response).unwrap();
        assert_eq!(ag_stream.events.len(), 1);
        let ag_scan = NativeScan {
            streams: vec![ag_stream],
            errors: 0,
            needs_followup: false,
        };

        // 5. DSH: real v4 session.v4.jsonl + native_probe::scan(Dsh)
        let dsh_paths = agenthub_core::dsh::DshPaths::default_for_user().unwrap();
        let dsh_id = "00000000-0000-4000-8000-000000000004";
        let dsh_dir = dsh_paths.home.join("sessions/fixture").join(dsh_id);
        std::fs::create_dir_all(&dsh_dir).unwrap();
        let dsh_lines = [
            serde_json::json!({"type":"session","version":4,"id":dsh_id,"isSeeded":false}),
            serde_json::json!({"type":"turn/start","seq":0,"time":start_ms,"data":{"turn":1}}),
            serde_json::json!({"type":"assistant/message","seq":1,"time":start_ms,"data":{"turn":1,"message":{"content":[{"type":"text","text":"DSH self-test completed."}]}}}),
            serde_json::json!({"type":"turn/end","seq":2,"time":now_ms,"data":{"turn":1,"reason":{"kind":"completed"}}}),
        ];
        std::fs::write(
            dsh_dir.join("session.v4.jsonl"),
            dsh_lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let dsh_scan = agenthub_core::native_probe::scan(NativeProvider::Dsh).unwrap();
        assert_eq!(dsh_scan.errors, 0);
        assert_eq!(dsh_scan.streams.len(), 1);
        assert_eq!(dsh_scan.streams[0].events.len(), 1);

        // 6. Pi: real session JSONL + native_probe::scan(Pi). Without a status
        // registration the reply is final once the file has been quiet.
        let pi_id = "00000000-0000-4000-8000-000000000006";
        let pi_session = pi_sessions_dir
            .join("--Users-example-project--")
            .join(format!("2026-01-01T00-00-00-000Z_{pi_id}.jsonl"));
        std::fs::create_dir_all(pi_session.parent().unwrap()).unwrap();
        let pi_lines = [
            serde_json::json!({"type":"session","version":3,"id":pi_id,"timestamp":start_rfc3339,"cwd":"/Users/example/project"}),
            serde_json::json!({"type":"message","id":"pi-user-1","parentId":null,"timestamp":start_rfc3339,
                "message":{"role":"user","content":[{"type":"text","text":"Pi self-test prompt"}],"timestamp":start_ms}}),
            serde_json::json!({"type":"message","id":"pi-assistant-1","parentId":"pi-user-1","timestamp":now_rfc3339,
                "message":{"role":"assistant","content":[{"type":"text","text":"Pi self-test completed."}],"stopReason":"stop","timestamp":now_ms}}),
        ];
        std::fs::write(
            &pi_session,
            pi_lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&pi_session)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let pi_scan = agenthub_core::native_probe::scan(NativeProvider::Pi).unwrap();
        assert_eq!(pi_scan.errors, 0);
        assert_eq!(pi_scan.streams.len(), 1);
        assert_eq!(pi_scan.streams[0].events.len(), 1);

        let native_scans = vec![
            (NativeProvider::Grok, grok_scan),
            (NativeProvider::Antigravity, ag_scan),
            (NativeProvider::Dsh, dsh_scan),
            (NativeProvider::Pi, pi_scan),
        ];

        for (provider, scan) in native_scans {
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &scan,
                    &|| Ok(config.clone()),
                    false,
                    provider != NativeProvider::Antigravity
                )
                .unwrap(),
                1,
                "provider {} must stage 1 completion notification",
                provider.as_str()
            );
            deliver_pending(&|| Ok(config.clone()), &db, None, None)
                .await
                .unwrap();
        }

        let events = db.list_probe_events(20).unwrap();
        assert_eq!(events.len(), 6, "all 6 platforms must record a probe_event");
        assert!(
            events
                .iter()
                .any(|e| e.thread_id.as_deref() == Some("codex-self-test-thread")),
            "missing probe_event for provider codex"
        );
        assert!(
            events.iter().any(|e| {
                e.source == "claude_hook"
                    && e.payload["provider"] == "claude_code"
                    && e.payload["bark_status"] == "sent"
            }),
            "Claude hook must enqueue, deliver, and record a sent claude_hook probe_event"
        );
        for expected_provider in ["claude_code", "grok", "antigravity", "dsh", "pi"] {
            assert!(
                events
                    .iter()
                    .any(|e| e.payload["provider"] == expected_provider),
                "missing probe_event for provider {expected_provider}"
            );
        }
        let _ = std::fs::remove_dir_all(sandbox_root);
    }

    use crate::api::test_support::{grok_id, grok_turn};

    fn only_grok(config: &mut Config, root: &Path) {
        config.probe.enabled = true;
        let n = &mut config.probe.notifications;
        n.enabled = true;
        n.notify_grok = true;
        n.notify_grok_completion = true;
        n.notify_grokbot = false;
        n.notify_claude = false;
        n.notify_antigravity = false;
        n.notify_dsh = false;
        n.notify_pi = false;
        config.security.secret_key = "11".repeat(32);
        std::fs::create_dir_all(root.join("grok/sessions")).unwrap();
        std::fs::create_dir_all(config.paths.db_path.parent().unwrap()).unwrap();
    }

    /// The thread and status of every Grok event a hook or scan queued.
    fn grok_rows(db: &PanelDb) -> Vec<(String, String)> {
        rusqlite::Connection::open(db.path())
            .unwrap()
            .prepare("SELECT json_extract(event_json,'$.thread_id'),status FROM native_probe_deliveries WHERE provider='grok' AND event_key NOT LIKE 'backlog-%' ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn grok_stream_count(db: &PanelDb) -> i64 {
        rusqlite::Connection::open(db.path())
            .unwrap()
            .query_row(
                "SELECT stream_count FROM native_probe_providers WHERE provider='grok'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn named_grok_hook_reads_and_delivers_only_its_session_ahead_of_the_backlog() {
        let (mut config, root) = sandboxed_test_config();
        only_grok(&mut config, &root);
        let grok_root = root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
        let db = crate::open_panel_db(&config).unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        let (target, other) = (grok_id(10), grok_id(11));
        grok_turn(&grok_root, &target, now, true);
        grok_turn(&grok_root, &other, now, true);
        {
            let conn = rusqlite::Connection::open(db.path()).unwrap();
            for i in 0..101 {
                // Older queued events of other sessions: read, decrypted, or
                // retired by a delivery that took the oldest rows first.
                conn.execute("INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,created_at,updated_at) VALUES(?1,'grok','{\"thread_id\":\"backlog\"}','pending',0,0)", [format!("backlog-{i}")]).unwrap();
            }
        }
        run_provider_hook(&config_path, NativeProvider::Grok, Some(&target))
            .await
            .unwrap();
        let rows = grok_rows(&db);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, target);
        assert_ne!(rows[0].1, "pending");
        let backlog: i64 = rusqlite::Connection::open(db.path()).unwrap().query_row("SELECT count(*) FROM native_probe_deliveries WHERE event_key LIKE 'backlog-%' AND status='pending'", [], |r| r.get(0)).unwrap();
        assert_eq!(backlog, 101);
        // A named session leaves the provider's scan statistics alone.
        assert_eq!(grok_stream_count(&db), 0);

        // Without a session the hook scans the whole provider.
        run_provider_hook(&config_path, NativeProvider::Grok, Some(" "))
            .await
            .unwrap();
        let rows = grok_rows(&db);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1].0, other);
        assert_eq!(grok_stream_count(&db), 2);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn named_grok_hook_reads_again_until_the_turn_is_written() {
        let (mut config, root) = sandboxed_test_config();
        only_grok(&mut config, &root);
        let grok_root = root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
        let db = crate::open_panel_db(&config).unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        let id = grok_id(12);
        // The Stop hook runs before Grok writes the update that ends the turn.
        grok_turn(&grok_root, &id, now, false);
        let ((), hook) = tokio::join!(
            async {
                tokio::time::sleep(HOOK_REREAD_DELAY + HOOK_REREAD_DELAY / 2).await;
                grok_turn(&grok_root, &id, now, true);
            },
            run_provider_hook(&config_path, NativeProvider::Grok, Some(&id))
        );
        hook.unwrap();
        let rows = grok_rows(&db);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, id);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn named_grok_hook_queues_the_turn_ended_after_its_first_read() {
        use std::io::Write;
        let (mut config, root) = sandboxed_test_config();
        only_grok(&mut config, &root);
        let grok_root = root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
        let db = crate::open_panel_db(&config).unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        let id = grok_id(13);
        grok_turn(&grok_root, &id, now, true);
        let dir = grok_root.join("sessions/workspace").join(&id);
        let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        let updates = std::fs::read_to_string(dir.join("updates.jsonl")).unwrap();
        let (started, ending) = events.split_at(events.find('\n').unwrap() + 1);
        // The hook's first read finds only the started turn; its ending and
        // updates are appended afterwards.
        std::fs::write(dir.join("events.jsonl"), started).unwrap();
        std::fs::write(dir.join("updates.jsonl"), "").unwrap();
        let append = |name: &str, text: &str| {
            std::fs::OpenOptions::new()
                .append(true)
                .open(dir.join(name))
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        };
        let ((), hook) = tokio::join!(
            async {
                tokio::time::sleep(HOOK_REREAD_DELAY + HOOK_REREAD_DELAY / 2).await;
                append("events.jsonl", ending);
                append("updates.jsonl", &updates);
            },
            run_provider_hook(&config_path, NativeProvider::Grok, Some(&id))
        );
        hook.unwrap();
        let rows: Vec<(String, String, i64, String)> = rusqlite::Connection::open(db.path())
            .unwrap()
            .prepare("SELECT json_extract(event_json,'$.thread_id'),json_extract(event_json,'$.event.kind'),json_extract(event_json,'$.event.position'),status FROM native_probe_deliveries WHERE provider='grok' ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            (rows[0].0.as_str(), rows[0].1.as_str(), rows[0].2),
            (id.as_str(), "completion", 2)
        );
        assert_ne!(rows[0].3, "pending");
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn named_grok_hook_leaves_other_sessions_interrupted_deliveries_alone() {
        let (mut config, root) = sandboxed_test_config();
        only_grok(&mut config, &root);
        let grok_root = root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
        let db = crate::open_panel_db(&config).unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        let id = grok_id(14);
        grok_turn(&grok_root, &id, now, true);
        // Another session's send was interrupted long ago and its payload no
        // longer decrypts: on its own it fails provider-wide recovery.
        rusqlite::Connection::open(db.path())
            .unwrap()
            .execute(
                "INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,ciphertext,nonce,created_at,updated_at) VALUES('other-interrupted','grok','{\"thread_id\":\"other\"}','delivering',X'00112233',zeroblob(12),0,?1)",
                [PanelDb::now() - 300],
            )
            .unwrap();
        assert!(db
            .recover_interrupted_native_deliveries(Some(NativeProvider::Grok))
            .is_err());

        run_provider_hook(&config_path, NativeProvider::Grok, Some(&id))
            .await
            .unwrap();
        let rows = grok_rows(&db);
        let target: Vec<_> = rows.iter().filter(|(thread, _)| *thread == id).collect();
        assert_eq!(target.len(), 1, "{rows:?}");
        assert_ne!(target[0].1, "pending");
        let other: (String, bool) = rusqlite::Connection::open(db.path())
            .unwrap()
            .query_row(
                "SELECT status,ciphertext IS NOT NULL FROM native_probe_deliveries WHERE event_key='other-interrupted'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(other, ("delivering".into(), true));
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The scan loop's view of a sandbox where only `config`'s providers are
    /// on, with a clock of its own.
    struct Watched {
        config: Config,
        root: PathBuf,
        grok: PathBuf,
        db: PanelDb,
        sources: NativeSources,
        now_ms: i64,
        /// Later than every baseline of the test.
        ended_ms: i64,
        _env: crate::api::test_support::AsyncEnvGuard,
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Watched {
        async fn grok() -> Self {
            let (mut config, root) = sandboxed_test_config();
            only_grok(&mut config, &root);
            config.probe.poll_seconds = 15;
            // macOS hands out its temporary directory through a link.
            let root = root.canonicalize().unwrap();
            let (grok, claude) = (root.join("grok"), root.join("claude"));
            std::fs::create_dir_all(claude.join("projects/fixture")).unwrap();
            let env = crate::api::test_support::AsyncEnvGuard::set_many(&[
                ("GROK_HOME", &grok),
                ("CLAUDE_CONFIG_DIR", &claude),
                ("ANTIGRAVITY_HOME", &root.join("agy")),
                ("ANTIGRAVITY_CLI_HOME", &root.join("agycli")),
            ])
            .await;
            let now_ms = jiff::Timestamp::now().as_millisecond();
            Self {
                db: crate::open_panel_db(&config).unwrap(),
                sources: NativeSources::new(&root.join("config.toml")),
                config,
                root,
                grok,
                now_ms,
                ended_ms: now_ms + 60_000,
                _env: env,
            }
        }

        /// What saving the configuration does: every source starts over.
        fn reconfigure(&mut self, change: impl FnOnce(&mut Config)) {
            change(&mut self.config);
            self.sources = NativeSources::new(&self.root.join("config.toml"));
        }

        fn turn(&self, n: u64, completed: bool) {
            grok_turn(&self.grok, &grok_id(n), self.ended_ms, completed);
        }

        /// Whether `provider` was read by a wake-up `later_ms` after the last.
        async fn wake(&mut self, provider: NativeProvider, later_ms: i64) -> bool {
            let config = self.config.clone();
            self.wake_with(provider, later_ms, &|| Ok(config.clone()))
                .await
                .unwrap()
        }

        /// `fresh_config` is what the store asks for once the files are read.
        async fn wake_with(
            &mut self,
            provider: NativeProvider,
            later_ms: i64,
            fresh_config: &ConfigLoader<'_>,
        ) -> Result<bool> {
            self.now_ms += later_ms;
            self.sources
                .scan_provider(provider, &self.config, fresh_config, &self.db, self.now_ms)
                .await
        }

        fn pending(&self) -> Vec<String> {
            grok_rows(&self.db)
                .into_iter()
                .filter_map(|(thread, status)| (status == "pending").then_some(thread))
                .collect()
        }
    }

    const GROK: NativeProvider = NativeProvider::Grok;

    #[tokio::test]
    async fn a_provider_is_read_when_its_files_change_and_completely_every_five_minutes() {
        let mut watched = Watched::grok().await;
        // The first wake-up reads everything.
        watched.turn(1, true);
        assert!(watched.wake(GROK, 0).await);
        assert_eq!(grok_stream_count(&watched.db), 1);
        watched.turn(2, true);
        assert!(watched.wake(GROK, 2_000).await);
        // The statistics keep describing the last complete read.
        assert_eq!(watched.pending(), [grok_id(2)]);
        assert_eq!(grok_stream_count(&watched.db), 1);
        assert!(!watched.wake(GROK, 2_000).await);

        // Nothing else changes for the rest of the five minutes.
        assert!(!watched.wake(GROK, 295_999).await);
        assert!(watched.wake(GROK, 1).await);
        assert_eq!(grok_stream_count(&watched.db), 2);

        // The machine slept, then its clock was set back.
        assert!(watched.wake(GROK, 8 * 3_600_000).await);
        assert!(!watched.wake(GROK, 2_000).await);
        assert!(watched.wake(GROK, -3_600_000).await);
        assert!(!watched.wake(GROK, 2_000).await);

        // Another database or data root starts over as well.
        watched.reconfigure(|config| config.probe.poll_seconds += 1);
        assert!(watched.wake(GROK, 2_000).await);
        let moved = watched.root.join("moved");
        std::fs::rename(&watched.grok, &moved).unwrap();
        std::env::set_var("GROK_HOME", &moved);
        assert!(watched.wake(GROK, 2_000).await);
        assert!(!watched.wake(GROK, 2_000).await);
    }

    #[tokio::test]
    async fn only_the_provider_whose_files_changed_is_read() {
        let mut watched = Watched::grok().await;
        watched.reconfigure(|config| {
            config.probe.notifications.notify_claude = true;
            config.probe.notifications.notify_claude_completion = true;
        });
        for provider in [GROK, NativeProvider::Claude] {
            assert!(watched.wake(provider, 0).await);
        }
        watched.turn(1, true);
        assert!(!watched.wake(NativeProvider::Claude, 2_000).await);
        assert!(watched.wake(GROK, 0).await);
        assert_eq!(watched.pending(), [grok_id(1)]);

        let transcript = watched.root.join("claude/projects/fixture/fixture.jsonl");
        std::fs::write(&transcript, "").unwrap();
        assert!(!watched.wake(GROK, 2_000).await);
        assert!(watched.wake(NativeProvider::Claude, 0).await);
        // So does the registration of a process, down to its removal.
        let registration = watched.root.join("claude/sessions/1.json");
        std::fs::create_dir_all(registration.parent().unwrap()).unwrap();
        for text in ["{\"status\":\"busy\"}", "{\"status\":\"idle\"}"] {
            std::fs::write(&registration, text).unwrap();
            assert!(watched.wake(NativeProvider::Claude, 2_000).await);
        }
        std::fs::remove_file(&registration).unwrap();
        assert!(watched.wake(NativeProvider::Claude, 2_000).await);
        assert!(!watched.wake(NativeProvider::Claude, 2_000).await);
    }

    #[tokio::test]
    async fn what_is_written_during_a_read_is_read_next_time() {
        let mut watched = Watched::grok().await;
        assert!(watched.wake(GROK, 0).await);
        watched.turn(1, false);
        let (config, grok, ended_ms) = (
            watched.config.clone(),
            watched.grok.clone(),
            watched.ended_ms,
        );
        // The configuration is read again after the files were.
        let write_then_load = || {
            grok_turn(&grok, &grok_id(1), ended_ms, true);
            grok_turn(&grok, &grok_id(2), ended_ms, true);
            Ok(config.clone())
        };
        assert!(watched
            .wake_with(GROK, 2_000, &write_then_load)
            .await
            .unwrap());
        assert!(watched.pending().is_empty());
        assert!(watched.wake(GROK, 2_000).await);
        assert_eq!(watched.pending(), [grok_id(1), grok_id(2)]);
    }

    #[tokio::test]
    async fn a_failed_store_is_repeated_after_the_poll_interval_or_with_the_next_change() {
        for changed in [false, true] {
            let mut watched = Watched::grok().await;
            assert!(watched.wake(GROK, 0).await);
            watched.turn(1, true);
            let failing = || Err(anyhow::anyhow!("fixture"));
            assert!(watched.wake_with(GROK, 2_000, &failing).await.is_err());
            assert!(watched.pending().is_empty());
            // Not on every wake-up.
            assert!(!watched.wake(GROK, 2_000).await);
            if changed {
                watched.turn(1, true);
                assert!(watched.wake(GROK, 2_000).await);
            } else {
                assert!(!watched.wake(GROK, 12_999).await);
                assert!(watched.wake(GROK, 1).await);
            }
            assert_eq!(watched.pending(), [grok_id(1)]);
        }
    }

    #[tokio::test]
    async fn an_unfinished_ending_is_read_again_although_no_file_changes() {
        let mut watched = Watched::grok().await;
        assert!(watched.wake(GROK, 0).await);
        watched.turn(1, false);
        assert!(watched.wake(GROK, 2_000).await);
        for _ in 0..2 {
            assert!(!watched.wake(GROK, 14_999).await);
            assert!(watched.wake(GROK, 1).await);
            assert!(watched.pending().is_empty());
        }
        watched.turn(1, true);
        assert!(watched.wake(GROK, 2_000).await);
        assert_eq!(watched.pending(), [grok_id(1)]);
    }

    /// The desktop app announces nothing through files.
    #[tokio::test]
    async fn antigravity_is_asked_on_every_poll_interval() {
        const ANTIGRAVITY: NativeProvider = NativeProvider::Antigravity;
        let mut watched = Watched::grok().await;
        watched.reconfigure(|config| {
            config.probe.notifications.notify_grok = false;
            config.probe.notifications.notify_antigravity = true;
        });
        for later_ms in [0, 1, 1] {
            // Keeps the test away from an app that runs on this machine.
            agenthub_core::antigravity::sessions::record_endpoint_failure(false);
            assert!(watched.wake(ANTIGRAVITY, later_ms).await);
            assert!(!watched.wake(ANTIGRAVITY, 2_000).await);
            assert!(!watched.wake(ANTIGRAVITY, 12_999).await);
        }
    }

    #[tokio::test]
    async fn a_provider_turned_on_again_does_not_replay_what_it_missed() {
        let mut watched = Watched::grok().await;
        watched.turn(1, true);
        assert!(watched.wake(GROK, 0).await);
        watched.reconfigure(|config| config.probe.notifications.notify_grok = false);
        assert!(!watched.wake(GROK, 2_000).await);
        assert!(watched.pending().is_empty());
        // Turning it off is stored once, not on every wake-up.
        let untouched = || Err(anyhow::anyhow!("fixture"));
        assert!(!watched.wake_with(GROK, 2_000, &untouched).await.unwrap());
        watched.turn(2, true);
        assert!(!watched.wake(GROK, 2_000).await);

        watched.reconfigure(|config| config.probe.notifications.notify_grok = true);
        assert!(watched.wake(GROK, 2_000).await);
        assert!(watched.pending().is_empty());
        watched.turn(3, true);
        assert!(watched.wake(GROK, 2_000).await);
        assert_eq!(watched.pending(), [grok_id(3)]);
    }

    #[test]
    fn a_timer_repeats_whatever_the_steps_between_two_looks() {
        for step_ms in [2_000, 7_000] {
            let mut timer = Timer::default();
            let lapsed = (0..3_600_000 / step_ms)
                .filter(|n| timer.lapsed(1_000_000 + n * step_ms, 60_000))
                .count();
            assert!((55..=60).contains(&lapsed), "{lapsed}");
        }
    }
}
