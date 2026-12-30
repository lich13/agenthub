//! The monitor behind every notification that is found by reading: one loop
//! reads the sources and queues what they call for, the other sends it. The
//! Linux service and the desktop's helper process run the same two loops.
use super::{
    provider_monitor::{deliver_pending, poll_ms, NativeSources, Source, Timer},
    question_monitor::CodexThread,
    *,
};
use agenthub_core::config::{config_stamp, ConfigCache, ConfigFileStamp};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// How often either loop looks for work. Looking is a `stat` of the watched
/// files and a query for due deliveries.
const WAKE: Duration = Duration::from_secs(2);
const CONFIG_RETRY_MS: i64 = 15_000;
const IDLE_RELEASE_MS: i64 = 60_000;

pub(super) fn spawn_probe_error_monitor(state: AppState) {
    tokio::spawn(async move {
        Monitor::new(state.config_path(), &|| state.refresh_config(), &|_| {
            Ok(state.db.clone())
        })
        .run()
        .await;
    });
}

pub(super) async fn run_probe_error_monitor_daemon(config_path: PathBuf) -> Result<()> {
    super::github_ci_monitor::spawn(config_path.clone(), None);
    let cache = Mutex::new(DaemonMonitorCache::default());
    let load_config = || lock(&cache).load_config(&config_path);
    while let Err(err) = load_config() {
        tracing::warn!("Probe error monitor config load failed: {err}");
        time::sleep(Duration::from_millis(CONFIG_RETRY_MS as u64)).await;
    }
    refresh_managed_provider_hooks(&config_path)?;
    Monitor::new(&config_path, &load_config, &|config| {
        lock(&cache).panel_db(config)
    })
    .run()
    .await;
    Ok(())
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().expect("monitor state")
}

async fn release_idle_caches() {
    let idle_ttl = agenthub_core::resource_limits::DETAIL_CACHE_IDLE_TTL;
    super::antigravity::evict_idle_cache(idle_ttl).await;
    let _ = agenthub_core::read_tasks::spawn_blocking(move || {
        agenthub_core::evict_idle_detail_caches(idle_ttl);
    })
    .await;
}

#[derive(Default)]
pub(super) struct DaemonMonitorCache {
    config: ConfigCache,
    db: Option<(PathBuf, PanelDb)>,
}

impl DaemonMonitorCache {
    pub(super) fn load_config(&self, config_path: &Path) -> Result<Config> {
        self.config.load(config_path)
    }

    pub(super) fn panel_db(&mut self, config: &Config) -> Result<PanelDb> {
        if let Some((cached_path, cached_db)) = &self.db {
            if cached_path == &config.paths.db_path {
                return Ok(cached_db.clone());
            }
        }
        let db = open_panel_db(config)?;
        self.db = Some((config.paths.db_path.clone(), db.clone()));
        Ok(db)
    }
}

/// One version of the configuration, with its database.
struct Setup {
    config: Config,
    db: PanelDb,
}

#[derive(Default)]
struct Loaded {
    stamp: Option<ConfigFileStamp>,
    setup: Option<Arc<Setup>>,
    retry: Timer,
}

/// What both loops share.
struct Monitor<'a> {
    config_path: &'a Path,
    load_config: &'a notification_delivery::ConfigLoader<'a>,
    open_db: &'a (dyn Fn(&Config) -> Result<PanelDb> + Sync),
    now_ms: &'a (dyn Fn() -> i64 + Sync),
    wake: Duration,
    loaded: Mutex<Loaded>,
    /// The scan loop queued something, or read a source that a pending event
    /// waits for.
    found: Notify,
}

impl<'a> Monitor<'a> {
    fn new(
        config_path: &'a Path,
        load_config: &'a notification_delivery::ConfigLoader<'a>,
        open_db: &'a (dyn Fn(&Config) -> Result<PanelDb> + Sync),
    ) -> Self {
        Self {
            config_path,
            load_config,
            open_db,
            now_ms: &|| jiff::Timestamp::now().as_millisecond(),
            wake: WAKE,
            loaded: Mutex::default(),
            found: Notify::new(),
        }
    }

    async fn run(&self) {
        tokio::join!(self.scan_loop(), self.delivery_loop());
    }

