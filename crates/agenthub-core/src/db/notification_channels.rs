//! Durable channel claims. Payloads needed for bounded retry are encrypted at rest.
use super::PanelDb;
use crate::config::Config;
use crate::native_probe::BACKGROUND_HOLD_CAP_MS;
use aes_gcm::aead::{rand_core::RngCore, OsRng};
use anyhow::Result;
use jiff::Timestamp;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use uuid::Uuid;

pub struct NotificationDelivery {
    pub event_key: String,
    pub payload: Value,
}

/// A lease fences acknowledgements from expired or competing senders.
#[derive(Debug, Clone)]
pub struct NotificationLease {
    pub event_key: String,
    pub owner: String,
    pub chunk_index: usize,
    pub chunk_count: usize,
    pub chunk_attempts: usize,
    pub attempts: usize,
    pub deadline_ms: i64,
    pub uncertain: bool,
}

/// A Codex delivery to queue together with its dedupe claims.
pub struct CodexStage<'a> {
    pub key: &'a str,
    pub event_ms: i64,
    pub payload: &'a Value,
    /// Its turn left background work running; see
    /// [`PanelDb::held_notification_deliveries`].
    pub held: bool,
}

/// The claim on one finished Codex turn. Its Stop hook and the monitor that
/// makes up for a missed one can read different bodies, so their dedupe keys
/// alone would let both report it.
pub struct CodexTurnClaim {
    pub key: String,
    pub monitor: bool,
}

/// Settings key of the time from which the completion monitor reports turns.
pub const CODEX_COMPLETION_BASELINE: &str = "probe_completion_baseline";

/// How long after its first real send a delivery may still be retried.
pub const NOTIFICATION_LIFETIME_MS: i64 = 7_200_000;
/// How long a delivery waits for its source to become ready, from its staging
/// or from the release of its hold.
pub const NOTIFICATION_SOURCE_WAIT_MS: i64 = 600_000;
/// Just under two seconds, so a loop that wakes every two finds a waiting
/// source due on each round.
const SOURCE_RECHECK_MS: i64 = 1_800;
/// How long past its cap a held delivery may still be released. The monitor
/// reviews held deliveries at least once per poll interval (one hour at
/// most), so an older one was left by a service that had stopped.
const HELD_REVIEW_GRACE_MS: i64 = 3_600_000;
const LEASE_MS: i64 = 30_000;

pub fn notification_retry_delay_ms(attempt: usize) -> i64 {
    let base = match attempt {
        0 | 1 => 15_000,
        2 => 60_000,
        3 => 120_000,
        4 => 300_000,
        _ => 600_000,
    };
    let spread = base * 40 / 100 + 1;
    base * 80 / 100 + i64::from(OsRng.next_u32()) % spread
}

