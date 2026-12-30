pub(crate) mod migration_lock;
#[cfg(test)]
mod migration_tests;
use crate::crypto::SecretBox;
use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose, Engine as _};
use jiff::Timestamp;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

mod encrypted_records;
mod native_probe;
mod notification_channels;
pub use native_probe::{NativeDelivery, NativeStaged};
pub use notification_channels::{
    notification_retry_delay_ms, CodexStage, CodexTurnClaim, NotificationDelivery,
    NotificationLease, CODEX_COMPLETION_BASELINE, NOTIFICATION_LIFETIME_MS,
    NOTIFICATION_SOURCE_WAIT_MS,
};

pub(crate) fn table_columns(
    conn: &Connection,
    table: &str,
) -> Result<std::collections::HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    rows.collect::<rusqlite::Result<std::collections::HashSet<_>>>()
        .map_err(Into::into)
}

const SCHEMA_THREE_INDEX_SPECS: &[(&str, &str, &str)] = &[
    (
        "idx_native_probe_unfinished",
        "native_probe_deliveries",
        "CREATE INDEX IF NOT EXISTS idx_native_probe_unfinished ON native_probe_deliveries(status,created_at,event_key) WHERE status='pending' OR status='delivering';",
    ),
    (
        "idx_probe_events_notification_key",
        "probe_events",
        "CREATE INDEX IF NOT EXISTS idx_probe_events_notification_key ON probe_events(json_extract(payload_json,'$.notification_event_key')) WHERE json_valid(payload_json);",
    ),
    (
        "idx_probe_error_incidents_event",
        "probe_error_incidents",
        "CREATE INDEX IF NOT EXISTS idx_probe_error_incidents_event ON probe_error_incidents(event_id) WHERE event_id IS NOT NULL;",
    ),
    (
        "idx_audit_log_created_at",
        "audit_log",
        "CREATE INDEX IF NOT EXISTS idx_audit_log_created_at ON audit_log(created_at);",
    ),
    (
        "idx_jobs_started_at",
        "jobs",
        "CREATE INDEX IF NOT EXISTS idx_jobs_started_at ON jobs(started_at DESC);",
    ),
    (
        "idx_jobs_kind_started_at",
        "jobs",
        "CREATE INDEX IF NOT EXISTS idx_jobs_kind_started_at ON jobs(kind, started_at DESC);",
    ),
    (
        "idx_native_probe_deliveries_updated_at",
        "native_probe_deliveries",
        "CREATE INDEX IF NOT EXISTS idx_native_probe_deliveries_updated_at ON native_probe_deliveries(status, updated_at);",
    ),
    (
        "idx_native_probe_claude_session",
        "native_probe_deliveries",
        "CREATE INDEX IF NOT EXISTS idx_native_probe_claude_session ON native_probe_deliveries(json_extract(event_json,'$.session_key')) WHERE provider='claude_code' AND json_valid(event_json);",
    ),
    (
        "idx_probe_events_dedupe_created",
        "probe_events",
        "CREATE INDEX IF NOT EXISTS idx_probe_events_dedupe_created ON probe_events(dedupe_key, created_at DESC) WHERE dedupe_key IS NOT NULL;",
    ),
    (
        "idx_probe_error_incidents_pending",
        "probe_error_incidents",
        "CREATE INDEX IF NOT EXISTS idx_probe_error_incidents_pending ON probe_error_incidents(created_at ASC, source_ts ASC, source_ts_nanos ASC, source_row_id ASC) WHERE bark_status='pending';",
    ),
    (
        "idx_probe_dedupe_expires_at",
        "probe_dedupe",
        "CREATE INDEX IF NOT EXISTS idx_probe_dedupe_expires_at ON probe_dedupe(expires_at);",
    ),
];