    /// The current setup, the same one until the configuration file changes.
    /// `None` while it cannot be used.
    fn setup(&self) -> Option<Arc<Setup>> {
        let now_ms = (self.now_ms)();
        let stamp = config_stamp(self.config_path);
        let mut loaded = lock(&self.loaded);
        if loaded.stamp != stamp || (loaded.setup.is_none() && loaded.retry.due(now_ms)) {
            loaded.stamp = stamp;
            loaded.retry.set(now_ms, CONFIG_RETRY_MS);
            loaded.setup = match (self.load_config)() {
                Ok(config) => match (self.open_db)(&config) {
                    Ok(db) => Some(Arc::new(Setup { config, db })),
                    Err(err) => {
                        tracing::warn!("Probe error monitor DB open failed: {err}");
                        None
                    }
                },
                Err(err) => {
                    tracing::warn!("Probe error monitor config load failed: {err}");
                    None
                }
            };
        }
        loaded.setup.clone()
    }

    async fn scan_loop(&self) {
        let mut scans = Scans::new(self.config_path);
        let mut release = Timer::default();
        loop {
            let more = scans.round(self).await;
            if release.lapsed((self.now_ms)(), IDLE_RELEASE_MS) {
                release_idle_caches().await;
            }
            if more {
                tokio::task::yield_now().await;
            } else {
                time::sleep(self.wake).await;
            }
        }
    }

    async fn delivery_loop(&self) {
        let mut timer = Timer::default();
        loop {
            let found = tokio::select! {
                () = self.found.notified() => true,
                () = time::sleep(self.wake) => false,
            };
            self.deliver(&mut timer, found).await;
        }
    }

    /// Sends what is due. Whatever waits for its session is looked at when
    /// the scan loop read something, and on the timer.
    async fn deliver(&self, timer: &mut Timer, found: bool) {
        let Some(setup) = self.setup() else {
            return;
        };
        let (config, db, now_ms) = (&setup.config, &setup.db, (self.now_ms)());
        let warn = |what: &str, error: anyhow::Error| {
            tracing::warn!(
                "{what} failed: {}",
                safe_probe_monitor_error(&error.to_string())
            );
        };
        let timed = timer.lapsed(now_ms, poll_ms(config));
        if timed {
            match db.recover_interrupted_native_deliveries(None) {
                Ok(0) => {}
                Ok(retired) => {
                    tracing::warn!(retired, "retired unreadable interrupted native deliveries")
                }
                Err(error) => warn("interrupted notification recovery", error),
            }
            if let Err(error) = notification_delivery::review_held(db, self.load_config).await {
                warn("held notification review", error);
            }
        }
        match notification_delivery::retry_pending_with_config(db, self.load_config).await {
            // Nothing else would get through now; the next round goes on.
            Ok(true) => {
                timer.shorten(now_ms, 0);
                return;
            }
            Ok(false) => {}
            Err(error) => warn("pending notification retry", error),
        }
        if timed || found {
            match deliver_pending(self.load_config, db, None, None).await {
                Ok(true) => timer.shorten(now_ms, 0),
                Ok(false) => {}
                Err(error) => warn("native notification delivery", error),
            }
        }
    }
}

/// What the scan loop remembers of its sources. It starts over with every
/// new setup.
struct Scans {
    config_path: PathBuf,
    setup: Option<Arc<Setup>>,
    native: NativeSources,
    threads: Source,
    recent_threads: Vec<CodexThread>,
    errors: Source,
    logs_db: PathBuf,
    upkeep: Timer,
}

impl Scans {
    fn new(config_path: &Path) -> Self {
        Self {
            config_path: config_path.to_path_buf(),
            setup: None,
            native: NativeSources::new(config_path),
            threads: Source::default(),
            recent_threads: Vec::new(),
            errors: Source::default(),
            logs_db: PathBuf::new(),
            upkeep: Timer::default(),
        }
    }

    /// Reads every source that is due. Nothing here waits for the push
    /// server. Returns whether a source has more to read right away.
    async fn round(&mut self, monitor: &Monitor<'_>) -> bool {
        let Some(setup) = monitor.setup() else {
            return false;
        };
        if !self
            .setup
            .as_ref()
            .is_some_and(|known| Arc::ptr_eq(known, &setup))
        {
            *self = Self::new(&self.config_path);
            self.setup = Some(setup.clone());
        }
        let now_ms = (monitor.now_ms)();
        self.scan_threads(monitor, &setup, now_ms).await;
        self.native
            .scan(
                &setup.config,
                monitor.load_config,
                &setup.db,
                now_ms,
                &monitor.found,
            )
            .await;
        let more = self.scan_errors(monitor, &setup, now_ms).await;
        if self.upkeep.lapsed(now_ms, poll_ms(&setup.config)) {
            if let Err(error) = setup.db.maintain_notification_history_if_due(
                setup.config.probe.observability.event_retention_days,
            ) {
                tracing::warn!(
                    "notification history upkeep failed: {}",
                    safe_probe_monitor_error(&error.to_string())
                );
            }
        }
        more
    }