#[allow(clippy::too_many_arguments)]
fn insert_delivery(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    event_ms: i64,
    payload: &Value,
    ciphertext: Vec<u8>,
    nonce: Vec<u8>,
    now: i64,
    held: bool,
) -> Result<bool> {
    let eligible = tx
        .query_row(
            "SELECT enabled=1 AND ?1>=activated_ms FROM probe_notification_channels WHERE channel='bark'",
            [event_ms],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    if !eligible {
        return Ok(false);
    }
    let chunks = payload["chunks"].as_array().map_or(1, Vec::len).max(1);
    // While held, `next_ms` is the cap; the retry columns stay untouched.
    let (status, next_ms, outcome) = if held {
        (
            "held",
            event_ms.saturating_add(BACKGROUND_HOLD_CAP_MS),
            Some(
                json!({"sent":false,"skipped":false,"status":"held","reason":"background_work_running"})
                    .to_string(),
            ),
        )
    } else {
        ("pending", 0, None)
    };
    Ok(tx
        .prepare_cached(
            "INSERT OR IGNORE INTO probe_notification_deliveries(event_key,channel,ciphertext,nonce,status,created_ms,updated_ms,queue_version,chunk_count,next_ms,outcome_json)
         VALUES(?1,'bark',?2,?3,?4,?5,?5,1,?6,?7,?8)",
        )?
        .execute(params![
            key, ciphertext, nonce, status, now, chunks, next_ms, outcome
        ])?
        > 0)
}

fn settle_held(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    reason: Option<&str>,
    now: i64,
) -> Result<bool> {
    let released = reason.is_none();
    let changed = tx.execute(
        "UPDATE probe_notification_deliveries SET status=CASE WHEN ?2 THEN 'pending' ELSE 'skipped' END,
            next_ms=?3,updated_ms=?3,ciphertext=CASE WHEN ?2 THEN ciphertext END,nonce=CASE WHEN ?2 THEN nonce END,
            outcome_json=?4
         WHERE event_key=?1 AND channel='bark' AND status='held'",
        params![
            key,
            released,
            now,
            // The source gets its whole wait after the hold.
            json!({"sent":false,"skipped":!released,"status":if released {"waiting_retry"} else {"skipped"},"reason":reason,"next_retry_ms":released.then_some(now),"source_since_ms":released.then_some(now)})
                .to_string()
        ],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    publish_outcome(tx, key, now)?;
    Ok(true)
}

/// A sender's report with the delivery's progress in place of the sender's
/// private hints; `next_ms` is set while the delivery stays queued.
fn progress_outcome(
    report: &Value,
    status: &str,
    (attempts, requests): (usize, usize),
    (confirmed, chunks): (usize, usize),
    next_ms: Option<i64>,
) -> Value {
    let mut value = report.clone();
    value["status"] = json!(if status == "pending" {
        "waiting_retry"
    } else {
        status
    });
    value["sent"] = json!(status == "sent");
    value["attempts"] = json!(attempts);
    value["request_count"] = json!(requests);
    value["chunk_count"] = json!(chunks);
    value["confirmed_chunks"] = json!(confirmed);
    value["next_retry_ms"] = json!(next_ms);
    if let Some(obj) = value.as_object_mut() {
        obj.remove("retryable");
        obj.remove("retry_after_ms");
        obj.remove("uncertain");
    }
    value
}

/// Takes back a claim that ended before its request was sent. It does not
/// count, and the lifetime still starts with the first real send.
fn return_unsent(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    report: &Value,
    now: i64,
) -> Result<Value> {
    let (attempts, requests, confirmed, chunks, created_ms, since_ms) = tx
        .prepare_cached(
            "SELECT chunk_attempts-1,attempts-1,chunk_index,chunk_count,created_ms,
             json_extract(outcome_json,'$.source_since_ms')
             FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'",
        )?
        .query_row([key], |r| {
            Ok((
                r.get::<_, usize>(0)?,
                r.get::<_, usize>(1)?,
                r.get::<_, usize>(2)?,
                r.get::<_, usize>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ))
        })?;
    let next = now + SOURCE_RECHECK_MS;
    let mut value = progress_outcome(
        report,
        "pending",
        (attempts, requests),
        (confirmed, chunks),
        Some(next),
    );
    value["error_category"] = json!("source_pending");
    // A source that was ready for an earlier send only starts waiting now.
    value["source_since_ms"] =
        json!(since_ms.unwrap_or(if requests == 0 { created_ms } else { now }));
    tx.prepare_cached(
        "UPDATE probe_notification_deliveries SET status='pending',chunk_attempts=?2,attempts=?3,
            first_attempt_ms=CASE WHEN ?3>0 THEN first_attempt_ms END,next_ms=?4,updated_ms=?5,outcome_json=?6,
            lease_owner=NULL,lease_until_ms=0
         WHERE event_key=?1 AND channel='bark'",
    )?
    .execute(params![
        key,
        attempts,
        requests,
        next,
        now,
        value.to_string()
    ])?;
    publish_outcome(tx, key, now)?;
    Ok(value)
}

fn publish_outcome(tx: &rusqlite::Transaction<'_>, key: &str, now: i64) -> Result<()> {
    let (status, outcome): (String, String) = tx
        .prepare_cached(
            "SELECT status,outcome_json FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'",
        )?
        .query_row([key], |row| Ok((row.get(0)?, row.get(1)?)))?;
    tx.prepare_cached(
        "UPDATE probe_events SET payload_json=json_set(payload_json,
            '$.bark',json(?2),'$.bark_status',json_extract(?2,'$.status'))
         WHERE json_valid(payload_json) AND json_extract(payload_json,'$.notification_event_key')=?1",
    )?
    .execute(params![key, outcome])?;
    // Initial native delivery owns creation of its visible event. Its completion reads this ledger.
    if let Some(native_key) = key.strip_prefix("native:") {
        tx.prepare_cached(
            "UPDATE native_probe_deliveries SET status=?2,updated_at=?3,ciphertext=NULL,nonce=NULL
             WHERE event_key=?1 AND status!='delivering'",
        )?
        .execute(params![
            native_key,
            if matches!(status.as_str(), "pending" | "delivering" | "held") {
                "queued"
            } else {
                &status
            },
            now / 1000
        ])?;
    }
    tx.prepare_cached(
        "UPDATE probe_error_incidents SET bark_status=json_extract(?2,'$.status'),updated_at=?3
         WHERE event_id IN (SELECT id FROM probe_events
            WHERE json_valid(payload_json) AND json_extract(payload_json,'$.notification_event_key')=?1)",
    )?
    .execute(params![key, outcome, now / 1000])?;
    Ok(())
}

pub(super) const SCHEMA: &str = "
CREATE TABLE probe_notification_channels (
 channel TEXT PRIMARY KEY, enabled INTEGER NOT NULL, activated_ms INTEGER NOT NULL
);
CREATE TABLE probe_notification_deliveries (
 event_key TEXT NOT NULL, channel TEXT NOT NULL,
 ciphertext BLOB, nonce BLOB, status TEXT NOT NULL, outcome_json TEXT,
 attempts INTEGER NOT NULL DEFAULT 0, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
 next_ms INTEGER NOT NULL DEFAULT 0, queue_version INTEGER NOT NULL DEFAULT 0,
 chunk_index INTEGER NOT NULL DEFAULT 0, chunk_count INTEGER NOT NULL DEFAULT 1,
 chunk_attempts INTEGER NOT NULL DEFAULT 0, chunk_uncertain INTEGER NOT NULL DEFAULT 0,
 first_attempt_ms INTEGER, lease_owner TEXT, lease_until_ms INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(event_key, channel)
);
CREATE INDEX idx_probe_notification_pending ON probe_notification_deliveries(status,next_ms);
";

impl PanelDb {
    pub fn sync_notification_channels_from_config(
        &self,
        load_config: &(dyn Fn() -> Result<Config> + Sync),
    ) -> Result<Config> {
        {
            let conn = self.conn.lock().expect("db mutex");
            let config = load_config()?;
            if Self::notification_channels_already_synced(&conn, &config)? {
                return Ok(config);
            }
        }
        self.with_transaction(|tx| {
            let config = load_config()?;
            let now = Timestamp::now().as_millisecond();
            self.sync_notification_channels_in_transaction(tx, &config, now)?;
            Self::sync_question_baselines(tx, &config, now)?;
            Self::sync_completion_baseline(tx, &config, now)?;
            Ok(config)
        })
    }

    fn notification_channels_already_synced(
        conn: &rusqlite::Connection,
        config: &Config,
    ) -> Result<bool> {
        let questions_enabled = config.probe.codex_questions_enabled();
        let mut settings_stmt = conn.prepare_cached("SELECT value FROM settings WHERE key=?1")?;
        for (key, wanted) in [
            ("probe_feedback_baseline", questions_enabled),
            ("probe_async_question_baseline", questions_enabled),
            (
                CODEX_COMPLETION_BASELINE,
                config.probe.codex_completions_enabled(),
            ),
        ] {
            let raw: Option<String> = settings_stmt.query_row([key], |r| r.get(0)).optional()?;
            let ok = raw
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                .is_some_and(|v| v["enabled"].as_bool() == Some(wanted) && v["since_ms"].is_i64());
            if !ok {
                return Ok(false);
            }
        }
        let mut chan_stmt = conn.prepare_cached(
            "SELECT enabled FROM probe_notification_channels WHERE channel='bark'",
        )?;
        let enabled = config.probe.notifications.enabled;
        let db_enabled: Option<bool> = chan_stmt.query_row([], |r| r.get(0)).optional()?;
        if db_enabled != Some(enabled) {
            return Ok(false);
        }
        if !enabled || !config.probe.enabled || !config.probe.error_monitor.enabled {
            let mut skip_stmt = conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM probe_notification_deliveries WHERE channel='bark' AND status IN ('pending','delivering','held') AND (?1=0 OR (?2=0 AND event_key NOT LIKE 'test:%') OR (?3=0 AND EXISTS(SELECT 1 FROM probe_events AS event JOIN probe_error_incidents AS incident ON incident.event_id=event.id WHERE json_valid(event.payload_json) AND json_extract(event.payload_json,'$.notification_event_key')=probe_notification_deliveries.event_key))))",
            )?;
            return Ok(!skip_stmt.query_row(
                params![
                    enabled,
                    config.probe.enabled,
                    config.probe.error_monitor.enabled
                ],
                |r| r.get::<_, bool>(0),
            )?);
        }
        Ok(true)
    }

    pub(crate) fn sync_notification_channels_in_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
        config: &Config,
        now: i64,
    ) -> Result<()> {
        let enabled = config.probe.notifications.enabled;
        let prior = tx
            .query_row(
                "SELECT enabled,activated_ms FROM probe_notification_channels WHERE channel='bark'",
                [],
                |r| Ok((r.get::<_, bool>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        let activated = match prior {
            Some((false, _)) if enabled => now,
            Some((_, activated)) => activated,
            None => 0, // Preserve the existing Bark baseline.
        };
        tx.execute("INSERT INTO probe_notification_channels(channel,enabled,activated_ms) VALUES('bark',?1,?2) ON CONFLICT(channel) DO UPDATE SET enabled=excluded.enabled,activated_ms=excluded.activated_ms WHERE enabled!=excluded.enabled OR activated_ms!=excluded.activated_ms", params![enabled,activated])?;
        if !enabled || !config.probe.enabled || !config.probe.error_monitor.enabled {
            let keys = tx.prepare("UPDATE probe_notification_deliveries SET status='skipped',ciphertext=NULL,nonce=NULL,lease_owner=NULL,lease_until_ms=0,updated_ms=?1,
                outcome_json=json_set(coalesce(outcome_json,'{}'),'$.sent',json('false'),'$.skipped',json('true'),'$.status','skipped','$.reason','notifications_disabled','$.next_retry_ms',NULL)
                WHERE channel='bark' AND status IN ('pending','delivering','held') AND (?2=0 OR (?3=0 AND event_key NOT LIKE 'test:%') OR (?4=0 AND EXISTS(SELECT 1 FROM probe_events AS event JOIN probe_error_incidents AS incident ON incident.event_id=event.id WHERE json_valid(event.payload_json) AND json_extract(event.payload_json,'$.notification_event_key')=probe_notification_deliveries.event_key))) RETURNING event_key")?
                .query_map(params![now,enabled,config.probe.enabled,config.probe.error_monitor.enabled], |row| row.get::<_,String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for key in keys {
                publish_outcome(tx, &key, now)?;
            }
        }
        Ok(())
    }

    pub fn stage_notification_delivery(
        &self,
        key: &str,
        event_ms: i64,
        payload: &Value,
    ) -> Result<bool> {
        self.stage_notification_delivery_with_aliases(key, event_ms, payload, &[], false)
    }

    /// Queues a delivery unless its key or an alias is already claimed. A
    /// `held` delivery waits for the background work its turn left running;
    /// see [`Self::held_notification_deliveries`].
    pub fn stage_notification_delivery_with_aliases(
        &self,
        key: &str,
        event_ms: i64,
        payload: &Value,
        aliases: &[String],
        held: bool,
    ) -> Result<bool> {
        let (ciphertext, nonce) = self.encrypt_notification(key, payload)?;
        let mut conn = self.conn.lock().expect("db mutex");
        let now = Timestamp::now().as_millisecond();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for alias in aliases.iter().filter(|alias| alias.as_str() != key) {
            let exists: bool = tx
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM probe_notification_deliveries WHERE channel='bark' AND event_key=?1)")?
                .query_row([alias], |r| r.get(0))?;
            if exists {
                return Ok(false);
            }
            if let Some(native) = alias.strip_prefix("native:") {
                let exists: bool = tx
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM native_probe_deliveries WHERE event_key=?1)",
                    )?
                    .query_row([native], |r| r.get(0))?;
                if exists {
                    return Ok(false);
                }
            }
        }
        let staged = insert_delivery(&tx, key, event_ms, payload, ciphertext, nonce, now, held)?;
        tx.commit()?;
        Ok(staged)
    }

    fn encrypt_notification(&self, key: &str, payload: &Value) -> Result<(Vec<u8>, Vec<u8>)> {
        self.crypto.encrypt(
            &["notification", "bark", key],
            &serde_json::to_vec(payload)?,
        )
    }

    fn decrypt_notification(&self, key: &str, ciphertext: &[u8], nonce: &[u8]) -> Result<Value> {
        let plain = self
            .crypto
            .decrypt(&["notification", "bark", key], ciphertext, nonce)?;
        Ok(serde_json::from_slice(&plain)?)
    }

    pub fn claim_and_stage_codex_delivery(
        &self,
        feedback_key: Option<&str>,
        turn: Option<&CodexTurnClaim>,
        dedupe_namespace: &str,
        dedupe_key: &str,
        ttl_seconds: i64,
        stage: Option<CodexStage<'_>>,
    ) -> Result<(bool, bool, bool)> {
        let stage = stage
            .map(|stage| -> Result<_> {
                let (ciphertext, nonce) = self.encrypt_notification(stage.key, stage.payload)?;
                Ok((stage, ciphertext, nonce))
            })
            .transpose()?;
        let mut conn = self.conn.lock().expect("db mutex");
        let now_sec = Self::now();
        let now_ms = Timestamp::now().as_millisecond();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let feedback_claimed = match feedback_key {
            Some(fkey) => {
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO settings(key,value,updated_at) VALUES(?1,'delivering',?2)",
                    params![fkey, now_sec],
                )? == 1;
                if !inserted {
                    let _ = tx.execute(
                        "UPDATE settings SET updated_at = ?2 WHERE key = ?1 AND updated_at <= ?3",
                        params![fkey, now_sec, now_sec - 86_400],
                    );
                }
                inserted
            }
            None => true,
        };
        let turn_claimed = match turn {
            // A turn another Stop hook kept going stops again, and only the
            // dedupe key tells those reports apart. The monitor shares a turn
            // with nobody.
            Some(turn) => {
                tx.execute(
                    "INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3)
                     ON CONFLICT(key) DO UPDATE SET updated_at=excluded.updated_at
                     WHERE settings.value='hook' AND excluded.value='hook'",
                    params![
                        turn.key,
                        if turn.monitor { "monitor" } else { "hook" },
                        now_sec
                    ],
                )? > 0
            }
            None => true,
        };
        let dedupe_claimed = turn_claimed
            && tx.execute(
                r#"
            INSERT INTO probe_dedupe(namespace, dedupe_key, expires_at, created_at)
            VALUES(?1, ?2, ?3, ?4)
            ON CONFLICT(namespace, dedupe_key) DO UPDATE
            SET expires_at = excluded.expires_at, created_at = excluded.created_at
            WHERE probe_dedupe.expires_at <= excluded.created_at
            "#,
                params![
                    dedupe_namespace,
                    dedupe_key,
                    now_sec + ttl_seconds.max(1),
                    now_sec
                ],
            )? > 0;
        let mut staged = false;
        if feedback_claimed && dedupe_claimed {
            if let Some((stage, ciphertext, nonce)) = stage {
                staged = insert_delivery(
                    &tx,
                    stage.key,
                    stage.event_ms,
                    stage.payload,
                    ciphertext,
                    nonce,
                    now_ms,
                    stage.held,
                )?;
            }
        }
        tx.commit()?;
        Ok((feedback_claimed, dedupe_claimed, staged))
    }

    pub fn notification_instance_id(&self) -> Result<String> {
        let conn = self.conn.lock().expect("db mutex");
        conn.prepare_cached("INSERT OR IGNORE INTO settings(key,value,updated_at) VALUES('notification_instance_id',?1,unixepoch())")?
            .execute([Uuid::new_v4().to_string()])?;
        let mut read =
            conn.prepare_cached("SELECT value FROM settings WHERE key='notification_instance_id'")?;
        Ok(read.query_row([], |r| r.get(0))?)
    }

    pub fn notification_delivery_outcome(&self, key: &str) -> Result<Option<Value>> {
        let value: Option<String> = self.conn.lock().expect("db mutex").query_row(
            "SELECT outcome_json FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'",
            [key], |r| r.get(0)).optional()?.flatten();
        value
            .map(|v| serde_json::from_str(&v).map_err(Into::into))
            .transpose()
    }

    /// Takes a due delivery. The claim counts as an attempt unless
    /// [`Self::defer_notification_delivery`] returns it, or it is interrupted
    /// before [`Self::begin_notification_send`]; until then it is `checking`.
    pub fn claim_notification_delivery(&self, key: &str) -> Result<Option<NotificationLease>> {
        let owner = Uuid::new_v4().to_string();
        let mut conn = self.conn.lock().expect("db mutex");
        let now = Timestamp::now().as_millisecond();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.prepare_cached("UPDATE probe_notification_deliveries SET status='delivering',attempts=attempts+1,chunk_attempts=chunk_attempts+1,
            first_attempt_ms=coalesce(first_attempt_ms,?2),lease_owner=?3,lease_until_ms=?2+?4,updated_ms=?2
            WHERE event_key=?1 AND channel='bark' AND status='pending' AND queue_version=1 AND next_ms<=?2
            AND ciphertext IS NOT NULL AND (first_attempt_ms IS NULL OR first_attempt_ms+?5>?2)")?
            .execute(params![key,now,owner,LEASE_MS,NOTIFICATION_LIFETIME_MS])?;
        if changed == 0 {
            return Ok(None);
        }
        let lease = tx.prepare_cached("SELECT chunk_index,chunk_count,chunk_attempts,attempts,first_attempt_ms,chunk_uncertain FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'")?
            .query_row([key], |r| Ok(NotificationLease {event_key:key.into(),owner,chunk_index:r.get(0)?,chunk_count:r.get(1)?,chunk_attempts:r.get(2)?,attempts:r.get(3)?,deadline_ms:r.get::<_,i64>(4)?+NOTIFICATION_LIFETIME_MS,uncertain:r.get(5)?}))?;
        tx.prepare_cached("UPDATE probe_notification_deliveries SET outcome_json=json_set(coalesce(outcome_json,'{}'),
            '$.sent',json('false'),'$.skipped',json('false'),'$.status','retrying',
            '$.attempts',chunk_attempts,'$.request_count',attempts,'$.chunk_count',chunk_count,
            '$.confirmed_chunks',chunk_index,'$.next_retry_ms',NULL,'$.checking',json('true'))
            WHERE event_key=?1 AND channel='bark'")?
            .execute([key])?;
        publish_outcome(&tx, key, now)?;
        tx.commit()?;
        Ok(Some(lease))
    }

    /// Replaces the payload of a delivery this sender has claimed.
    pub fn update_notification_payload(
        &self,
        lease: &NotificationLease,
        payload: &Value,
    ) -> Result<()> {
        let (ciphertext, nonce) = self.encrypt_notification(&lease.event_key, payload)?;
        let conn = self.conn.lock().expect("db mutex");
        conn.execute(
            "UPDATE probe_notification_deliveries SET ciphertext=?3,nonce=?4
             WHERE event_key=?1 AND channel='bark' AND status='delivering' AND lease_owner=?2",
            params![lease.event_key, lease.owner, ciphertext, nonce],
        )?;
        Ok(())
    }

    /// Puts back a claim whose source is not ready, to be checked again in
    /// about two seconds; see [`NOTIFICATION_SOURCE_WAIT_MS`].
    pub fn defer_notification_delivery(
        &self,
        lease: &NotificationLease,
        report: &Value,
    ) -> Result<Option<Value>> {
        self.with_transaction(|tx| {
            let now = Timestamp::now().as_millisecond();
            let owned: bool = tx
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'
                     AND status='delivering' AND lease_owner=?2 AND lease_until_ms>?3)",
                )?
                .query_row(params![lease.event_key, lease.owner, now], |r| r.get(0))?;
            owned
                .then(|| return_unsent(tx, &lease.event_key, report, now))
                .transpose()
        })
    }

    /// Marks a claim as sending: from here on an interruption may have reached
    /// Bark. Rechecks ownership after source validation and returns the time
    /// left before the nearer of both deadlines.
    pub fn begin_notification_send(&self, lease: &NotificationLease) -> Result<Option<i64>> {
        self.with_transaction(|tx| {
            let now = Timestamp::now().as_millisecond();
            Ok(tx
                .prepare_cached(
                    "UPDATE probe_notification_deliveries SET outcome_json=json_remove(outcome_json,'$.checking')
                     WHERE event_key=?1 AND channel='bark' AND status='delivering' AND lease_owner=?2
                     AND lease_until_ms>?3 AND first_attempt_ms+?4>?3 AND ciphertext IS NOT NULL
                     AND EXISTS(SELECT 1 FROM probe_notification_channels WHERE channel='bark' AND enabled=1)
                     RETURNING min(lease_until_ms,first_attempt_ms+?4)-?3",
                )?
                .query_row(
                    params![lease.event_key, lease.owner, now, NOTIFICATION_LIFETIME_MS],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }

    /// Acknowledges exactly one chunk, only while this sender still owns the lease.
    pub fn finish_notification_delivery(
        &self,
        lease: &NotificationLease,
        outcome: &Value,
    ) -> Result<Option<Value>> {
        let mut conn = self.conn.lock().expect("db mutex");
        let now = Timestamp::now().as_millisecond();
        let sent = outcome["sent"].as_bool() == Some(true);
        let skipped = outcome["skipped"].as_bool() == Some(true);
        let confirmed = lease.chunk_index + usize::from(sent);
        let uncertain = !sent && (lease.uncertain || outcome["uncertain"].as_bool() == Some(true));
        let delay = outcome["retry_after_ms"]
            .as_i64()
            .unwrap_or(0)
            .max(notification_retry_delay_ms(lease.chunk_attempts));
        let retry = !sent
            && !skipped
            && outcome["retryable"].as_bool() == Some(true)
            && now.saturating_add(delay) < lease.deadline_ms;
        let more = sent && confirmed < lease.chunk_count && now < lease.deadline_ms;
        let status = if sent && confirmed == lease.chunk_count {
            "sent"
        } else if skipped {
            "skipped"
        } else if retry || more {
            "pending"
        } else if uncertain {
            "unknown"
        } else {
            "failed"
        };
        let next = if retry {
            now.saturating_add(delay)
        } else {
            now
        };
        let mut value = progress_outcome(
            outcome,
            status,
            (lease.chunk_attempts, lease.attempts),
            (confirmed, lease.chunk_count),
            (status == "pending").then_some(next),
        );
        if sent && status == "failed" {
            value["reason"] = json!("retry_deadline_exceeded");
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.prepare_cached("UPDATE probe_notification_deliveries SET status=?3,outcome_json=?4,updated_ms=?5,next_ms=?6,chunk_index=?7,
            chunk_attempts=CASE WHEN ?8 THEN 0 ELSE chunk_attempts END,chunk_uncertain=?9,lease_owner=NULL,lease_until_ms=0,
            ciphertext=CASE WHEN ?3='pending' THEN ciphertext ELSE NULL END,nonce=CASE WHEN ?3='pending' THEN nonce ELSE NULL END
            WHERE event_key=?1 AND channel='bark' AND status='delivering' AND lease_owner=?2 AND lease_until_ms>?5")?
            .execute(params![lease.event_key,lease.owner,status,value.to_string(),now,next,confirmed,sent,uncertain])?;
        if changed == 0 {
            return Ok(None);
        }
        publish_outcome(&tx, &lease.event_key, now)?;
        tx.commit()?;
        Ok(Some(value))
    }

    pub fn due_notification_deliveries(&self, limit: usize) -> Result<Vec<NotificationDelivery>> {
        let cap = limit.min(10);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let now = {
            let mut conn = self.conn.lock().expect("db mutex");
            let now = Timestamp::now().as_millisecond();
            // A source wait that ran out is due as well.
            let has_work: bool = {
                let mut pre = conn.prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM probe_notification_deliveries WHERE queue_version=1 AND ((status='delivering' AND lease_until_ms<=?1) OR (status='pending' AND first_attempt_ms+?2<=?1) OR (channel='bark' AND status='pending' AND next_ms<=?1 AND ciphertext IS NOT NULL)))",
                )?;
                pre.query_row(params![now, NOTIFICATION_LIFETIME_MS], |r| r.get(0))?
            };
            if !has_work {
                *self.delivery_scan_cursor.lock().expect("cursor mutex") = None;
                return Ok(Vec::new());
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut changed_keys = Vec::new();
            let interrupted: Vec<(String, usize, i64, bool)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT event_key,chunk_attempts,first_attempt_ms,json_extract(outcome_json,'$.checking') IS 1 FROM probe_notification_deliveries WHERE queue_version=1 AND status='delivering' AND lease_until_ms<=?1",
                )?;
                let rows = stmt
                    .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            for (key, attempt, first, checking) in interrupted {
                if checking {
                    return_unsent(
                        &tx,
                        &key,
                        &json!({"sent":false,"skipped":false,"reason":"source_check_interrupted"}),
                        now,
                    )?;
                    continue;
                }
                // The request may have reached Bark. Recover only its unconfirmed chunk.
                let next = now + notification_retry_delay_ms(attempt);
                let retry = next < first + NOTIFICATION_LIFETIME_MS;
                tx.prepare_cached("UPDATE probe_notification_deliveries SET status=?2,lease_owner=NULL,lease_until_ms=0,next_ms=?3,chunk_uncertain=1,
                    outcome_json=json_set(?4,'$.request_count',attempts,'$.chunk_count',chunk_count,'$.confirmed_chunks',chunk_index),
                    updated_ms=?6,ciphertext=CASE WHEN ?5 THEN ciphertext ELSE NULL END,nonce=CASE WHEN ?5 THEN nonce ELSE NULL END
                    WHERE event_key=?1 AND channel='bark'")?
                    .execute(params![key,if retry {"pending"} else {"unknown"},next,
                    json!({"sent":false,"skipped":false,"status":if retry {"waiting_retry"}else{"unknown"},"reason":"delivery_interrupted_outcome_unknown","error_category":"network","attempts":attempt,"next_retry_ms":if retry {Some(next)}else{None}}).to_string(),retry,now])?;
                changed_keys.push(key);
            }
            changed_keys.extend(tx.prepare_cached("UPDATE probe_notification_deliveries SET status=CASE WHEN chunk_uncertain=1 THEN 'unknown' ELSE 'failed' END,ciphertext=NULL,nonce=NULL,lease_owner=NULL,lease_until_ms=0,updated_ms=?1,
                outcome_json=json_set(coalesce(outcome_json,'{}'),'$.sent',json('false'),'$.status',CASE WHEN chunk_uncertain=1 THEN 'unknown' ELSE 'failed' END,
                    '$.reason',CASE WHEN first_attempt_ms+?2<=?1 THEN 'retry_deadline_exceeded' ELSE json_extract(outcome_json,'$.reason') END,'$.next_retry_ms',NULL)
                WHERE queue_version=1 AND status='pending' AND (first_attempt_ms+?2<=?1
                    OR (json_extract(outcome_json,'$.error_category')='source_pending' AND json_extract(outcome_json,'$.source_since_ms')+?3<=?1)) RETURNING event_key")?
                .query_map(params![now,NOTIFICATION_LIFETIME_MS,NOTIFICATION_SOURCE_WAIT_MS], |row| row.get::<_,String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?);
            for key in changed_keys {
                publish_outcome(&tx, &key, now)?;
            }
            tx.commit()?;
            now
        };

        // Page past unreadable rows in memory without mutating ciphertext so a temporary
        // wrong SecretBox key preserves pending payloads while valid rows past LIMIT 10
        // or past the 1,000-row per-tick scan cap are never starved behind corrupted entries.
        let mut valid = Vec::with_capacity(cap);
        let mut first_err: Option<anyhow::Error> = None;
        let start_cursor = self
            .delivery_scan_cursor
            .lock()
            .expect("cursor mutex")
            .clone();
        let mut cursor = start_cursor.clone();
        let mut wrapped = start_cursor.is_none();
        let mut scanned = 0usize;
        while valid.len() < cap && scanned < 1_000 {
            let batch_limit = (1_000 - scanned).min(cap.max(64));
            let rows = {
                let conn = self.conn.lock().expect("db mutex");
                let (after_ms, after_key) = cursor.as_ref().map(|(ms, key)| (*ms, key)).unzip();
                let (stop_ms, stop_key) = start_cursor
                    .as_ref()
                    .filter(|_| wrapped)
                    .map(|(ms, key)| (*ms, key))
                    .unzip();
                let mut stmt = conn.prepare_cached(
                    "SELECT created_ms,event_key,ciphertext,nonce FROM probe_notification_deliveries
                     WHERE channel='bark' AND queue_version=1 AND status='pending'
                       AND next_ms<=?1 AND ciphertext IS NOT NULL
                       AND (?2 IS NULL OR (created_ms,event_key)>(?2,?3))
                       AND (?4 IS NULL OR (created_ms,event_key)<=(?4,?5))
                     ORDER BY created_ms,event_key LIMIT ?6",
                )?;
                let fetched = stmt
                    .query_map(
                        params![now, after_ms, after_key, stop_ms, stop_key, batch_limit],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Vec<u8>>(2)?,
                                r.get::<_, Vec<u8>>(3)?,
                            ))
                        },
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                fetched
            };
            if rows.is_empty() {
                if !wrapped {
                    cursor = None;
                    wrapped = true;
                    continue;
                }
                cursor = None;
                break;
            }
            for (created_ms, event_key, ciphertext, nonce) in rows {
                scanned += 1;
                cursor = Some((created_ms, event_key.clone()));
                match self.decrypt_notification(&event_key, &ciphertext, &nonce) {
                    Ok(payload) => valid.push(NotificationDelivery { payload, event_key }),
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
                if valid.len() == cap || scanned == 1_000 {
                    break;
                }
            }
        }
        *self.delivery_scan_cursor.lock().expect("cursor mutex") = cursor;
        if valid.is_empty() {
            if let Some(err) = first_err {
                return Err(err);
            }
        }
        Ok(valid)
    }

    /// Deliveries waiting for the background work their turn left running,
    /// oldest first. A row the service had no chance to review until long
    /// after its cap is dropped here instead of notifying about old work. A
    /// payload that cannot be read is left for its cap.
    pub fn held_notification_deliveries(&self) -> Result<Vec<NotificationDelivery>> {
        let mut conn = self.conn.lock().expect("db mutex");
        let now = Timestamp::now().as_millisecond();
        let rows = conn
            .prepare_cached(
                "SELECT event_key,ciphertext,nonce,next_ms<=?1 FROM probe_notification_deliveries
                 WHERE status='held' AND channel='bark' ORDER BY next_ms,event_key",
            )?
            .query_map([now - HELD_REVIEW_GRACE_MS], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut held = Vec::new();
        let mut expired = Vec::new();
        for (event_key, ciphertext, nonce, overdue) in rows {
            if overdue {
                expired.push(event_key);
            } else if let Some(payload) = ciphertext
                .zip(nonce)
                .and_then(|(text, nonce)| self.decrypt_notification(&event_key, &text, &nonce).ok())
            {
                held.push(NotificationDelivery { event_key, payload });
            }
        }
        if !expired.is_empty() {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for key in &expired {
                settle_held(&tx, key, Some("background_hold_expired"), now)?;
            }
            tx.commit()?;
        }
        Ok(held)
    }

    /// Queues a held delivery for sending, with `payload` in place of the held
    /// one when given. Its retry window starts with the first send, not with
    /// the hold.
    pub fn release_held_notification(&self, key: &str, payload: Option<&Value>) -> Result<bool> {
        let payload = payload
            .map(|payload| self.encrypt_notification(key, payload))
            .transpose()?;
        self.with_transaction(|tx| {
            if let Some((ciphertext, nonce)) = payload {
                tx.execute(
                    "UPDATE probe_notification_deliveries SET ciphertext=?2,nonce=?3
                     WHERE event_key=?1 AND channel='bark' AND status='held'",
                    params![key, ciphertext, nonce],
                )?;
            }
            settle_held(tx, key, None, Timestamp::now().as_millisecond())
        })
    }

    /// Drops a held delivery that no longer describes its thread.
    pub fn drop_held_notification(&self, key: &str, reason: &str) -> Result<bool> {
        self.with_transaction(|tx| {
            settle_held(tx, key, Some(reason), Timestamp::now().as_millisecond())
        })
    }

    pub fn notification_first_seen_ms(&self, dedupe_key: &str) -> Result<Option<i64>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut stmt = conn
            .prepare_cached("SELECT min(created_at)*1000 FROM probe_events WHERE dedupe_key=?1")?;
        stmt.query_row([dedupe_key], |r| r.get(0))
            .map_err(Into::into)
    }
}