#[derive(Clone)]
pub struct PanelDb {
    path: PathBuf,
    conn: Arc<Mutex<Connection>>,
    crypto: SecretBox,
    delivery_scan_cursor: Arc<Mutex<Option<(i64, String)>>>,
    last_audit_prune_at: Arc<std::sync::atomic::AtomicI64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProbeEvent {
    pub id: String,
    pub kind: String,
    pub thread_id: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
    pub dedupe_key: Option<String>,
    pub source: String,
    pub payload: Value,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct NewProbeEvent<'a> {
    pub kind: &'a str,
    pub thread_id: Option<&'a str>,
    pub title: Option<&'a str>,
    pub message: Option<&'a str>,
    pub dedupe_key: Option<&'a str>,
    pub source: &'a str,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeErrorIncident {
    pub incident_key: String,
    pub source_ts: i64,
    pub source_ts_nanos: i64,
    pub source_row_id: i64,
    pub thread_id: String,
    pub turn_id: String,
    pub classification: String,
    pub error_sha256: String,
    pub error_summary: String,
    pub event_id: Option<String>,
    pub bark_status: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct NewProbeErrorIncident {
    pub incident_key: String,
    pub source_ts: i64,
    pub source_ts_nanos: i64,
    pub source_row_id: i64,
    pub thread_id: String,
    pub turn_id: String,
    pub classification: String,
    pub error_sha256: String,
    pub error_summary: String,
}

impl PanelDb {
    pub fn open_with_secret_box(path: impl AsRef<Path>, crypto: SecretBox) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create data dir {}", parent.display()))?;
        }
        let conn = Connection::open(&path).with_context(|| format!("open {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        // Room for every statement of a monitor round: the default of 16 has
        // each one compiled again on every wake-up.
        conn.set_prepared_statement_cache_capacity(96);
        let db = Self {
            path,
            conn: Arc::new(Mutex::new(conn)),
            crypto,
            delivery_scan_cursor: Arc::new(Mutex::new(None)),
            last_audit_prune_at: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        };
        db.migrate()?;
        {
            let conn = db.conn.lock().expect("db mutex");
            conn.execute_batch(
                "PRAGMA cache_size=-2048; PRAGMA temp_store=MEMORY; PRAGMA journal_size_limit=4194304;",
            )?;
        }
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn now() -> i64 {
        Timestamp::now().as_second()
    }

    fn missing_schema_three_index_ddls(conn: &Connection) -> Result<Vec<&'static str>> {
        let mut stmt =
            conn.prepare("SELECT type, name FROM sqlite_master WHERE type IN ('table', 'index')")?;
        let mut tables = std::collections::HashSet::new();
        let mut indexes = std::collections::HashSet::new();
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (kind, name) = row?;
            if kind == "table" {
                tables.insert(name);
            } else if kind == "index" {
                indexes.insert(name);
            }
        }
        Ok(SCHEMA_THREE_INDEX_SPECS
            .iter()
            .filter(|&&(idx_name, tbl_name, _)| {
                tables.contains(tbl_name) && !indexes.contains(idx_name)
            })
            .map(|&(_, _, ddl)| ddl)
            .collect())
    }

    fn migrate(&self) -> Result<()> {
        const SCHEMA_VERSION: i64 = 3;
        {
            let conn = self.conn.lock().expect("db mutex");
            conn.execute_batch("PRAGMA foreign_keys=ON;")?;
            let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version >= SCHEMA_VERSION && Self::missing_schema_three_index_ddls(&conn)?.is_empty()
            {
                return Ok(());
            }
        }
        let _migration = migration_lock::MigrationLock::acquire(&self.path)?;
        let mut conn = self.conn.lock().expect("db mutex");
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version >= SCHEMA_VERSION {
            let missing = Self::missing_schema_three_index_ddls(&conn)?;
            if !missing.is_empty() {
                let tx = conn.transaction()?;
                for ddl in missing {
                    tx.execute_batch(ddl)?;
                }
                tx.commit()?;
            }
            return Ok(());
        }
        let populated: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%')", [], |row| row.get(0))?;
        anyhow::ensure!(
            !populated,
            "旧数据库请先使用 v2.0.10 完成升级；原数据已保留"
        );
        // Incremental auto_vacuum and WAL mode persist; only a fresh store sets them before table creation.
        conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; PRAGMA journal_mode=WAL;")?;
        let tx = conn.transaction()?;
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS settings (
              key TEXT PRIMARY KEY,
              value TEXT NOT NULL,
              updated_at INTEGER NOT NULL
            );


            CREATE TABLE IF NOT EXISTS audit_log (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              admin_id TEXT,
              action TEXT NOT NULL,
              target_type TEXT,
              target_id TEXT,
              ip TEXT,
              detail_json TEXT NOT NULL,
              created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS jobs (
              id TEXT PRIMARY KEY,
              kind TEXT NOT NULL,
              status TEXT NOT NULL,
              title TEXT NOT NULL,
              thread_id TEXT,
              turn_id TEXT,
              started_at INTEGER NOT NULL,
              finished_at INTEGER,
              exit_code INTEGER,
              output TEXT NOT NULL DEFAULT '',
              error TEXT
            );


            CREATE TABLE IF NOT EXISTS probe_events (
              id TEXT PRIMARY KEY,
              kind TEXT NOT NULL,
              thread_id TEXT,
              title TEXT,
              message TEXT,
              dedupe_key TEXT,
              source TEXT NOT NULL,
              payload_json TEXT NOT NULL,
              created_at INTEGER NOT NULL,
              handled_at INTEGER
            );

            CREATE INDEX IF NOT EXISTS idx_probe_events_created_at
              ON probe_events(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_probe_events_thread_created_at
              ON probe_events(thread_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS probe_dedupe (
              namespace TEXT NOT NULL,
              dedupe_key TEXT NOT NULL,
              expires_at INTEGER NOT NULL,
              created_at INTEGER NOT NULL,
              PRIMARY KEY(namespace, dedupe_key)
            );

            CREATE TABLE IF NOT EXISTS probe_error_incidents (
              incident_key TEXT PRIMARY KEY,
              source_ts INTEGER NOT NULL,
              source_ts_nanos INTEGER NOT NULL,
              source_row_id INTEGER NOT NULL,
              thread_id TEXT NOT NULL,
              turn_id TEXT NOT NULL,
              classification TEXT NOT NULL,
              error_sha256 TEXT NOT NULL,
              error_summary TEXT NOT NULL,
              event_id TEXT,
              bark_status TEXT NOT NULL DEFAULT 'pending',
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_probe_error_incidents_source
              ON probe_error_incidents(source_ts, source_ts_nanos, source_row_id);

            CREATE TABLE IF NOT EXISTS native_probe_providers (
              provider TEXT PRIMARY KEY,
              enabled INTEGER NOT NULL,
              activated_ms INTEGER NOT NULL,
              scanned_at INTEGER NOT NULL,
              stream_count INTEGER NOT NULL,
              error_count INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS native_probe_streams (
              provider TEXT NOT NULL,
              session_key TEXT NOT NULL,
              identity TEXT NOT NULL,
              cursor INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              PRIMARY KEY(provider, session_key)
            );
            CREATE TABLE IF NOT EXISTS native_probe_deliveries (
              event_key TEXT PRIMARY KEY,
              provider TEXT NOT NULL,
              event_json TEXT NOT NULL,
              ciphertext BLOB,
              nonce BLOB,
              status TEXT NOT NULL,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL
            );

            "#,
        )?;
        tx.execute_batch(notification_channels::SCHEMA)?;
        for &(_, _, ddl) in SCHEMA_THREE_INDEX_SPECS {
            tx.execute_batch(ddl)?;
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached("SELECT value FROM settings WHERE key=?1")?;
        stmt.query_row(params![key], |row| row.get(0))
            .optional()
            .map_err(Into::into)
    }

    pub(crate) fn with_transaction<T>(
        &self,
        update: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut conn = self.conn.lock().expect("db mutex");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let result = update(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn get_setting_with_updated_at(&self, key: &str) -> Result<Option<(String, i64)>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt =
            conn.prepare_cached("SELECT value, updated_at FROM settings WHERE key=?1")?;
        stmt.query_row(params![key], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()
            .map_err(Into::into)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO settings(key, value, updated_at) VALUES(?1, ?2, ?3)
            ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at
            "#,
        )?;
        stmt.execute(params![key, value, Self::now()])?;
        Ok(())
    }

    fn notification_baseline_in_transaction(
        tx: &rusqlite::Transaction<'_>,
        key: &str,
        enabled: bool,
        now_ms: i64,
    ) -> Result<Option<i64>> {
        let previous: Option<String> = tx
            .prepare_cached("SELECT value FROM settings WHERE key=?1")?
            .query_row([key], |row| row.get(0))
            .optional()?;
        let previous =
            previous.and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok());
        if previous.as_ref().and_then(|v| v["enabled"].as_bool()) == Some(enabled) {
            if let Some(since) = previous.as_ref().and_then(|v| v["since_ms"].as_i64()) {
                return Ok(enabled.then_some(since));
            }
        }
        let since = if previous.as_ref().and_then(|v| v["enabled"].as_bool()) == Some(true) {
            previous
                .as_ref()
                .and_then(|v| v["since_ms"].as_i64())
                .unwrap_or(now_ms)
        } else {
            now_ms
        };
        tx.prepare_cached("INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at")?
            .execute(rusqlite::params![key, serde_json::json!({"enabled":enabled,"since_ms":since}).to_string(), Self::now()])?;
        Ok(enabled.then_some(since))
    }

    /// Reads used during source revalidation must never mutate enablement from an older snapshot.
    pub fn current_notification_baseline(&self, key: &str) -> Result<Option<i64>> {
        Ok(self
            .get_setting(key)?
            .and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
            .filter(|value| value["enabled"] == true)
            .and_then(|value| value["since_ms"].as_i64()))
    }

    pub(crate) fn sync_question_baselines(
        tx: &rusqlite::Transaction<'_>,
        config: &crate::config::Config,
        now_ms: i64,
    ) -> Result<()> {
        for key in ["probe_feedback_baseline", "probe_async_question_baseline"] {
            Self::notification_baseline_in_transaction(
                tx,
                key,
                config.probe.codex_questions_enabled(),
                now_ms,
            )?;
        }
        Ok(())
    }

    /// The completion monitor reports no turn that ended before this baseline.
    pub(crate) fn sync_completion_baseline(
        tx: &rusqlite::Transaction<'_>,
        config: &crate::config::Config,
        now_ms: i64,
    ) -> Result<()> {
        Self::notification_baseline_in_transaction(
            tx,
            CODEX_COMPLETION_BASELINE,
            config.probe.codex_completions_enabled(),
            now_ms,
        )?;
        Ok(())
    }

    pub fn touch_setting_if_older_than(&self, key: &str, min_age_seconds: i64) -> Result<bool> {
        let now = Self::now();
        let threshold = now - min_age_seconds.max(1);
        let conn = self.conn.lock().expect("db mutex");
        Ok(conn.execute(
            "UPDATE settings SET updated_at = ?2 WHERE key = ?1 AND updated_at <= ?3",
            rusqlite::params![key, now, threshold],
        )? > 0)
    }

    pub fn retain_active_unresolved_markers(
        &self,
        namespace: &str,
        marker_keys: &[String],
    ) -> Result<()> {
        let mut sorted: Vec<&str> = marker_keys
            .iter()
            .map(String::as_str)
            .filter(|k| {
                k.starts_with("probe_feedback_delivery:")
                    || k.starts_with("probe_passive_sent_marker:")
                    || k.starts_with("probe_async_question_delivery:")
            })
            .collect();
        sorted.sort_unstable();
        sorted.dedup();
        let setting_key = format!("probe_active_unresolved_markers:{namespace}");
        let encoded = serde_json::to_string(&sorted)?;
        let now = Self::now();
        if let Some((prev_val, prev_at)) = self.get_setting_with_updated_at(&setting_key)? {
            if prev_val == encoded && now.saturating_sub(prev_at) < 86_400 {
                return Ok(());
            }
        }
        self.set_setting(&setting_key, &encoded)
    }

    pub fn set_secret_setting_bytes(&self, key: &str, plaintext: &[u8]) -> Result<()> {
        self.with_transaction(|tx| self.set_secret_setting_bytes_in_transaction(tx, key, plaintext))
    }

    pub(crate) fn set_secret_setting_bytes_in_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
        key: &str,
        plaintext: &[u8],
    ) -> Result<()> {
        if plaintext.is_empty() {
            return Ok(());
        }
        let value = self.encrypt_setting(key, plaintext)?;
        tx.execute("INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at", params![key,value,Self::now()])?;
        Ok(())
    }

    fn encrypt_setting(&self, key: &str, plaintext: &[u8]) -> Result<String> {
        let (ciphertext, nonce) = self.crypto.encrypt(&["setting", key], plaintext)?;
        Ok(serde_json::json!({
            "ciphertext": general_purpose::STANDARD.encode(ciphertext),
            "nonce": general_purpose::STANDARD.encode(nonce)
        })
        .to_string())
    }

    pub fn get_secret_setting_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let Some(value) = self.get_setting(key)? else {
            return Ok(None);
        };
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        match encrypted_setting_parts(trimmed) {
            Some(Ok((ciphertext, nonce))) => self
                .crypto
                .decrypt(&["setting", key], &ciphertext, &nonce)
                .map(Some),
            Some(Err(err)) => Err(err),
            None => Ok(Some(trimmed.as_bytes().to_vec())),
        }
    }

    fn prune_audit(conn: &Connection, now: i64) -> Result<()> {
        const RETENTION_SECONDS: i64 = 90 * 86_400;
        conn.execute(
            "DELETE FROM audit_log WHERE created_at < ?1",
            [now - RETENTION_SECONDS],
        )?;
        Ok(())
    }

    pub fn record_audit(
        &self,
        admin_id: Option<&str>,
        action: &str,
        target_type: Option<&str>,
        target_id: Option<&str>,
        detail: Value,
    ) -> Result<()> {
        use std::sync::atomic::Ordering;
        let mut conn = self.conn.lock().expect("db mutex");
        let tx = conn.transaction()?;
        let now = Self::now();
        let last_prune = self.last_audit_prune_at.load(Ordering::Relaxed);
        let should_prune = last_prune == 0 || now.saturating_sub(last_prune) >= 3600;
        if should_prune {
            Self::prune_audit(&tx, now)?;
        }
        tx.prepare_cached(
            r#"
            INSERT INTO audit_log(admin_id, action, target_type, target_id, detail_json, created_at)
            VALUES(?1, ?2, ?3, ?4, ?5, ?6)
            "#,
        )?
        .execute(params![
            admin_id,
            action,
            target_type,
            target_id,
            detail.to_string(),
            now
        ])?;
        tx.commit()?;
        if should_prune {
            self.last_audit_prune_at.store(now, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn create_job(&self, id: &str, kind: &str, title: &str) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex");
        conn.prepare_cached(
            "INSERT INTO jobs(id, kind, status, title, started_at) VALUES(?1, ?2, 'running', ?3, ?4)",
        )?
        .execute(params![id, kind, title, Self::now()])?;
        Ok(())
    }

    pub fn append_job_output(&self, id: &str, chunk: &str) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex");
        conn.prepare_cached("UPDATE jobs SET output = output || ?2 WHERE id=?1")?
            .execute(params![id, chunk])?;
        Ok(())
    }

    pub fn finish_job(
        &self,
        id: &str,
        status: &str,
        exit_code: Option<i32>,
        error: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex");
        conn.prepare_cached(
            "UPDATE jobs SET status=?2, finished_at=?3, exit_code=?4, error=?5 WHERE id=?1",
        )?
        .execute(params![id, status, Self::now(), exit_code, error])?;
        Ok(())
    }

    pub fn list_jobs(&self, limit: u32) -> Result<Vec<JobRecord>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached(
            "SELECT id, kind, status, title, started_at, finished_at, exit_code, '' AS output, error FROM jobs ORDER BY started_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], job_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn latest_job_by_kinds(
        &self,
        kinds: &[&str],
        include_output: bool,
    ) -> Result<Option<JobRecord>> {
        if kinds.is_empty() {
            return Ok(None);
        }
        let placeholders = (0..kinds.len())
            .map(|idx| format!("?{}", idx + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, kind, status, title, started_at, finished_at, exit_code, CASE WHEN ?1 THEN output ELSE '' END, error FROM jobs WHERE kind IN ({placeholders}) ORDER BY started_at DESC, rowid DESC LIMIT 1"
        );
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached(&sql)?;
        let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(kinds.len() + 1);
        bound.push(&include_output);
        for kind in kinds {
            bound.push(kind);
        }
        stmt.query_row(bound.as_slice(), job_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn job(&self, id: &str) -> Result<Option<JobRecord>> {
        self.job_with_output(id, true)
    }

    pub fn job_with_output(&self, id: &str, include_output: bool) -> Result<Option<JobRecord>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached(
            "SELECT id, kind, status, title, started_at, finished_at, exit_code, CASE WHEN ?2 THEN output ELSE '' END, error FROM jobs WHERE id=?1",
        )?;
        stmt.query_row(params![id, include_output], job_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn record_probe_event(&self, event: NewProbeEvent<'_>) -> Result<ProbeEvent> {
        self.with_transaction(|tx| record_probe_event_in(tx, event))
    }

    pub fn list_probe_events(&self, limit: u32) -> Result<Vec<ProbeEvent>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT id, kind, thread_id, title, message, dedupe_key, source, payload_json, created_at
            FROM probe_events
            ORDER BY created_at DESC, rowid DESC
            LIMIT ?1
            "#,
        )?;
        let rows = stmt.query_map(params![limit.clamp(1, 500)], probe_event_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn has_probe_dedupe(&self, namespace: &str, dedupe_key: &str) -> Result<bool> {
        let now = Self::now();
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM probe_dedupe WHERE namespace=?1 AND dedupe_key=?2 AND expires_at>?3)",
        )?;
        stmt.query_row(params![namespace, dedupe_key, now], |r| r.get(0))
            .map_err(Into::into)
    }

    pub fn claim_probe_error_incident(&self, incident: &NewProbeErrorIncident) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex");
        let now = Self::now();
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT OR IGNORE INTO probe_error_incidents(
              incident_key, source_ts, source_ts_nanos, source_row_id,
              thread_id, turn_id, classification, error_sha256, error_summary,
              bark_status, created_at, updated_at
            ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?10)
            "#,
        )?;
        Ok(stmt.execute(params![
            incident.incident_key,
            incident.source_ts,
            incident.source_ts_nanos,
            incident.source_row_id,
            incident.thread_id,
            incident.turn_id,
            incident.classification,
            incident.error_sha256,
            incident.error_summary,
            now,
        ])? == 1)
    }

    pub fn probe_error_incident_count(&self) -> Result<u64> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached("SELECT COUNT(*) FROM probe_error_incidents")?;
        stmt.query_row([], |row| row.get(0)).map_err(Into::into)
    }

    pub fn list_pending_probe_error_deliveries(
        &self,
        limit: u32,
    ) -> Result<Vec<ProbeErrorIncident>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut statement = conn.prepare_cached(
            r#"
            SELECT incident_key, source_ts, source_ts_nanos, source_row_id,
                   thread_id, turn_id, classification, error_sha256, error_summary,
                   event_id, bark_status, created_at, updated_at
            FROM probe_error_incidents
            WHERE bark_status='pending'
            ORDER BY created_at ASC, source_ts ASC, source_ts_nanos ASC, source_row_id ASC
            LIMIT ?1
            "#,
        )?;
        let rows =
            statement.query_map(params![limit.clamp(1, 100)], probe_error_incident_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn update_probe_error_incident_delivery(
        &self,
        incident_key: &str,
        event_id: Option<&str>,
        bark_status: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex");
        conn.prepare_cached(
            r#"
            UPDATE probe_error_incidents
            SET event_id=COALESCE(?2, event_id),
                bark_status=COALESCE((SELECT json_extract(payload_json,'$.bark.status')
                    FROM probe_events WHERE id=COALESCE(?2,probe_error_incidents.event_id)),?3),
                updated_at=?4
            WHERE incident_key=?1
            "#,
        )?
        .execute(params![incident_key, event_id, bark_status, Self::now()])?;
        Ok(())
    }

    pub fn probe_event_id_by_dedupe_key(&self, dedupe_key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM probe_events WHERE dedupe_key=?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
        )?;
        stmt.query_row(params![dedupe_key], |row| row.get(0))
            .optional()
            .map_err(Into::into)
    }

    pub fn maintain_probe_events(
        &self,
        retention_days: u32,
        max_delete_rows: u32,
    ) -> Result<(usize, usize)> {
        let now = Self::now();
        let cutoff = now - i64::from(retention_days.max(1)) * 86_400;
        let limit = i64::from(max_delete_rows.max(1));
        let marker_cutoff = now - i64::from(retention_days.clamp(7, 3650)) * 86_400;
        let mut conn = self.conn.lock().expect("db mutex");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        Self::prune_audit(&tx, now)?;
        let events_deleted = tx.execute(
            "DELETE FROM probe_events WHERE rowid IN (
                SELECT rowid FROM probe_events WHERE created_at < ?1 ORDER BY created_at ASC LIMIT ?2
            )",
            params![cutoff, limit],
        )?;
        let dedupe_deleted = tx.execute(
            "DELETE FROM probe_dedupe WHERE rowid IN (
                SELECT rowid FROM probe_dedupe WHERE expires_at <= ?1 ORDER BY expires_at ASC LIMIT ?2
            )",
            params![now, limit],
        )?;
        let mut protected_markers = std::collections::HashSet::new();
        {
            let mut stmt = tx.prepare(
                "SELECT value FROM settings WHERE key LIKE 'probe_active_unresolved_markers:%' AND updated_at >= ?1",
            )?;
            let rows = stmt.query_map([marker_cutoff], |row| row.get::<_, String>(0))?;
            for value in rows.flatten() {
                if let Ok(keys) = serde_json::from_str::<Vec<String>>(&value) {
                    protected_markers.extend(keys);
                }
            }
        }
        let candidate_markers: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT key FROM settings
                 WHERE (
                     key LIKE 'probe_feedback_delivery:%'
                     OR key LIKE 'probe_passive_sent_marker:%'
                     OR key LIKE 'probe_async_question_delivery:%'
                     OR key LIKE 'probe_completion_delivery:%'
                 ) AND updated_at < ?1
                 ORDER BY updated_at ASC
                 LIMIT ?2",
            )?;
            let rows =
                stmt.query_map(params![marker_cutoff, limit], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let expired_markers: Vec<_> = candidate_markers
            .into_iter()
            .filter(|key| !protected_markers.contains(key))
            .collect();
        if !expired_markers.is_empty() {
            tx.execute(
                "DELETE FROM settings WHERE key IN (SELECT value FROM json_each(?1))",
                [serde_json::to_string(&expired_markers)?],
            )?;
        }
        tx.execute(
            "DELETE FROM probe_notification_deliveries WHERE rowid IN (
                SELECT rowid FROM probe_notification_deliveries
                WHERE status IN ('sent', 'failed', 'skipped', 'legacy', 'unknown')
                  AND updated_ms < ?1
                ORDER BY updated_ms ASC
                LIMIT ?2
            )",
            params![marker_cutoff * 1_000, limit],
        )?;
        tx.execute(
            "DELETE FROM probe_error_incidents WHERE rowid IN (
                SELECT rowid FROM probe_error_incidents
                WHERE bark_status != 'pending' AND updated_at < ?1
                ORDER BY updated_at ASC
                LIMIT ?2
            )",
            params![marker_cutoff, limit],
        )?;
        tx.execute(
            "DELETE FROM jobs WHERE rowid IN (
                SELECT rowid FROM jobs
                WHERE status IN ('succeeded', 'failed', 'cancelled')
                  AND COALESCE(finished_at, started_at) < ?1
                  AND rowid NOT IN (
                      SELECT rowid FROM jobs ORDER BY started_at DESC, rowid DESC LIMIT 200
                  )
                ORDER BY started_at ASC
                LIMIT ?2
            )",
            params![marker_cutoff, limit],
        )?;
        tx.commit()?;
        Ok((events_deleted, dedupe_deleted))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub title: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub output: String,
    pub error: Option<String>,
}