    async fn scan_threads(&mut self, monitor: &Monitor<'_>, setup: &Setup, now_ms: i64) {
        let config = &setup.config;
        let mut listed = true;
        if self.threads.needs_list(now_ms) {
            let (list, threads) = question_monitor::watch_threads(config).await;
            self.threads.list(list);
            match threads {
                Ok(threads) => self.recent_threads = threads,
                Err(error) => {
                    listed = false;
                    tracing::warn!(
                        "Codex question thread scan failed: {}",
                        safe_probe_monitor_error(&error.to_string())
                    );
                }
            }
        }
        if let Some(due) = self.threads.due(now_ms) {
            let again_ms = scan_codex_threads(
                &|| Ok(config.clone()),
                monitor.load_config,
                &setup.db,
                &self.recent_threads,
                poll_ms(config),
            )
            .await;
            self.threads.done(due, again_ms, poll_ms(config));
            monitor.found.notify_one();
        }
        if !listed {
            self.threads.retry(now_ms, poll_ms(config));
        }
    }

    async fn scan_errors(&mut self, monitor: &Monitor<'_>, setup: &Setup, now_ms: i64) -> bool {
        let config = &setup.config;
        let enabled = config.probe.enabled && config.probe.error_monitor.enabled;
        if enabled && self.errors.needs_list(now_ms) {
            self.logs_db = resolve_codex_paths(&config.codex.home).logs_db;
            self.errors
                .list(agenthub_core::probe_error_monitor::watch_list(
                    &self.logs_db,
                ));
        }
        let Some(due) = self.errors.due(now_ms) else {
            return false;
        };
        let read = if enabled {
            scan_codex_errors(&setup.db, config, monitor.load_config, self.logs_db.clone()).await
        } else {
            store_disabled_probe_error_monitor(&setup.db).map(|()| false)
        };
        let again_ms = match &read {
            Ok(more) => more.then_some(0),
            Err(_) => Some(poll_ms(config)),
        };
        self.errors.done(due, again_ms, poll_ms(config));
        monitor.found.notify_one();
        read.unwrap_or_else(|error| {
            tracing::warn!(
                "Probe error monitor scan failed: {}",
                safe_probe_monitor_error(&error.to_string())
            );
            false
        })
    }
}