/// Adds an event to the history. One notification keeps one event: a later
/// report of the same `notification_event_key` only completes the first.
fn record_probe_event_in(
    tx: &rusqlite::Transaction<'_>,
    event: NewProbeEvent<'_>,
) -> Result<ProbeEvent> {
    if let Some(key) = event.payload["notification_event_key"]
        .as_str()
        .filter(|key| !key.is_empty())
    {
        let recorded = tx
            .prepare_cached(
                "SELECT id, kind, thread_id, title, message, dedupe_key, source, payload_json, created_at
                 FROM probe_events
                 WHERE json_valid(payload_json) AND json_extract(payload_json,'$.notification_event_key')=?1
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
            )?
            .query_row([key], probe_event_from_row)
            .optional()?;
        if let Some(mut recorded) = recorded {
            // The queue knows the result better than a repeated report does.
            let outcome: Option<String> = tx
                .prepare_cached("SELECT outcome_json FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'")?
                .query_row([key], |row| row.get(0))
                .optional()?
                .flatten();
            complete_probe_event(
                &mut recorded,
                &event,
                outcome.and_then(|raw| serde_json::from_str(&raw).ok()),
            );
            tx.prepare_cached(
                "UPDATE probe_events SET title=?2, message=?3, payload_json=?4 WHERE id=?1",
            )?
            .execute(params![
                recorded.id,
                recorded.title,
                recorded.message,
                recorded.payload.to_string()
            ])?;
            return Ok(recorded);
        }
    }
    let recorded = ProbeEvent {
        id: Uuid::new_v4().to_string(),
        kind: event.kind.to_string(),
        thread_id: event.thread_id.map(str::to_string),
        title: event.title.map(str::to_string),
        message: event.message.map(str::to_string),
        dedupe_key: event.dedupe_key.map(str::to_string),
        source: event.source.to_string(),
        payload: event.payload,
        created_at: PanelDb::now(),
    };
    tx.prepare_cached(
        r#"
        INSERT INTO probe_events(
          id, kind, thread_id, title, message, dedupe_key, source, payload_json, created_at
        )
        VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        "#,
    )?
    .execute(params![
        recorded.id,
        recorded.kind,
        recorded.thread_id,
        recorded.title,
        recorded.message,
        recorded.dedupe_key,
        recorded.source,
        recorded.payload.to_string(),
        recorded.created_at,
    ])?;
    Ok(recorded)
}