/// One wake-up of each loop, for a database that is open already.
#[cfg(test)]
pub(super) async fn wake_once(config: &Config, db: &PanelDb) {
    let config_path = config.paths.data_dir.join("config.toml");
    let load_config = || Ok(config.clone());
    let open_db = |_: &Config| Ok(db.clone());
    let monitor = Monitor::new(&config_path, &load_config, &open_db);
    Scans::new(&config_path).round(&monitor).await;
    monitor.deliver(&mut Timer::default(), true).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::test_support::{grok_id, grok_turn, sandboxed_test_config, AsyncEnvGuard};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    #[test]
    fn a_setup_lasts_until_the_configuration_file_changes() {
        let (mut config, root) = sandboxed_test_config();
        config.security.secret_key = "11".repeat(32);
        let path = root.join("config.toml");
        let save = |config: &Config| {
            std::fs::write(&path, toml::to_string_pretty(config).unwrap()).unwrap()
        };
        save(&config);
        let (now_ms, loads) = (AtomicI64::new(1_000_000), AtomicUsize::new(0));
        let cache = Mutex::new(DaemonMonitorCache::default());
        let load = || {
            loads.fetch_add(1, Ordering::Relaxed);
            lock(&cache).load_config(&path)
        };
        let open_db = |config: &Config| lock(&cache).panel_db(config);
        let now = || now_ms.load(Ordering::Relaxed);
        let monitor = Monitor {
            now_ms: &now,
            ..Monitor::new(&path, &load, &open_db)
        };
        let first = monitor.setup().unwrap();
        assert!(Arc::ptr_eq(&first, &monitor.setup().unwrap()));
        assert_eq!(loads.load(Ordering::Relaxed), 1);

        config.probe.poll_seconds = 77;
        save(&config);
        let second = monitor.setup().unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(second.config.probe.poll_seconds, 77);

        // An unusable file stops both loops until it is looked at again.
        std::fs::write(&path, "broken").unwrap();
        for _ in 0..3 {
            assert!(monitor.setup().is_none());
        }
        assert_eq!(loads.load(Ordering::Relaxed), 3);
        now_ms.fetch_add(CONFIG_RETRY_MS, Ordering::Relaxed);
        assert!(monitor.setup().is_none());
        assert_eq!(loads.load(Ordering::Relaxed), 4);
        save(&config);
        assert!(monitor.setup().is_some());
        drop((first, second));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_changed_setting_applies_at_the_next_wake_up() {
        let (mut config, root) = sandboxed_test_config();
        config.security.secret_key = "11".repeat(32);
        config.probe.enabled = true;
        config.probe.error_monitor.enabled = false;
        let n = &mut config.probe.notifications;
        n.enabled = true;
        n.notify_codex = false;
        n.notify_grok = false;
        n.notify_grokbot = false;
        n.notify_claude = false;
        n.notify_antigravity = false;
        n.notify_dsh = false;
        n.notify_pi = false;
        let grok = root.join("grok");
        std::fs::create_dir_all(grok.join("sessions")).unwrap();
        let _env = AsyncEnvGuard::set_many(&[("GROK_HOME", &grok)]).await;
        let path = root.join("config.toml");
        let save = |config: &Config| {
            std::fs::write(&path, toml::to_string_pretty(config).unwrap()).unwrap()
        };
        save(&config);
        let load = || Config::load(&path);
        // The clock stands still: only the new setup can start a scan.
        let now = || 1_000_000;
        let monitor = Monitor {
            now_ms: &now,
            ..Monitor::new(&path, &load, &open_panel_db)
        };
        let mut scans = Scans::new(&path);
        for enabled in [false, true, false] {
            config.probe.notifications.notify_grok = enabled;
            save(&config);
            for _ in 0..2 {
                scans.round(&monitor).await;
                let stored: Vec<String> = rusqlite::Connection::open(&config.paths.db_path)
                    .unwrap()
                    .prepare("SELECT provider FROM native_probe_providers WHERE enabled=1")
                    .unwrap()
                    .query_map([], |row| row.get(0))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap();
                assert_eq!(stored, if enabled { vec!["grok"] } else { vec![] });
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Only Grok completions, pushed to the server at `listener`.
    fn grok_monitor(listener: &tokio::net::TcpListener) -> (Config, PanelDb, PathBuf) {
        let (mut config, root) = sandboxed_test_config();
        config.security.secret_key = "11".repeat(32);
        config.probe.enabled = true;
        config.probe.error_monitor.enabled = false;
        let n = &mut config.probe.notifications;
        n.enabled = true;
        n.server_url = format!("http://{}", listener.local_addr().unwrap());
        n.notify_codex = false;
        n.notify_grok = true;
        n.notify_grok_completion = true;
        n.notify_grokbot = false;
        n.notify_claude = false;
        n.notify_antigravity = false;
        n.notify_dsh = false;
        n.notify_pi = false;
        std::fs::create_dir_all(root.join("grok/sessions")).unwrap();
        std::fs::write(
            root.join("config.toml"),
            toml::to_string_pretty(&config).unwrap(),
        )
        .unwrap();
        let db = open_panel_db(&config).unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        (config, db, root)
    }

    fn native_statuses(db: &PanelDb) -> Vec<String> {
        rusqlite::Connection::open(db.path())
            .unwrap()
            .prepare("SELECT status FROM native_probe_deliveries ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[tokio::test]
    async fn an_unreachable_push_server_is_asked_once_per_round() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (config, db, root) = grok_monitor(&listener);
        drop(listener);
        let grok = root.join("grok");
        let _env = AsyncEnvGuard::set_many(&[("GROK_HOME", &grok)]).await;
        let path = root.join("config.toml");
        let load = || Ok(config.clone());
        let open_db = |_: &Config| Ok(db.clone());
        let monitor = Monitor::new(&path, &load, &open_db);
        let mut scans = Scans::new(&path);
        let mut timer = Timer::default();
        scans.round(&monitor).await;
        let ended_ms = jiff::Timestamp::now().as_millisecond() + 1_000;
        grok_turn(&grok, &grok_id(1), ended_ms, true);
        scans.round(&monitor).await;
        monitor.deliver(&mut timer, true).await;
        let queued = || {
            rusqlite::Connection::open(db.path())
                .unwrap()
                .query_row(
                    "SELECT count(*),sum(attempts) FROM probe_notification_deliveries",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )
                .unwrap()
        };
        assert_eq!(queued(), (1, 1));
        // The retry fails again, so the new event is not tried in this round,
        // but it is in the next one.
        grok_turn(&grok, &grok_id(2), ended_ms, true);
        scans.round(&monitor).await;
        rusqlite::Connection::open(db.path())
            .unwrap()
            .execute("UPDATE probe_notification_deliveries SET next_ms=0", [])
            .unwrap();
        monitor.deliver(&mut timer, true).await;
        assert_eq!(queued(), (1, 2));
        assert_eq!(native_statuses(&db)[1], "pending");
        monitor.deliver(&mut timer, false).await;
        assert_eq!(queued(), (2, 3));
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The server takes the request and never answers it.
    #[tokio::test]
    async fn a_stalled_push_server_does_not_hold_up_the_scans() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (config, db, root) = grok_monitor(&server);
        let grok = root.join("grok");
        let _env = AsyncEnvGuard::set_many(&[("GROK_HOME", &grok)]).await;
        let path = root.join("config.toml");
        let statuses = || native_statuses(&db);
        let load = || Ok(config.clone());
        let open_db = |_: &Config| Ok(db.clone());
        let monitor = Monitor {
            wake: Duration::from_millis(20),
            ..Monitor::new(&path, &load, &open_db)
        };
        let ended_ms = jiff::Timestamp::now().as_millisecond() + 1_000;
        let turn = |n| grok_turn(&grok, &grok_id(n), ended_ms, true);
        let baselined = || {
            rusqlite::Connection::open(db.path())
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM native_probe_providers WHERE enabled=1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
                > 0
        };
        let steps = async {
            while !baselined() {
                time::sleep(Duration::from_millis(10)).await;
            }
            turn(1);
            let stalled = server.accept().await.unwrap();
            assert_eq!(statuses(), ["delivering"]);
            turn(2);
            while statuses().len() < 2 {
                time::sleep(Duration::from_millis(10)).await;
            }
            // The first is still being sent, so nothing has sent the second.
            assert_eq!(statuses(), ["delivering", "pending"]);
            drop(stalled);
        };
        tokio::select! {
            () = monitor.run() => unreachable!(),
            finished = time::timeout(Duration::from_secs(7), steps) => finished.unwrap(),
        }
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn daemon_monitor_cache_reuses_unchanged_config_and_db_until_modified() {
        let root =
            std::env::temp_dir().join(format!("agenthub-daemon-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let cfg_path = root.join("config.toml");
        let db_a = root.join("panel_a.sqlite");
        let db_b = root.join("panel_b.sqlite");
        let mut cfg = Config::current_defaults().unwrap();
        cfg.paths.data_dir = root.clone();
        cfg.paths.db_path = db_a.clone();
        cfg.security.secret_key = agenthub_core::crypto::SecretBox::random_key_material();
        cfg.probe.poll_seconds = 25;
        std::fs::write(&cfg_path, toml::to_string_pretty(&cfg).unwrap()).unwrap();

        let mut cache = DaemonMonitorCache::default();
        let loaded_1 = cache.load_config(&cfg_path).unwrap();
        assert_eq!(loaded_1.probe.poll_seconds, 25);
        let db_1 = cache.panel_db(&loaded_1).unwrap();
        db_1.set_setting("daemon_cache_probe", "ok").unwrap();

        // Unchanged config & db_path reuse cached instances.
        let loaded_2 = cache.load_config(&cfg_path).unwrap();
        let db_2 = cache.panel_db(&loaded_2).unwrap();
        assert_eq!(
            db_2.get_setting("daemon_cache_probe").unwrap().as_deref(),
            Some("ok")
        );

        // Changing config file size/content invalidates cached Config and switches DB when db_path changes.
        cfg.probe.poll_seconds = 45;
        cfg.paths.db_path = db_b.clone();
        std::fs::write(&cfg_path, toml::to_string_pretty(&cfg).unwrap()).unwrap();
        let loaded_3 = cache.load_config(&cfg_path).unwrap();
        assert_eq!(loaded_3.probe.poll_seconds, 45);
        let db_3 = cache.panel_db(&loaded_3).unwrap();
        assert!(db_3.get_setting("daemon_cache_probe").unwrap().is_none());

        drop(db_1);
        drop(db_2);
        drop(db_3);
        drop(cache);
        let _ = std::fs::remove_dir_all(&root);
    }
}