/// Takes the latest delivery result, the text that says more, and every field
/// the recorded event lacks from a later report of the same notification.
fn complete_probe_event(
    recorded: &mut ProbeEvent,
    report: &NewProbeEvent<'_>,
    outcome: Option<Value>,
) {
    let length = |text: Option<&str>| text.unwrap_or_default().chars().count();
    if recorded.title.is_none() {
        recorded.title = report.title.map(str::to_string);
    }
    if length(report.message) > length(recorded.message.as_deref()) {
        recorded.message = report.message.map(str::to_string);
    }
    let mut report = report.payload.clone();
    if let Some(outcome) = outcome {
        report["bark_status"] = outcome["status"].clone();
        report["bark"] = outcome;
    }
    let fuller =
        length(report["body_summary"].as_str()) > length(recorded.payload["body_summary"].as_str());
    let (Some(payload), Value::Object(report)) = (recorded.payload.as_object_mut(), report) else {
        return;
    };
    for (field, value) in report {
        let replaces = match field.as_str() {
            "bark" | "bark_status" => true,
            "body_summary" | "body_source" => fuller,
            _ => payload.get(&field).is_none_or(Value::is_null),
        };
        if replaces {
            payload.insert(field, value);
        }
    }
}

fn job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    Ok(JobRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        status: row.get(2)?,
        title: row.get(3)?,
        started_at: row.get(4)?,
        finished_at: row.get(5)?,
        exit_code: row.get(6)?,
        output: row.get(7)?,
        error: row.get(8)?,
    })
}

fn probe_event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProbeEvent> {
    let payload_json: String = row.get(7)?;
    let payload = serde_json::from_str(&payload_json).unwrap_or(Value::Null);
    Ok(ProbeEvent {
        id: row.get(0)?,
        kind: row.get(1)?,
        thread_id: row.get(2)?,
        title: row.get(3)?,
        message: row.get(4)?,
        dedupe_key: row.get(5)?,
        source: row.get(6)?,
        payload,
        created_at: row.get(8)?,
    })
}

fn probe_error_incident_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProbeErrorIncident> {
    Ok(ProbeErrorIncident {
        incident_key: row.get(0)?,
        source_ts: row.get(1)?,
        source_ts_nanos: row.get(2)?,
        source_row_id: row.get(3)?,
        thread_id: row.get(4)?,
        turn_id: row.get(5)?,
        classification: row.get(6)?,
        error_sha256: row.get(7)?,
        error_summary: row.get(8)?,
        event_id: row.get(9)?,
        bark_status: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

fn encrypted_setting_parts(value: &str) -> Option<Result<(Vec<u8>, Vec<u8>)>> {
    let Ok(json) = serde_json::from_str::<Value>(value) else {
        return None;
    };
    let Value::Object(map) = json else {
        return None;
    };
    if !(map.contains_key("ciphertext") || map.contains_key("nonce")) {
        return None;
    }
    let result = (|| {
        let ciphertext = map
            .get("ciphertext")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid encrypted setting ciphertext"))?;
        let nonce = map
            .get("nonce")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid encrypted setting nonce"))?;
        let ciphertext = general_purpose::STANDARD
            .decode(ciphertext)
            .context("invalid encrypted setting ciphertext")?;
        let nonce = general_purpose::STANDARD
            .decode(nonce)
            .context("invalid encrypted setting nonce")?;
        Ok((ciphertext, nonce))
    })();
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::{NewProbeEvent, PanelDb};
    use serde_json::json;
    use std::fs;

    #[test]
    fn audit_retention_runs_on_ssh_writes_and_probe_maintenance() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let now = PanelDb::now();
        let seed = || {
            let conn = db.conn.lock().unwrap();
            for (action, days) in [("expired", 91), ("recent", 89)] {
                conn.execute(
                    "INSERT INTO audit_log(action, detail_json, created_at) VALUES (?1,'{}',?2)",
                    rusqlite::params![action, now - days * 86_400],
                )
                .unwrap();
            }
        };
        let count = |action: &str| {
            db.conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM audit_log WHERE action=?1",
                    [action],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        seed();
        db.record_audit(
            Some("ssh-administrator"),
            "settings",
            None,
            None,
            serde_json::Value::Null,
        )
        .unwrap();
        assert_eq!(
            (count("expired"), count("recent"), count("settings")),
            (0, 1, 1)
        );
        seed();
        db.maintain_probe_events(1, 10).unwrap();
        assert_eq!((count("expired"), count("recent")), (0, 2));
    }

    #[test]
    fn notification_baseline_only_writes_on_activation_changes() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_setting("fixture", r#"{"enabled":true,"since_ms":1}"#)
            .unwrap();
        let changes = || {
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let baseline = |enabled: bool| {
            db.with_transaction(|tx| {
                PanelDb::notification_baseline_in_transaction(
                    tx,
                    "fixture",
                    enabled,
                    jiff::Timestamp::now().as_millisecond(),
                )
            })
            .unwrap()
        };
        let before = changes();
        assert_eq!(baseline(true), Some(1));
        assert_eq!(changes(), before);
        assert_eq!(baseline(false), None);
        let disabled = changes();
        assert_eq!(baseline(false), None);
        assert_eq!(changes(), disabled);
        let restarted = baseline(true).unwrap();
        assert!(restarted > 1);
        let enabled = changes();
        assert_eq!(baseline(true), Some(restarted));
        assert_eq!(changes(), enabled);
    }

    #[test]
    fn dedupe_renews_only_expired_identity_and_has_one_concurrent_winner() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let now = PanelDb::now();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute("INSERT INTO probe_dedupe VALUES ('fixture','renew',?1,?1),('fixture','other',?1,?1)", [now-1]).unwrap();
        }
        assert!(
            db.claim_and_stage_codex_delivery(None, None, "fixture", "renew", 60, None)
                .unwrap()
                .1
        );
        assert!(
            !db.claim_and_stage_codex_delivery(None, None, "fixture", "renew", 60, None)
                .unwrap()
                .1
        );
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM probe_dedupe WHERE dedupe_key='other'",
                    [],
                    |r| r.get::<_, usize>(0)
                )
                .unwrap(),
            1
        );
        let threads = (0..8)
            .map(|_| {
                let db = db.clone();
                std::thread::spawn(move || {
                    db.claim_and_stage_codex_delivery(None, None, "fixture", "concurrent", 60, None)
                        .unwrap()
                        .1
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            threads
                .into_iter()
                .map(|thread| usize::from(thread.join().unwrap()))
                .sum::<usize>(),
            1
        );
    }

    #[test]
    fn probe_events_and_dedupe_persist_recent_runtime_state() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();

        let first_claim = db
            .claim_and_stage_codex_delivery(None, None, "reply_needed", "thread-a:turn-1", 60, None)
            .unwrap()
            .1;
        let duplicate_claim = db
            .claim_and_stage_codex_delivery(None, None, "reply_needed", "thread-a:turn-1", 60, None)
            .unwrap()
            .1;
        assert!(first_claim);
        assert!(!duplicate_claim);

        let event = db
            .record_probe_event(super::NewProbeEvent {
                kind: "reply-needed",
                thread_id: Some("thread-a"),
                title: Some("等待确认"),
                message: Some("等待用户选择"),
                dedupe_key: Some("thread-a:turn-1"),
                source: "hook-stop",
                payload: json!({"turn_id":"turn-1"}),
            })
            .unwrap();

        let events = db.list_probe_events(10).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, event.id);
        assert_eq!(events[0].kind, "reply-needed");
        assert_eq!(events[0].thread_id.as_deref(), Some("thread-a"));
        assert_eq!(events[0].payload["turn_id"], "turn-1");
    }

    #[test]
    fn maintain_probe_events_deletes_old_events_and_expired_dedupe_with_limit() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let now = PanelDb::now();
        {
            let conn = db.conn.lock().expect("db mutex");
            for index in 0..3 {
                conn.execute(
                    r#"
                    INSERT INTO probe_events(
                      id, kind, thread_id, title, message, dedupe_key, source, payload_json, created_at
                    )
                    VALUES(?1, 'hook-stop', 'thread-a', 'old', 'old', ?1, 'test', '{}', ?2)
                    "#,
                    rusqlite::params![format!("old-event-{index}"), now - 172_900],
                )
                .unwrap();
                conn.execute(
                    r#"
                    INSERT INTO probe_dedupe(namespace, dedupe_key, expires_at, created_at)
                    VALUES('probe_event', ?1, ?2, ?3)
                    "#,
                    rusqlite::params![format!("old-dedupe-{index}"), now - 1, now - 172_900],
                )
                .unwrap();
            }
            conn.execute(
                r#"
                INSERT INTO probe_events(
                  id, kind, thread_id, title, message, dedupe_key, source, payload_json, created_at
                )
                VALUES('fresh-event', 'hook-stop', 'thread-a', 'fresh', 'fresh', 'fresh-event', 'test', '{}', ?1)
                "#,
                rusqlite::params![now],
            )
            .unwrap();
            conn.execute(
                r#"
                INSERT INTO probe_dedupe(namespace, dedupe_key, expires_at, created_at)
                VALUES('probe_event', 'fresh-dedupe', ?1, ?2)
                "#,
                rusqlite::params![now + 300, now],
            )
            .unwrap();
        }

        let deleted = db.maintain_probe_events(1, 2).unwrap();
        assert_eq!(deleted, (2, 2));

        {
            let conn = db.conn.lock().unwrap();
            for table in ["probe_events", "probe_dedupe"] {
                let count: usize = conn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(count, 2);
            }
        }

        let deleted = db.maintain_probe_events(1, 10).unwrap();
        assert_eq!(deleted, (1, 1));
        {
            let conn = db.conn.lock().unwrap();
            for table in ["probe_events", "probe_dedupe"] {
                let count: usize = conn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(count, 1);
            }
        }
    }

    #[test]
    fn maintain_probe_events_prunes_expired_markers_deliveries_and_incidents_without_touching_pending_or_settings(
    ) {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let now = PanelDb::now();
        let old_secs = now - 10 * 86_400;
        let fresh_secs = now - 2 * 86_400;
        {
            let conn = db.conn.lock().expect("db mutex");
            for (k, ts) in [
                ("probe_passive_sent_marker:old", old_secs),
                ("probe_passive_sent_marker:fresh", fresh_secs),
                ("probe_async_question_delivery:old", old_secs),
                ("probe_async_question_delivery:fresh", fresh_secs),
                ("probe_feedback_delivery:old", old_secs),
                ("probe_completion_delivery:old", old_secs),
                ("probe_completion_delivery:fresh", fresh_secs),
                ("admin_api_key_sha256", old_secs),
            ] {
                conn.execute(
                    "INSERT OR REPLACE INTO settings(key, value, updated_at) VALUES(?1, '1', ?2)",
                    rusqlite::params![k, ts],
                )
                .unwrap();
            }
            for (ek, status, ms) in [
                ("term-old", "sent", old_secs * 1_000),
                ("term-fresh", "sent", fresh_secs * 1_000),
                ("pending-old", "pending", old_secs * 1_000),
            ] {
                conn.execute(
                    "INSERT INTO probe_notification_deliveries(event_key, channel, status, created_ms, updated_ms)
                     VALUES(?1, 'bark', ?2, ?3, ?3)",
                    rusqlite::params![ek, status, ms],
                )
                .unwrap();
            }
            for (ik, row_id, status, ts) in [
                ("inc-old-sent", 1_i64, "sent", old_secs),
                ("inc-fresh-sent", 2_i64, "sent", fresh_secs),
                ("inc-old-pending", 3_i64, "pending", old_secs),
            ] {
                conn.execute(
                    "INSERT INTO probe_error_incidents(
                        incident_key, source_ts, source_ts_nanos, source_row_id,
                        thread_id, turn_id, classification, error_sha256, error_summary,
                        bark_status, created_at, updated_at
                    ) VALUES(?1, 1, 0, ?2, 't1', 'u1', 'network', 'sha', 'err', ?3, ?4, ?4)",
                    rusqlite::params![ik, row_id, status, ts],
                )
                .unwrap();
            }
        }

        db.maintain_notification_history_if_due(7).unwrap();

        let conn = db.conn.lock().expect("db mutex");
        let has_setting = |k: &str| -> bool {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
                [k],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(!has_setting("probe_passive_sent_marker:old"));
        assert!(has_setting("probe_passive_sent_marker:fresh"));
        assert!(!has_setting("probe_async_question_delivery:old"));
        assert!(has_setting("probe_async_question_delivery:fresh"));
        assert!(!has_setting("probe_feedback_delivery:old"));
        assert!(!has_setting("probe_completion_delivery:old"));
        assert!(has_setting("probe_completion_delivery:fresh"));
        assert!(has_setting("admin_api_key_sha256"));

        let delivery_keys: Vec<String> = conn
            .prepare("SELECT event_key FROM probe_notification_deliveries ORDER BY event_key")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(delivery_keys, vec!["pending-old", "term-fresh"]);

        let incident_keys: Vec<String> = conn
            .prepare("SELECT incident_key FROM probe_error_incidents ORDER BY incident_key")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(incident_keys, vec!["inc-fresh-sent", "inc-old-pending"]);
    }

    #[test]
    fn active_unresolved_markers_survive_seven_day_prune_and_touch_throttles_daily() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let now = PanelDb::now();
        let ten_days_ago = now - 10 * 86_400;
        let two_hours_ago = now - 2 * 3_600;
        {
            let conn = db.conn.lock().expect("db mutex");
            for (k, ts) in [
                ("probe_async_question_delivery:active-top-n", ten_days_ago),
                ("probe_passive_sent_marker:active-top-n", ten_days_ago),
                ("probe_feedback_delivery:inactive-old", ten_days_ago),
                ("probe_feedback_delivery:recently-touched", two_hours_ago),
            ] {
                conn.execute(
                    "INSERT INTO settings(key, value, updated_at) VALUES(?1, '1', ?2)",
                    rusqlite::params![k, ts],
                )
                .unwrap();
            }
        }
        // Within 24h window: touch must NOT write.
        assert!(!db
            .touch_setting_if_older_than("probe_feedback_delivery:recently-touched", 86_400)
            .unwrap());
        // Even before touch, active unresolved marker registry protects >7d top-N markers from pruning.
        db.retain_active_unresolved_markers(
            "test",
            &[
                "probe_async_question_delivery:active-top-n".to_string(),
                "probe_passive_sent_marker:active-top-n".to_string(),
            ],
        )
        .unwrap();
        db.maintain_probe_events(7, 100).unwrap();
        assert!(db
            .get_setting("probe_async_question_delivery:active-top-n")
            .unwrap()
            .is_some());
        assert!(db
            .get_setting("probe_passive_sent_marker:active-top-n")
            .unwrap()
            .is_some());
        assert!(db
            .get_setting("probe_feedback_delivery:inactive-old")
            .unwrap()
            .is_none());

        // Older than 24h: touch refreshes updated_at once, and subsequent touch in same day is a no-op.
        assert!(db
            .touch_setting_if_older_than("probe_async_question_delivery:active-top-n", 86_400)
            .unwrap());
        assert!(!db
            .touch_setting_if_older_than("probe_async_question_delivery:active-top-n", 86_400)
            .unwrap());
    }

    #[test]
    fn maintain_notification_history_truncates_wal_file_on_disk() {
        let root =
            std::env::temp_dir().join(format!("agenthub-wal-trunc-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let db_path = root.join("panel.sqlite");
        let wal_path = root.join("panel.sqlite-wal");
        let db = PanelDb::open_with_secret_box(
            &db_path,
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let expired = PanelDb::now() - 10 * 86_400;
        let big_payload = serde_json::json!({"blob": "x".repeat(64 * 1024)});
        for i in 0..8 {
            let ev = db
                .record_probe_event(NewProbeEvent {
                    kind: "completion",
                    thread_id: Some("t-wal"),
                    title: Some("wal"),
                    message: Some("msg"),
                    dedupe_key: None,
                    source: "test",
                    payload: big_payload.clone(),
                })
                .unwrap();
            db.conn
                .lock()
                .expect("db mutex")
                .execute(
                    "UPDATE probe_events SET created_at = ?2 WHERE id = ?1",
                    rusqlite::params![ev.id, expired + i],
                )
                .unwrap();
        }
        let wal_before = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert!(wal_before > 0, "expected non-empty WAL before checkpoint");
        db.maintain_notification_history_if_due(7).unwrap();
        let wal_after = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert_eq!(
            wal_after, 0,
            "expected TRUNCATE checkpoint to shrink WAL to 0B"
        );
        drop(db);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn maintain_probe_events_prunes_old_terminal_jobs_beyond_200_and_only_explicit_delete_prunes_stream_cursors(
    ) {
        use crate::native_probe::NativeProvider;
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let now = PanelDb::now();
        let old_ts = now - 15 * 86_400;

        {
            let conn = db.conn.lock().expect("db mutex");
            // Insert 205 old terminal jobs + 1 old running job
            for idx in 0..205_i64 {
                conn.execute(
                    "INSERT INTO jobs(id, kind, status, title, started_at, finished_at, output)
                     VALUES(?1, 'probe', 'succeeded', 'job', ?2, ?2, ?3)",
                    rusqlite::params![
                        format!("job-{idx:03}"),
                        old_ts + idx,
                        format!("full-output-{idx:03}")
                    ],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO jobs(id, kind, status, title, started_at, output)
                 VALUES('job-running-old', 'probe', 'running', 'running', ?1, 'live-output')",
                rusqlite::params![old_ts - 100],
            )
            .unwrap();

            // Insert old native_probe_streams cursors for two sessions
            for sk in ["proj/keep-alive", "proj/explicit-delete"] {
                conn.execute(
                    "INSERT INTO native_probe_streams(provider, session_key, identity, cursor, updated_at)
                     VALUES('claude_code', ?1, 'id-1', 42, ?2)",
                    rusqlite::params![sk, old_ts - 86_400 * 90],
                )
                .unwrap();
            }
        }

        // Maintenance prunes only the 5 oldest terminal jobs beyond the latest 200 (200 + 1 running = 201 left),
        // preserves full job output on retained jobs, and NEVER deletes native_probe_streams cursors by age!
        db.maintain_notification_history_if_due(7).unwrap();
        {
            let conn = db.conn.lock().expect("db mutex");
            let remaining_jobs: i64 = conn
                .query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))
                .unwrap();
            assert_eq!(remaining_jobs, 201);
            let retained_out: String = conn
                .query_row("SELECT output FROM jobs WHERE id='job-204'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(retained_out, "full-output-204");
            let running_still_present: i64 = conn
                .query_row(
                    "SELECT count(*) FROM jobs WHERE id='job-running-old'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(running_still_present, 1);

            let cursors_after_maint: i64 = conn
                .query_row(
                    "SELECT count(*) FROM native_probe_streams WHERE provider='claude_code'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                cursors_after_maint, 2,
                "periodic maintenance must NEVER delete native_probe_streams cursors by age"
            );
        }

        let pruned = db
            .delete_native_probe_stream_cursors(
                NativeProvider::Claude,
                &["proj/explicit-delete".to_string()],
            )
            .unwrap();
        assert_eq!(pruned, 1);
        let surviving: Vec<String> = db
            .conn
            .lock()
            .expect("db mutex")
            .prepare("SELECT session_key FROM native_probe_streams")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(surviving, vec!["proj/keep-alive".to_string()]);

        // DSH stores `{project}/{id}` in native_probe_streams while delete/cleanup supplies bare `{id}`.
        {
            let conn = db.conn.lock().expect("db mutex");
            for sk in [
                "proj-a/11111111-1111-4111-8111-111111111111",
                "proj-b/22222222-2222-4222-8222-222222222222",
            ] {
                conn.execute(
                    "INSERT INTO native_probe_streams(provider, session_key, identity, cursor, updated_at)
                     VALUES('dsh', ?1, 'id-dsh', 19, ?2)",
                    rusqlite::params![sk, old_ts],
                )
                .unwrap();
            }
        }
        let dsh_pruned = db
            .delete_native_probe_stream_cursors(
                NativeProvider::Dsh,
                &["11111111-1111-4111-8111-111111111111".to_string()],
            )
            .unwrap();
        assert_eq!(dsh_pruned, 1);
        let dsh_surviving: Vec<String> = db
            .conn
            .lock()
            .expect("db mutex")
            .prepare("SELECT session_key FROM native_probe_streams WHERE provider='dsh'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            dsh_surviving,
            vec!["proj-b/22222222-2222-4222-8222-222222222222".to_string()]
        );
    }
}
