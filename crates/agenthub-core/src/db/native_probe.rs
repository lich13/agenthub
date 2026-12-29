use super::PanelDb;
use crate::{
    config::Config,
    native_probe::{NativeProvider, NativeScan, NativeTurnEvent},
    security::redact_output,
};
use anyhow::Result;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeDelivery {
    pub event_key: String,
    pub provider: NativeProvider,
    pub session_key: String,
    pub thread_id: String,
    pub title: String,
    pub event: NativeTurnEvent,
}

/// What one staging pass queued for delivery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeStaged {
    pub queued: usize,
    /// Event time of the oldest queued event that no Claude hook had already
    /// queued for delivery. Hooks of the other providers stage through this
    /// same table, so their events are never queued twice.
    pub oldest_unhooked_ms: Option<i64>,
}

const IDLE_SCAN_HEARTBEAT_SECONDS: i64 = 300;

fn identity_record(delivery: &NativeDelivery, identity: &str) -> Result<String> {
    let mut record = serde_json::to_value(delivery)?;
    record["title"] = json!("");
    record["event"]["body"] = json!("");
    record["stream_identity"] = json!(identity);
    Ok(record.to_string())
}

fn bark_outcome_terminal_status(bark: &Value) -> &'static str {
    if matches!(
        bark["status"].as_str(),
        Some("waiting_retry" | "retrying" | "held")
    ) {
        "queued"
    } else if bark["status"] == "unknown" {
        "unknown"
    } else if bark.get("sent").and_then(Value::as_bool) == Some(true) {
        "sent"
    } else if bark.get("skipped").and_then(Value::as_bool) == Some(true) {
        "skipped"
    } else {
        "failed"
    }
}

enum NativePayloadDecode {
    Ok(Box<NativeDelivery>),
    StructurallyCorrupt,
    DecryptedCorruptJson,
    DecryptFailed(anyhow::Error),
}

impl PanelDb {
    fn decode_native_payload_classified(
        &self,
        key: &str,
        ciphertext: rusqlite::types::ValueRef<'_>,
        nonce: rusqlite::types::ValueRef<'_>,
    ) -> NativePayloadDecode {
        let (rusqlite::types::ValueRef::Blob(ciphertext), rusqlite::types::ValueRef::Blob(nonce)) =
            (ciphertext, nonce)
        else {
            return NativePayloadDecode::StructurallyCorrupt;
        };
        if !crate::crypto::SecretBox::has_valid_nonce_format(nonce) {
            return NativePayloadDecode::StructurallyCorrupt;
        }
        match self
            .crypto
            .decrypt(&["native_notification", key], ciphertext, nonce)
        {
            Ok(plaintext) => match serde_json::from_slice::<NativeDelivery>(&plaintext) {
                Ok(delivery) if delivery.event_key == key => {
                    NativePayloadDecode::Ok(Box::new(delivery))
                }
                Ok(_) | Err(_) => NativePayloadDecode::DecryptedCorruptJson,
            },
            Err(err) => NativePayloadDecode::DecryptFailed(err),
        }
    }

    /// Queue events and advance cursors together. First enable baselines every
    /// existing stream; new streams also ignore records older than activation.
    /// Read configuration under the same transaction used by settings saves.
    pub fn stage_native_notifications_from_config(
        &self,
        provider: NativeProvider,
        scan: &NativeScan,
        load_config: &(dyn Fn() -> Result<Config> + Sync),
        claude_hooks: bool,
        full_scan: bool,
    ) -> Result<usize> {
        self.stage_native_notifications_with_precheck(
            provider,
            scan,
            None,
            load_config,
            claude_hooks,
            full_scan,
        )
        .map(|staged| staged.queued)
    }

    pub fn stage_native_notifications_with_precheck(
        &self,
        provider: NativeProvider,
        scan: &NativeScan,
        preloaded_config: Option<&Config>,
        load_config: &(dyn Fn() -> Result<Config> + Sync),
        claude_hooks: bool,
        full_scan: bool,
    ) -> Result<NativeStaged> {
        let instance = if claude_hooks {
            Some(self.notification_instance_id()?)
        } else {
            None
        };
        let mut conn = self.conn.lock().expect("db mutex");
        {
            let owned_config;
            let config = match preloaded_config {
                Some(cached) => cached,
                None => {
                    owned_config = load_config()?;
                    &owned_config
                }
            };
            if !provider.enabled(config) {
                let row: Option<(bool, usize, usize)> = conn
                    .prepare_cached(
                        "SELECT enabled, stream_count, error_count FROM native_probe_providers WHERE provider=?1",
                    )?
                    .query_row([provider.as_str()], |r| {
                        Ok((
                            r.get::<_, bool>(0)?,
                            r.get::<_, i64>(1)?.max(0) as usize,
                            r.get::<_, i64>(2)?.max(0) as usize,
                        ))
                    })
                    .optional()?;
                let provider_synced = match row {
                    Some((false, sc, ec)) => {
                        !full_scan || (sc == scan.streams.len() && ec == scan.errors)
                    }
                    _ => false,
                };
                if provider_synced {
                    let has_residual: bool = conn
                        .prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM native_probe_deliveries WHERE provider=?1 AND (status='pending' OR ciphertext IS NOT NULL))",
                        )?
                        .query_row([provider.as_str()], |r| r.get(0))?;
                    if !has_residual {
                        return Ok(NativeStaged::default());
                    }
                }
            }
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let config = &load_config()?;
        let enabled = provider.enabled(config);
        let prior = tx
            .query_row(
                "SELECT enabled,activated_ms,scanned_at FROM native_probe_providers WHERE provider=?1",
                [provider.as_str()],
                |r| {
                    Ok((
                        r.get::<_, bool>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2).unwrap_or(0),
                    ))
                },
            )
            .optional()?;
        let baseline = enabled && prior.is_none_or(|(was_enabled, _, _)| !was_enabled);
        let activated_ms = if baseline {
            jiff::Timestamp::now().as_millisecond()
        } else {
            prior.map_or(0, |(_, ts, _)| ts)
        };
        if full_scan {
            // An unchanged result only refreshes its time now and then: every
            // write here is an fsync on each poll of an idle machine.
            tx.execute("INSERT INTO native_probe_providers(provider,enabled,activated_ms,scanned_at,stream_count,error_count) VALUES(?1,?2,?3,?4,?5,?6)
                ON CONFLICT(provider) DO UPDATE SET enabled=excluded.enabled,activated_ms=excluded.activated_ms,scanned_at=excluded.scanned_at,stream_count=excluded.stream_count,error_count=excluded.error_count
                WHERE enabled!=excluded.enabled OR activated_ms!=excluded.activated_ms OR stream_count!=excluded.stream_count OR error_count!=excluded.error_count
                OR (excluded.enabled AND abs(excluded.scanned_at-scanned_at)>=?7)",
            params![provider.as_str(), enabled, activated_ms, Self::now(), scan.streams.len(), scan.errors, IDLE_SCAN_HEARTBEAT_SECONDS])?;
        } else {
            tx.execute("INSERT INTO native_probe_providers(provider,enabled,activated_ms,scanned_at,stream_count,error_count) VALUES(?1,?2,?3,0,0,0)
                ON CONFLICT(provider) DO UPDATE SET enabled=excluded.enabled,activated_ms=excluded.activated_ms
                WHERE enabled!=excluded.enabled OR activated_ms!=excluded.activated_ms", params![provider.as_str(),enabled,activated_ms])?;
        }
        if !enabled {
            tx.execute("UPDATE native_probe_deliveries SET status='skipped',ciphertext=NULL,nonce=NULL,updated_at=?2 WHERE provider=?1 AND status='pending'", params![provider.as_str(),Self::now()])?;
            tx.execute("UPDATE native_probe_deliveries SET ciphertext=NULL,nonce=NULL WHERE provider=?1 AND status!='delivering' AND ciphertext IS NOT NULL", [provider.as_str()])?;
            tx.commit()?;
            return Ok(NativeStaged::default());
        }
        // The message-level notification upgrade has one fixed cutoff. Later
        // empty scans must not move it past a newly arrived message.
        let grokbot_resume_cutoff_ms = if provider == NativeProvider::GrokBot {
            let key = "grokbot_resume_cutoff_ms";
            let existing: Option<String> = tx
                .query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                    row.get(0)
                })
                .optional()?;
            if let Some(value) = existing {
                value.parse::<i64>()?
            } else {
                let cutoff = if baseline {
                    activated_ms
                } else {
                    prior.map_or(0, |(_, _, scanned)| {
                        scanned.saturating_add(1).saturating_mul(1000)
                    })
                };
                tx.execute(
                    "INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3)",
                    params![key, cutoff.to_string(), Self::now()],
                )?;
                cutoff
            }
        } else {
            0
        };
        let antigravity_cli_resume_cutoff_ms = if provider == NativeProvider::Antigravity {
            let key = "antigravity_cli_resume_cutoff_ms";
            let existing: Option<String> = tx
                .query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                    row.get(0)
                })
                .optional()?;
            if let Some(value) = existing {
                value.parse::<i64>()?
            } else {
                let cutoff = if baseline || prior.is_none_or(|(_, _, scanned)| scanned == 0) {
                    activated_ms
                } else {
                    prior.map_or(0, |(_, _, scanned)| {
                        scanned.saturating_add(1).saturating_mul(1000)
                    })
                };
                tx.execute(
                    "INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3)",
                    params![key, cutoff.to_string(), Self::now()],
                )?;
                cutoff
            }
        } else {
            0
        };
        // Without a working hook, a Claude event still joins the claim a hook
        // already made for its prompt and category, so a hook removed,
        // disabled, or replaced since then is not sent again. A database
        // without an instance has no hook claims.
        let claim_instance = match &instance {
            Some(instance) => Some(instance.clone()),
            None if provider == NativeProvider::Claude => tx
                .query_row(
                    "SELECT value FROM settings WHERE key='notification_instance_id'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?,
            None => None,
        };
        let mut staged = NativeStaged::default();
        if !scan.streams.is_empty() {
            let mut read_cursor = tx.prepare_cached("SELECT identity,cursor FROM native_probe_streams WHERE provider=?1 AND session_key=?2")?;
            let mut insert_delivery = tx.prepare_cached("INSERT OR IGNORE INTO native_probe_deliveries(event_key,provider,event_json,status,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)")?;
            let mut encrypt_delivery = tx.prepare_cached(
                "UPDATE native_probe_deliveries SET ciphertext=?2,nonce=?3 WHERE event_key=?1",
            )?;
            let mut touch_delivery = tx.prepare_cached("UPDATE native_probe_deliveries SET updated_at=?2 WHERE event_key=?1 AND status IN ('sent','failed','skipped','unknown') AND updated_at<?3")?;
            let mut hook_claimed = tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM probe_notification_deliveries WHERE channel='bark' AND event_key IN ('native:' || ?1, 'native:' || ?2))")?;
            let mut write_cursor = tx.prepare_cached("INSERT INTO native_probe_streams(provider,session_key,identity,cursor,updated_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(provider,session_key) DO UPDATE SET identity=excluded.identity,cursor=excluded.cursor,updated_at=excluded.updated_at WHERE identity!=excluded.identity OR cursor!=excluded.cursor")?;
            for stream in &scan.streams {
                let old = read_cursor
                    .query_row(params![provider.as_str(), stream.session_key], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?))
                    })
                    .optional()?;
                let reset = baseline
                    || old.as_ref().is_some_and(|(identity, cursor)| {
                        identity != &stream.identity
                            || (provider != NativeProvider::GrokBot
                                && *cursor > stream.record_count)
                    });
                // Antigravity mutates a waiting step in place. A new request on a
                // previously baselined step keeps that step's original timestamp.
                let known_mutable_source = provider == NativeProvider::Antigravity && old.is_some();
                let tracks_settled = provider.tracks_settled_claims();
                let cursor = if reset {
                    if tracks_settled {
                        stream.settled_count.min(stream.record_count)
                    } else {
                        stream.record_count
                    }
                } else {
                    old.as_ref().map_or(0, |(_, cursor)| *cursor)
                };
                if !reset || tracks_settled {
                    let now = Self::now();
                    for event in stream.events.iter() {
                        let cursor_exempt =
                            provider == NativeProvider::GrokBot && event.kind != "completion";
                        let unrecorded_at_cursor = known_mutable_source
                            && event.position == cursor
                            && event.timestamp_ms >= activated_ms;
                        let historical = !known_mutable_source && event.timestamp_ms < activated_ms;
                        if !reset
                            && ((!cursor_exempt
                                && !unrecorded_at_cursor
                                && event.position <= cursor)
                                || (historical && !tracks_settled)
                                || (!tracks_settled
                                    && !provider.event_enabled(config, &event.kind)))
                        {
                            continue;
                        }
                        let upgrade_historical_grokbot_completion = provider
                            == NativeProvider::GrokBot
                            && event.kind == "completion"
                            && old.is_some()
                            && event.timestamp_ms < grokbot_resume_cutoff_ms;
                        let upgrade_historical_antigravity_cli = provider
                            == NativeProvider::Antigravity
                            && stream.identity.starts_with("cli:")
                            && old.is_none()
                            && event.timestamp_ms < antigravity_cli_resume_cutoff_ms;
                        let event_key = match (
                            provider,
                            claim_instance.as_deref(),
                            event.prompt_id.as_deref(),
                        ) {
                            (NativeProvider::Claude, Some(instance), Some(prompt))
                                if claude_hooks =>
                            {
                                stream.prompt_event_key(prompt, &event.kind, instance)
                            }
                            (NativeProvider::Claude, Some(instance), Some(prompt)) => {
                                let claim = stream.prompt_event_key(
                                    prompt,
                                    crate::native_probe::event_category(event),
                                    instance,
                                );
                                if hook_claimed
                                    .query_row(params![claim, claim], |r| r.get::<_, bool>(0))?
                                {
                                    claim
                                } else {
                                    stream.event_key(event)
                                }
                            }
                            _ => stream.event_key(event),
                        };
                        let delivery = NativeDelivery {
                            event_key,
                            provider,
                            session_key: stream.session_key.clone(),
                            thread_id: stream.id.clone(),
                            title: redact_output(&stream.title),
                            event: event.clone(),
                        };
                        let status = if reset
                            || historical
                            || upgrade_historical_grokbot_completion
                            || upgrade_historical_antigravity_cli
                            || !provider.event_enabled(config, &event.kind)
                        {
                            "skipped"
                        } else {
                            "pending"
                        };
                        let inserted = insert_delivery.execute(params![
                            delivery.event_key,
                            provider.as_str(),
                            identity_record(&delivery, &stream.identity)?,
                            status,
                            now
                        ])?;
                        if inserted > 0 && status == "pending" {
                            let (ciphertext, nonce) = self.crypto.encrypt(
                                &["native_notification", &delivery.event_key],
                                &serde_json::to_vec(&delivery)?,
                            )?;
                            encrypt_delivery.execute(params![
                                delivery.event_key,
                                ciphertext,
                                nonce
                            ])?;
                            // The Claude hook queues its prompt under the same
                            // key, or under the category of a permission prompt.
                            let hooked = match (instance.as_deref(), event.prompt_id.as_deref()) {
                                (Some(instance), Some(prompt))
                                    if provider == NativeProvider::Claude =>
                                {
                                    let category = crate::native_probe::event_category(event);
                                    hook_claimed.query_row(
                                        params![
                                            delivery.event_key,
                                            stream.prompt_event_key(prompt, category, instance)
                                        ],
                                        |r| r.get::<_, bool>(0),
                                    )?
                                }
                                _ => false,
                            };
                            if !hooked {
                                staged.oldest_unhooked_ms = Some(
                                    staged.oldest_unhooked_ms.map_or(event.timestamp_ms, |ms| {
                                        ms.min(event.timestamp_ms)
                                    }),
                                );
                            }
                        }
                        if inserted == 0 && (cursor_exempt || event.position > stream.settled_count)
                        {
                            touch_delivery.execute(params![delivery.event_key, now, now - 3600])?;
                        }
                        if status == "pending" {
                            staged.queued += inserted;
                        }
                    }
                }
                let cursor = cursor.max(stream.settled_count.min(stream.record_count));
                write_cursor.execute(params![
                    provider.as_str(),
                    stream.session_key,
                    stream.identity,
                    cursor,
                    Self::now()
                ])?;
            }
        }
        tx.commit()?;
        Ok(staged)
    }

    pub(crate) fn native_notification_settings_changed(
        &self,
        tx: &rusqlite::Transaction<'_>,
        before: &Config,
        after: &Config,
        now_ms: i64,
    ) -> Result<()> {
        for provider in [
            NativeProvider::Grok,
            NativeProvider::GrokBot,
            NativeProvider::Claude,
            NativeProvider::Antigravity,
            NativeProvider::Dsh,
            NativeProvider::Pi,
        ] {
            if provider.enabled(before) == provider.enabled(after) {
                continue;
            }
            let enabled = provider.enabled(after);
            tx.execute("INSERT INTO native_probe_providers(provider,enabled,activated_ms,scanned_at,stream_count,error_count)
                VALUES(?1,?2,?3,0,0,0) ON CONFLICT(provider) DO UPDATE SET enabled=excluded.enabled,
                activated_ms=CASE WHEN excluded.enabled THEN excluded.activated_ms ELSE activated_ms END,scanned_at=0",
                params![provider.as_str(),enabled,now_ms])?;
            if enabled {
                // Rebuild stream baselines after activation. A stream subsequently
                // seen by a single hook is already known to later full scans.
                tx.execute(
                    "DELETE FROM native_probe_streams WHERE provider=?1",
                    [provider.as_str()],
                )?;
            } else {
                tx.execute("UPDATE native_probe_deliveries SET status='skipped',ciphertext=NULL,nonce=NULL,updated_at=?2 WHERE provider=?1 AND status='pending'",params![provider.as_str(),now_ms/1000])?;
            }
        }
        if before.probe.notifications.enabled != after.probe.notifications.enabled
            || before.probe.enabled != after.probe.enabled
            || before.probe.error_monitor.enabled != after.probe.error_monitor.enabled
        {
            self.sync_notification_channels_in_transaction(tx, before, now_ms)?;
            self.sync_notification_channels_in_transaction(tx, after, now_ms)?;
            if !before.probe.enabled && after.probe.enabled {
                tx.execute(
                    "UPDATE probe_notification_channels SET activated_ms=?1",
                    [now_ms],
                )?;
            }
        }
        if before.probe.codex_questions_enabled() != after.probe.codex_questions_enabled() {
            Self::sync_question_baselines(tx, before, now_ms)?;
            Self::sync_question_baselines(tx, after, now_ms)?;
        }
        let error_monitor_before = before.probe.enabled && before.probe.error_monitor.enabled;
        let error_monitor_after = after.probe.enabled && after.probe.error_monitor.enabled;
        if error_monitor_before != error_monitor_after {
            tx.execute("UPDATE probe_error_incidents SET bark_status='skipped',updated_at=?1 WHERE bark_status='pending'", [now_ms / 1000])?;
            if error_monitor_after {
                tx.execute(
                    "DELETE FROM settings WHERE key='probe_error_monitor_cursor'",
                    [],
                )?;
            }
        }
        Ok(())
    }

    /// A revoked native candidate must not create a completion in visible history.
    pub fn skip_unclaimed_native_delivery(&self, key: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex");
        Ok(conn.execute("UPDATE native_probe_deliveries SET status='skipped',ciphertext=NULL,nonce=NULL,updated_at=?2
            WHERE event_key=?1 AND status='pending' AND NOT EXISTS
            (SELECT 1 FROM probe_notification_deliveries WHERE event_key='native:' || ?1 AND channel='bark')",
            params![key,Self::now()])? == 1)
    }

    pub fn native_probe_stream_cursor(
        &self,
        provider: NativeProvider,
        session_key: &str,
    ) -> Result<Option<u64>> {
        let conn = self.conn.lock().expect("db mutex");
        Ok(conn
            .query_row(
                "SELECT cursor FROM native_probe_streams WHERE provider=?1 AND session_key=?2",
                params![provider.as_str(), session_key],
                |r| r.get::<_, u64>(0),
            )
            .optional()?)
    }

    pub fn claude_legacy_delivery_keys(
        &self,
        session_key: &str,
        turn: &str,
        kind: &str,
    ) -> Result<Vec<String>> {
        let conn = self.conn.lock().expect("db mutex");
        let mut statement = conn.prepare("SELECT event_key,event_json FROM native_probe_deliveries WHERE provider='claude_code' AND json_valid(event_json) AND json_extract(event_json,'$.session_key')=?1 AND (json_extract(event_json,'$.event.turn_id')=?2 OR instr(json_extract(event_json,'$.event.turn_id'),?2 || ':')=1)")?;
        let mut keys = Vec::new();
        for row in statement.query_map(params![session_key, turn], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (key, value) = row?;
            let delivery: NativeDelivery = serde_json::from_str(&value)?;
            if crate::native_probe::event_category(&delivery.event) == kind {
                keys.push(format!("native:{key}"));
            }
        }
        Ok(keys)
    }

    /// Idle is only a fallback for a new terminal record, never a way to replay
    /// a stream that was baselined when notifications were enabled.
    pub fn claude_idle_after_baseline(
        &self,
        stream: &crate::native_probe::NativeStreamSnapshot,
        event: &NativeTurnEvent,
    ) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex");
        let active: bool = conn
            .prepare_cached("SELECT enabled=1 AND activated_ms<=?1 FROM native_probe_providers WHERE provider='claude_code'")?
            .query_row([event.timestamp_ms], |r| r.get(0))
            .optional()?
            .unwrap_or(false);
        if !active {
            return Ok(false);
        }
        let prior: Option<(String, u64)> = conn
            .prepare_cached("SELECT identity,cursor FROM native_probe_streams WHERE provider='claude_code' AND session_key=?1")?
            .query_row([&stream.session_key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(prior.is_none_or(|(identity, cursor)| {
            identity == stream.identity && event.position > cursor
        }))
    }

    pub fn pending_native_deliveries_with_retired(
        &self,
        limit: usize,
        provider: Option<NativeProvider>,
    ) -> Result<(Vec<NativeDelivery>, usize)> {
        self.pending_native_thread_deliveries_with_retired(limit, provider, None)
    }

    /// Pending deliveries of one thread when `thread_id` is given. The thread
    /// is selected before the limit and before any payload is decrypted, so
    /// a backlog of other threads cannot crowd it out.
    pub fn pending_native_thread_deliveries_with_retired(
        &self,
        limit: usize,
        provider: Option<NativeProvider>,
        thread_id: Option<&str>,
    ) -> Result<(Vec<NativeDelivery>, usize)> {
        let target = limit.clamp(1, 100);
        let mut conn = self.conn.lock().expect("db mutex");
        let mut decoded = Vec::new();
        let mut unconditional_bad = Vec::new();
        let mut decrypt_bad = Vec::new();
        let mut any_decrypted = false;
        let mut first_decrypt_err: Option<anyhow::Error> = None;
        {
            let mut stmt = conn.prepare_cached(
                "SELECT event_key,ciphertext,nonce FROM native_probe_deliveries WHERE status='pending' AND (?1 IS NULL OR provider=?1) AND (?2 IS NULL OR (json_valid(event_json) AND json_extract(event_json,'$.thread_id')=?2)) ORDER BY created_at,event_key",
            )?;
            let mut rows = stmt.query(params![provider.map(NativeProvider::as_str), thread_id])?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                match self.decode_native_payload_classified(&key, row.get_ref(1)?, row.get_ref(2)?)
                {
                    NativePayloadDecode::Ok(delivery) => {
                        any_decrypted = true;
                        decoded.push(*delivery);
                        if decoded.len() >= target {
                            break;
                        }
                    }
                    NativePayloadDecode::DecryptedCorruptJson => {
                        any_decrypted = true;
                        unconditional_bad.push(key);
                    }
                    NativePayloadDecode::StructurallyCorrupt => {
                        unconditional_bad.push(key);
                    }
                    NativePayloadDecode::DecryptFailed(err) => {
                        if first_decrypt_err.is_none() {
                            first_decrypt_err = Some(err);
                        }
                        decrypt_bad.push(key);
                    }
                }
            }
        }
        if any_decrypted {
            unconditional_bad.extend(decrypt_bad);
        }
        let mut retired = 0usize;
        if !unconditional_bad.is_empty() {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = Self::now();
            {
                let mut retire_stmt = tx.prepare_cached(
                    "UPDATE native_probe_deliveries SET status='failed',ciphertext=NULL,nonce=NULL,updated_at=?2 WHERE event_key=?1 AND status='pending'",
                )?;
                for key in &unconditional_bad {
                    retired += retire_stmt.execute(params![key, now])?;
                }
            }
            tx.commit()?;
        }
        if let Some(err) = first_decrypt_err.filter(|_| !any_decrypted) {
            return Err(err);
        }
        Ok((decoded, retired))
    }
    pub fn claim_native_delivery(&self, key: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex");
        Ok(conn.execute("UPDATE native_probe_deliveries SET status='delivering',updated_at=?2 WHERE event_key=?1 AND status='pending'",params![key,Self::now()])?==1)
    }
    /// Delivery confirmation and the visible Probe event commit atomically.
    pub fn finish_native_delivery(&self, delivery: &NativeDelivery, bark: Value) -> Result<()> {
        let mut conn = self.conn.lock().expect("db mutex");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved: Option<String> = tx.query_row(
            "SELECT outcome_json FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'",
            [format!("native:{}", delivery.event_key)], |r| r.get(0)).optional()?.flatten();
        // Another sender may have advanced the durable queue while this caller was suspended.
        let bark = saved
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .unwrap_or(bark);
        let status = bark_outcome_terminal_status(&bark);
        let changed=tx.execute("UPDATE native_probe_deliveries SET status=?2,ciphertext=NULL,nonce=NULL,updated_at=?3 WHERE event_key=?1 AND status='delivering'",params![delivery.event_key,status,Self::now()])?;
        if changed > 0 {
            let summary = delivery.event.body.chars().take(240).collect::<String>();
            let payload = json!({"provider":delivery.provider,"session_key":delivery.session_key,"thread_id":delivery.thread_id,"turn_id":delivery.event.turn_id,"thread_title":delivery.title,"event_type":delivery.event.kind,"body_summary":summary,"body_source":"native_terminal_turn","bark":bark,"bark_status":status,"notification_event_key":format!("native:{}",delivery.event_key)});
            tx.execute("INSERT INTO probe_events(id,kind,thread_id,title,message,dedupe_key,source,payload_json,created_at) VALUES(?1,?2,?3,?4,?5,?6,'native_provider_monitor',?7,?8)",params![uuid::Uuid::new_v4().to_string(),delivery.event.kind,delivery.thread_id,delivery.title,summary,delivery.event_key,payload.to_string(),Self::now()])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn recover_interrupted_native_deliveries(
        &self,
        provider: Option<NativeProvider>,
    ) -> Result<usize> {
        self.recover_interrupted_native_thread_deliveries(provider, None)
    }

    /// Interrupted deliveries of one thread when `thread_id` is given. The
    /// thread is selected before any payload is decrypted, so other threads'
    /// rows are neither read, retired, nor able to fail the call.
    pub fn recover_interrupted_native_thread_deliveries(
        &self,
        provider: Option<NativeProvider>,
        thread_id: Option<&str>,
    ) -> Result<usize> {
        let (deliveries, retired) = {
            let mut conn = self.conn.lock().expect("db mutex");
            let mut good = Vec::new();
            let mut unconditional_bad = Vec::new();
            let mut decrypt_bad = Vec::new();
            let mut any_decrypted = false;
            let mut first_decrypt_err: Option<anyhow::Error> = None;
            {
                let mut stmt = conn.prepare_cached(
                    "SELECT event_key,ciphertext,nonce FROM native_probe_deliveries WHERE status='delivering' AND updated_at < ?1 AND (?2 IS NULL OR provider=?2) AND (?3 IS NULL OR (json_valid(event_json) AND json_extract(event_json,'$.thread_id')=?3)) ORDER BY created_at,event_key",
                )?;
                let mut rows = stmt.query(params![
                    Self::now() - 120,
                    provider.map(NativeProvider::as_str),
                    thread_id
                ])?;
                while let Some(row) = rows.next()? {
                    let key: String = row.get(0)?;
                    match self.decode_native_payload_classified(
                        &key,
                        row.get_ref(1)?,
                        row.get_ref(2)?,
                    ) {
                        NativePayloadDecode::Ok(delivery) => {
                            any_decrypted = true;
                            good.push(*delivery);
                        }
                        NativePayloadDecode::DecryptedCorruptJson => {
                            any_decrypted = true;
                            unconditional_bad.push(key);
                        }
                        NativePayloadDecode::StructurallyCorrupt => {
                            unconditional_bad.push(key);
                        }
                        NativePayloadDecode::DecryptFailed(err) => {
                            if first_decrypt_err.is_none() {
                                first_decrypt_err = Some(err);
                            }
                            decrypt_bad.push(key);
                        }
                    }
                }
            }
            if any_decrypted {
                unconditional_bad.extend(decrypt_bad);
            }
            let mut retired = 0usize;
            if !unconditional_bad.is_empty() {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = Self::now();
                {
                    let mut read_ledger = tx.prepare_cached(
                        "SELECT outcome_json FROM probe_notification_deliveries WHERE event_key=?1 AND channel='bark'",
                    )?;
                    let mut settle_stmt = tx.prepare_cached(
                        "UPDATE native_probe_deliveries SET status=?2,ciphertext=NULL,nonce=NULL,updated_at=?3 WHERE event_key=?1 AND status='delivering'",
                    )?;
                    for key in &unconditional_bad {
                        let saved: Option<String> = read_ledger
                            .query_row([format!("native:{key}")], |r| r.get(0))
                            .optional()?
                            .flatten();
                        let outcome: Option<Value> =
                            saved.map(|raw| serde_json::from_str(&raw)).transpose()?;
                        let status = outcome
                            .as_ref()
                            .map_or("unknown", bark_outcome_terminal_status);
                        retired += settle_stmt.execute(params![key, status, now])?;
                    }
                }
                tx.commit()?;
            }
            if let Some(err) = first_decrypt_err.filter(|_| !any_decrypted) {
                return Err(err);
            }
            (good, retired)
        };
        for delivery in deliveries {
            // The channel ledger owns recovery. Never create a second delivery here.
            let outcome = self
                .notification_delivery_outcome(
                    &format!("native:{}", delivery.event_key),
                )?
                .unwrap_or_else(|| {
                    json!({"sent":false,"skipped":false,"status":"unknown","reason":"delivery_interrupted_outcome_unknown"})
                });
            self.finish_native_delivery(&delivery, outcome)?;
        }
        Ok(retired)
    }
    pub fn native_notification_status(&self) -> Result<Value> {
        let conn = self.conn.lock().expect("db mutex");
        let mut counts = conn.prepare_cached("SELECT provider, SUM(status='failed'), SUM(status IN ('pending','delivering','queued')) FROM native_probe_deliveries WHERE status IN ('failed','pending','delivering','queued') GROUP BY provider")?;
        let counts = counts
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, u64>(1)?, row.get::<_, u64>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
        let mut provider_stmt = conn.prepare_cached(
            "SELECT enabled,scanned_at,stream_count,error_count FROM native_probe_providers WHERE provider=?1",
        )?;
        let mut statuses = Vec::new();
        for provider in [
            NativeProvider::Grok,
            NativeProvider::GrokBot,
            NativeProvider::Claude,
            NativeProvider::Antigravity,
            NativeProvider::Dsh,
            NativeProvider::Pi,
        ] {
            if provider.local_only() && !cfg!(target_os = "macos") {
                continue;
            }
            let row = provider_stmt
                .query_row([provider.as_str()], |r| {
                    Ok((
                        r.get::<_, bool>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, u64>(2)?,
                        r.get::<_, u64>(3)?,
                    ))
                })
                .optional()?;
            let (enabled, last_scan, streams, errors) = row.unwrap_or((false, 0, 0, 0));
            let (failed, pending) = counts.get(provider.as_str()).copied().unwrap_or_default();
            statuses.push(json!({"provider":provider,"enabled":enabled,"last_scan_at":last_scan,"streams":streams,"read_errors":errors,"failed_deliveries":failed,"pending_deliveries":pending,"failure_supported":true}));
        }
        Ok(Value::Array(statuses))
    }
    pub fn maintain_notification_history_if_due(&self, retention_days: u32) -> Result<()> {
        let now = Self::now();
        let state = self.get_setting_with_updated_at("probe_event_retention_last_run")?;
        let last = state.as_ref().map(|(_, at)| *at).unwrap_or(0);
        let checkpoint_retry = state.as_ref().is_some_and(|(v, _)| v == "checkpoint_busy");
        if now.saturating_sub(last) < 3600 {
            if checkpoint_retry {
                let busy = {
                    let conn = self.conn.lock().expect("db mutex");
                    conn.execute(
                        "UPDATE settings SET value='ok' WHERE key='probe_event_retention_last_run' AND value='checkpoint_busy'",
                        [],
                    )?;
                    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .unwrap_or(1)
                };
                if busy != 0 {
                    let conn = self.conn.lock().expect("db mutex");
                    conn.execute(
                        "UPDATE settings SET value='checkpoint_busy' WHERE key='probe_event_retention_last_run'",
                        [],
                    )?;
                }
            }
            return Ok(());
        }
        self.maintain_probe_events(retention_days, 100_000)?;
        let marker_cutoff = now - i64::from(retention_days.clamp(7, 3650)) * 86_400;
        {
            let conn = self.conn.lock().expect("db mutex");
            conn.execute(
                "DELETE FROM native_probe_deliveries WHERE status IN ('sent','failed','skipped','unknown') AND updated_at < ?1
                 AND NOT (provider='grokbot' AND EXISTS (
                    SELECT 1 FROM native_probe_providers p
                    WHERE p.provider=native_probe_deliveries.provider AND p.enabled=1 AND p.error_count>0))
                 AND NOT EXISTS (SELECT 1 FROM native_probe_streams s
                    WHERE s.provider=native_probe_deliveries.provider
                    AND s.session_key=json_extract(event_json,'$.session_key')
                    AND s.identity=json_extract(event_json,'$.stream_identity')
                    AND (s.cursor<json_extract(event_json,'$.event.position')
                        OR (s.provider='antigravity' AND s.cursor=json_extract(event_json,'$.event.position'))))",
                [marker_cutoff],
            )?;
        }
        self.set_setting("probe_event_retention_last_run", "ok")?;
        let busy = {
            let conn = self.conn.lock().expect("db mutex");
            // One step frees one page, so the statement has to run to its end.
            // Databases without incremental auto-vacuum have nothing to return.
            let _ = conn.pragma(None, "incremental_vacuum", 256, |_| Ok(()));
            let _ = conn.execute_batch("PRAGMA optimize;");
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(1)
        };
        if busy != 0 {
            self.set_setting("probe_event_retention_last_run", "checkpoint_busy")?;
        }
        Ok(())
    }

    pub fn delete_native_probe_stream_cursors(
        &self,
        provider: NativeProvider,
        session_keys: &[String],
    ) -> Result<usize> {
        let non_empty: Vec<&str> = session_keys
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        if non_empty.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.lock().expect("db mutex");
        let payload = serde_json::to_string(&non_empty)?;
        let deleted = if provider == NativeProvider::Dsh {
            conn.execute(
                "DELETE FROM native_probe_streams
                 WHERE provider = ?1
                   AND EXISTS (
                       SELECT 1 FROM json_each(?2) AS j
                       WHERE native_probe_streams.session_key = j.value
                          OR (
                              LENGTH(native_probe_streams.session_key) > LENGTH(j.value) + 1
                              AND SUBSTR(native_probe_streams.session_key, -LENGTH(j.value) - 1) = '/' || j.value
                              AND INSTR(
                                  SUBSTR(
                                      native_probe_streams.session_key,
                                      1,
                                      LENGTH(native_probe_streams.session_key) - LENGTH(j.value) - 1
                                  ),
                                  '/'
                              ) = 0
                          )
                   )",
                params![provider.as_str(), payload],
            )?
        } else {
            conn.execute(
                "DELETE FROM native_probe_streams
                 WHERE provider = ?1
                   AND session_key IN (SELECT value FROM json_each(?2))",
                params![provider.as_str(), payload],
            )?
        };
        Ok(deleted)
    }

    pub fn prune_cursors_after_batch_execute(
        &self,
        provider: crate::services::sessions::SessionProvider,
        operation: crate::services::sessions::SessionOperation,
        result: &crate::services::sessions::SessionBatchResult,
    ) -> Result<usize> {
        use crate::services::sessions::{SessionOperation, SessionProvider};
        if operation != SessionOperation::Delete {
            return Ok(0);
        }
        let native_provider = match provider {
            SessionProvider::Claude => NativeProvider::Claude,
            SessionProvider::Grok => NativeProvider::Grok,
            SessionProvider::Grokbot => NativeProvider::GrokBot,
            SessionProvider::Antigravity => NativeProvider::Antigravity,
            SessionProvider::Dsh => NativeProvider::Dsh,
            SessionProvider::Pi => NativeProvider::Pi,
            SessionProvider::Codex => return Ok(0),
        };
        let mut keys = Vec::new();
        for item in &result.items {
            if item.status == "succeeded" {
                if native_provider == NativeProvider::Antigravity {
                    if let Some(raw) = item.session_key.strip_prefix("ag:") {
                        keys.push(raw.to_owned());
                    }
                }
                keys.push(item.session_key.clone());
                for id in &item.deleted_ids {
                    if native_provider == NativeProvider::Antigravity {
                        if let Some(raw) = id.strip_prefix("ag:") {
                            keys.push(raw.to_owned());
                        }
                    }
                    keys.push(id.clone());
                }
            }
        }
        self.delete_native_probe_stream_cursors(native_provider, &keys)
    }

    pub fn prune_cursors_after_unified_cleanup(
        &self,
        deleted_by_provider: &[(NativeProvider, Vec<String>)],
    ) -> Result<usize> {
        let mut total = 0usize;
        for (native_provider, deleted_ids) in deleted_by_provider {
            if deleted_ids.is_empty() {
                continue;
            }
            total += self.delete_native_probe_stream_cursors(*native_provider, deleted_ids)?;
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_probe::{NativeStreamSnapshot, NativeTurnEvent};

    #[test]
    fn settings_save_updates_question_baselines_before_the_next_scan() {
        use crate::services::settings::{apply_probe_settings_save_plan, ProbeSettingsSavePlan};
        for field in ["probe", "enabled", "notify_codex", "notify_reply_needed"] {
            let root = std::env::temp_dir()
                .join(format!("agenthub-question-enable-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&root).unwrap();
            let path = root.join("config.toml");
            let db = PanelDb::open_with_secret_box(
                ":memory:",
                crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            let mut config = config();
            config.probe.enabled = true;
            config.probe.notifications.notify_codex = true;
            config.probe.notifications.notify_reply_needed = true;
            std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
            for key in ["probe_feedback_baseline", "probe_async_question_baseline"] {
                db.set_setting(key, r#"{"enabled":true,"since_ms":1}"#)
                    .unwrap();
            }
            for enabled in [false, true] {
                let patch = if field == "probe" {
                    json!({"probe":{"enabled":enabled}})
                } else {
                    json!({"probe":{"notifications":{field:enabled}}})
                };
                apply_probe_settings_save_plan(
                    &path,
                    &db,
                    ProbeSettingsSavePlan {
                        config_patch: serde_json::from_value(patch).unwrap(),
                        secret_write: None,
                    },
                )
                .unwrap();
                let now = jiff::Timestamp::now().as_millisecond();
                for key in ["probe_feedback_baseline", "probe_async_question_baseline"] {
                    let baseline = db.current_notification_baseline(key).unwrap();
                    if enabled {
                        assert!(baseline.is_some_and(|value| value > 1 && value <= now));
                    } else {
                        assert_eq!(baseline, None);
                    }
                }
            }
            let baseline = db
                .current_notification_baseline("probe_async_question_baseline")
                .unwrap();
            db.sync_notification_channels_from_config(&|| Config::load(&path))
                .unwrap();
            assert_eq!(
                db.current_notification_baseline("probe_async_question_baseline")
                    .unwrap(),
                baseline
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn probe_disable_clears_ordinary_queue_but_preserves_explicit_tests_and_resets_errors() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let mut before = config();
        before.probe.enabled = true;
        before.probe.error_monitor.enabled = true;
        db.sync_notification_channels_from_config(&|| Ok(before.clone()))
            .unwrap();
        for key in ["codex:queued", "test:queued"] {
            assert!(db
                .stage_notification_delivery(key, 10, &json!({"chunks":["fixture"]}))
                .unwrap());
        }
        db.set_setting("probe_error_monitor_cursor", "fixture-old-cursor")
            .unwrap();
        let mut off = before.clone();
        off.probe.enabled = false;
        db.with_transaction(|tx| db.native_notification_settings_changed(tx, &before, &off, 100))
            .unwrap();
        assert_eq!(
            db.notification_delivery_outcome("codex:queued")
                .unwrap()
                .unwrap()["status"],
            "skipped"
        );
        {
            let conn = db.conn.lock().unwrap();
            assert_eq!(conn.query_row("SELECT count(*) FROM probe_notification_deliveries WHERE event_key='codex:queued' AND ciphertext IS NOT NULL", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
            assert_eq!(conn.query_row("SELECT count(*) FROM probe_notification_deliveries WHERE event_key='test:queued' AND status='pending' AND ciphertext IS NOT NULL", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
        }
        db.with_transaction(|tx| db.native_notification_settings_changed(tx, &off, &before, 200))
            .unwrap();
        assert!(db
            .get_setting("probe_error_monitor_cursor")
            .unwrap()
            .is_none());
        assert!(!db
            .stage_notification_delivery("codex:old", 199, &json!({}))
            .unwrap());
        assert!(db
            .stage_notification_delivery("codex:new", 201, &json!({}))
            .unwrap());
        assert!(db
            .stage_notification_delivery("codex:error", 201, &json!({}))
            .unwrap());
        {
            let conn = db.conn.lock().unwrap();
            conn.execute("INSERT INTO probe_events(id,kind,source,payload_json,created_at) VALUES('error-event','turn_error','fixture',?1,0)", [json!({"notification_event_key":"codex:error","scan_source":"logs_2-turn-error"}).to_string()]).unwrap();
            conn.execute("INSERT INTO probe_error_incidents(incident_key,source_ts,source_ts_nanos,source_row_id,thread_id,turn_id,classification,error_sha256,error_summary,event_id,bark_status,created_at,updated_at) VALUES('error',1,0,1,'fixture','turn','capacity','hash','fixture','error-event','pending',0,0)", []).unwrap();
        }
        let mut error_off = before.clone();
        error_off.probe.error_monitor.enabled = false;
        db.with_transaction(|tx| {
            db.native_notification_settings_changed(tx, &before, &error_off, 300)
        })
        .unwrap();
        assert_eq!(
            db.notification_delivery_outcome("codex:error")
                .unwrap()
                .unwrap()["status"],
            "skipped"
        );
        assert!(db
            .list_pending_probe_error_deliveries(100)
            .unwrap()
            .is_empty());
        // An error-monitor switch does not cancel other Codex notifications.
        assert!(db
            .notification_delivery_outcome("codex:new")
            .unwrap()
            .is_none());
        db.set_setting("probe_error_monitor_cursor", "fixture-cursor")
            .unwrap();
        db.with_transaction(|tx| {
            db.native_notification_settings_changed(tx, &error_off, &before, 400)
        })
        .unwrap();
        assert!(db
            .get_setting("probe_error_monitor_cursor")
            .unwrap()
            .is_none());
    }

    #[test]
    fn settings_activation_precedes_hooks_and_partial_scans_preserve_full_baseline() {
        use crate::services::settings::{apply_probe_settings_save_plan, ProbeSettingsSavePlan};
        for provider in [
            NativeProvider::Grok,
            NativeProvider::Claude,
            NativeProvider::Antigravity,
            NativeProvider::Dsh,
            NativeProvider::GrokBot,
            NativeProvider::Pi,
        ] {
            let root = std::env::temp_dir()
                .join(format!("agenthub-native-enable-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&root).unwrap();
            let path = root.join("config.toml");
            let db = PanelDb::open_with_secret_box(
                ":memory:",
                crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            let mut config = config();
            config.security.secret_key = "11".repeat(32);
            config.probe.notifications.enabled = false;
            config.probe.notifications.notify_antigravity = true;
            config.probe.notifications.notify_dsh = true;
            config.probe.notifications.notify_dsh_completion = true;
            config.probe.notifications.notify_antigravity_completion = true;
            config.probe.notifications.notify_grokbot = true;
            config.probe.notifications.notify_pi = true;
            config.probe.notifications.notify_pi_completion = true;
            std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
            let save = |enabled| {
                apply_probe_settings_save_plan(
                    &path,
                    &db,
                    ProbeSettingsSavePlan {
                        config_patch: serde_json::from_value(
                            json!({"probe":{"notifications":{"enabled":enabled}}}),
                        )
                        .unwrap(),
                        secret_write: None,
                    },
                )
                .unwrap()
            };
            let enabled = save(true);
            let activated: i64 = db
                .conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT activated_ms FROM native_probe_providers WHERE provider=?1",
                    [provider.as_str()],
                    |r| r.get(0),
                )
                .unwrap();
            let mut old = scan("old", 1, activated - 1);
            let mut fresh = scan("fresh", 1, activated + 1);
            for scan in [&mut old, &mut fresh] {
                scan.streams[0].provider = provider;
            }
            if provider == NativeProvider::Claude {
                assert!(db
                    .claude_idle_after_baseline(&fresh.streams[0], &fresh.streams[0].events[0])
                    .unwrap());
                assert!(!db
                    .claude_idle_after_baseline(&old.streams[0], &old.streams[0].events[0])
                    .unwrap());
            }
            let partial = NativeScan {
                streams: vec![old.streams[0].clone(), fresh.streams[0].clone()],
                errors: 0,
                needs_followup: false,
            };
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &partial,
                    &|| Config::load(&path),
                    false,
                    false
                )
                .unwrap(),
                1
            );
            let state: (i64, i64) = db
                .conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT activated_ms,scanned_at FROM native_probe_providers WHERE provider=?1",
                    [provider.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(state, (activated, 0));
            let pending = db
                .pending_native_deliveries_with_retired(100, Some(provider))
                .unwrap()
                .0;
            assert_eq!(pending.len(), 1);
            // The Bark channel uses the same save-time activation, even before its first scan.
            assert!(db
                .stage_notification_delivery("fixture", activated + 1, &json!({"fixture":true}))
                .unwrap());
            let mut other = scan("other", 1, activated + 1);
            other.streams[0].provider = provider;
            other.streams.extend(partial.streams);
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &other,
                    &|| Config::load(&path),
                    false,
                    true
                )
                .unwrap(),
                1
            );
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &other,
                    &|| Ok(enabled.clone()),
                    false,
                    true,
                )
                .unwrap(),
                0
            );
            let disabled = save(false);
            assert!(!provider.enabled(&disabled));
            assert!(db
                .pending_native_deliveries_with_retired(100, None)
                .unwrap()
                .0
                .is_empty());
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &other,
                    &|| Config::load(&path),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            assert!(!db
                .conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT enabled FROM native_probe_providers WHERE provider=?1",
                    [provider.as_str()],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap());
            assert_eq!(
                db.conn
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT count(*) FROM native_probe_deliveries WHERE ciphertext IS NOT NULL",
                        [],
                        |r| r.get::<_, usize>(0)
                    )
                    .unwrap(),
                0
            );
            save(true);
            assert!(db
                .native_probe_stream_cursor(provider, &old.streams[0].session_key)
                .unwrap()
                .is_none());
            if provider == NativeProvider::Antigravity {
                // Re-enabling must forget pre-disable stream cursors, then let a
                // single hook establish an in-place step before the full scan.
                let mut waiting = scan("old", 2, activated - 1000);
                waiting.streams[0].provider = provider;
                waiting.streams[0].settled_count = 1;
                assert_eq!(
                    db.stage_native_notifications_from_config(
                        provider,
                        &waiting,
                        &|| Config::load(&path),
                        false,
                        false
                    )
                    .unwrap(),
                    0
                );
                let events = std::sync::Arc::make_mut(&mut waiting.streams[0].events);
                events.last_mut().unwrap().turn_id = "new-request-on-existing-step".into();
                assert_eq!(
                    db.stage_native_notifications_from_config(
                        provider,
                        &waiting,
                        &|| Config::load(&path),
                        false,
                        true
                    )
                    .unwrap(),
                    1
                );
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn revoked_candidate_closes_only_before_native_or_channel_claim() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let current = scan("fixture", 3, jiff::Timestamp::now().as_millisecond() + 1000);
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &current,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let pending = db
            .pending_native_deliveries_with_retired(100, None)
            .unwrap()
            .0;
        assert!(db
            .skip_unclaimed_native_delivery(&pending[0].event_key)
            .unwrap());
        assert!(!db
            .skip_unclaimed_native_delivery(&pending[0].event_key)
            .unwrap());
        assert!(db.list_probe_events(10).unwrap().is_empty());
        assert!(db.claim_native_delivery(&pending[1].event_key).unwrap());
        assert!(!db
            .skip_unclaimed_native_delivery(&pending[1].event_key)
            .unwrap());
        db.sync_notification_channels_from_config(&|| Ok(config.clone()))
            .unwrap();
        db.stage_notification_delivery(
            &format!("native:{}", pending[2].event_key),
            jiff::Timestamp::now().as_millisecond(),
            &json!({}),
        )
        .unwrap();
        assert!(!db
            .skip_unclaimed_native_delivery(&pending[2].event_key)
            .unwrap());
        assert!(db.conn.lock().unwrap().query_row("SELECT ciphertext IS NULL AND nonce IS NULL FROM native_probe_deliveries WHERE event_key=?1",[&pending[0].event_key],|r|r.get::<_,bool>(0)).unwrap());
    }

    #[test]
    fn pending_provider_filter_precedes_limit_and_decryption() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let scan = scan("target", 1, jiff::Timestamp::now().as_millisecond() + 1000);
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        {
            let conn = db.conn.lock().unwrap();
            for i in 0..101 {
                // Unrelated payloads must never be loaded or decrypted by this query.
                conn.execute("INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,created_at,updated_at) VALUES(?1,'claude_code','{}','pending',0,0)", [format!("unrelated-{i}")]).unwrap();
            }
        }
        let pending = db
            .pending_native_deliveries_with_retired(1, Some(NativeProvider::Grok))
            .unwrap()
            .0;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].session_key, "target");
        assert_eq!(pending[0].event.body, "test reply");
        assert_eq!(db.conn.lock().unwrap().query_row("SELECT count(*) FROM native_probe_deliveries WHERE provider='claude_code' AND status='pending'", [], |r| r.get::<_, usize>(0)).unwrap(), 101);
    }

    #[test]
    fn interrupted_thread_recovery_skips_other_threads_before_decryption() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        let stage = |scan: &NativeScan| {
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                scan,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap()
        };
        stage(&NativeScan::default());
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        let mut target = scan("target", 1, now);
        target.streams[0].id = "target-thread".into();
        assert_eq!(stage(&target), 1);
        let key = db
            .pending_native_thread_deliveries_with_retired(
                1,
                Some(NativeProvider::Grok),
                Some("target-thread"),
            )
            .unwrap()
            .0[0]
            .event_key
            .clone();
        assert!(db.claim_native_delivery(&key).unwrap());
        let stale = PanelDb::now() - 300;
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "UPDATE native_probe_deliveries SET updated_at=?1 WHERE status='delivering'",
                [stale],
            )
            .unwrap();
            // Another thread's interrupted send whose payload no longer decrypts.
            conn.execute("INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,ciphertext,nonce,created_at,updated_at) VALUES('other','grok','{\"thread_id\":\"other\"}','delivering',X'00112233',zeroblob(12),0,?1)", [stale]).unwrap();
        }
        let row = |key: &str| -> (String, bool) {
            db.conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT status,ciphertext IS NOT NULL FROM native_probe_deliveries WHERE event_key=?1",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        assert_eq!(
            db.recover_interrupted_native_thread_deliveries(
                Some(NativeProvider::Grok),
                Some("target-thread"),
            )
            .unwrap(),
            0
        );
        assert_eq!(row(&key), ("unknown".into(), false));
        assert_eq!(row("other"), ("delivering".into(), true));
        // Provider-wide recovery still reads every thread.
        assert!(db
            .recover_interrupted_native_deliveries(Some(NativeProvider::Grok))
            .is_err());
        assert_eq!(row("other"), ("delivering".into(), true));
    }

    #[test]
    fn pending_thread_filter_precedes_limit_and_decryption() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        let stage = |scan: &NativeScan| {
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                scan,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap()
        };
        stage(&NativeScan::default());
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        assert_eq!(stage(&scan("backlog", 3, now)), 3);
        let mut target = scan("target", 1, now);
        target.streams[0].id = "target-thread".into();
        assert_eq!(stage(&target), 1);
        {
            let conn = db.conn.lock().unwrap();
            for i in 0..101 {
                // Older rows of other threads must never be loaded, decrypted, or retired.
                conn.execute("INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,created_at,updated_at) VALUES(?1,'grok','{\"thread_id\":\"other\"}','pending',0,0)", [format!("other-{i}")]).unwrap();
            }
            conn.execute("INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,created_at,updated_at) VALUES('broken','grok','not json','pending',0,0)", []).unwrap();
        }
        let (pending, retired) = db
            .pending_native_thread_deliveries_with_retired(
                1,
                Some(NativeProvider::Grok),
                Some("target-thread"),
            )
            .unwrap();
        assert_eq!(retired, 0);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].thread_id, "target-thread");
        assert_eq!(pending[0].session_key, "target");
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM native_probe_deliveries WHERE status='pending'",
                    [],
                    |r| r.get::<_, usize>(0)
                )
                .unwrap(),
            106
        );
    }

    #[test]
    fn staging_reports_the_oldest_event_that_no_claude_hook_queued() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        let stage = |provider, scan: &NativeScan, claude_hooks| {
            db.stage_native_notifications_with_precheck(
                provider,
                scan,
                None,
                &|| Ok(config.clone()),
                claude_hooks,
                true,
            )
            .unwrap()
        };
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        let event = |position: u64, prompt: &str, timestamp_ms: i64| NativeTurnEvent {
            prompt_id: Some(prompt.into()),
            position,
            turn_id: format!("turn-{position}"),
            kind: "completion".into(),
            body: "Fixture reply".into(),
            timestamp_ms,
            background: false,
        };
        for provider in [NativeProvider::Grok, NativeProvider::Claude] {
            assert_eq!(
                stage(provider, &NativeScan::default(), false),
                NativeStaged::default()
            );
        }
        let mut grok = scan("grok", 2, now);
        std::sync::Arc::make_mut(&mut grok.streams[0].events)[1].timestamp_ms = now - 5;
        let staged = stage(NativeProvider::Grok, &grok, false);
        assert_eq!(staged.queued, 2);
        assert_eq!(staged.oldest_unhooked_ms, Some(now - 5));
        // Events already queued, by a hook or an earlier scan, are not new.
        assert_eq!(
            stage(NativeProvider::Grok, &grok, false),
            NativeStaged::default()
        );

        let mut claude = scan("claude", 0, now);
        claude.streams[0].provider = NativeProvider::Claude;
        claude.streams[0].record_count = 2;
        claude.streams[0].settled_count = 2;
        claude.streams[0].events =
            vec![event(1, "hooked", now - 10), event(2, "missed", now)].into();
        let instance = db.notification_instance_id().unwrap();
        let hooked = claude.streams[0].prompt_event_key("hooked", "completion", &instance);
        db.conn.lock().unwrap().execute("INSERT INTO probe_notification_deliveries(event_key,channel,status,created_ms,updated_ms) VALUES(?1,'bark','sent',0,0)", [format!("native:{hooked}")]).unwrap();
        let staged = stage(NativeProvider::Claude, &claude, true);
        assert_eq!(staged.queued, 2);
        assert_eq!(staged.oldest_unhooked_ms, Some(now));
    }

    #[test]
    fn notification_counts_preserve_states_provider_order_and_zero_values() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let statuses = [
            "failed",
            "pending",
            "delivering",
            "queued",
            "sent",
            "skipped",
            "unknown",
        ];
        {
            let conn = db.conn.lock().unwrap();
            for (i, status) in statuses.iter().enumerate() {
                conn.execute("INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,created_at,updated_at) VALUES(?1,'grok','{}',?2,0,0)", params![format!("fixture-{i}"),status]).unwrap();
            }
        }
        let rows = db.native_notification_status().unwrap();
        let rows = rows.as_array().unwrap();
        let expected: Vec<_> = [
            NativeProvider::Grok,
            NativeProvider::GrokBot,
            NativeProvider::Claude,
            NativeProvider::Antigravity,
            NativeProvider::Dsh,
            NativeProvider::Pi,
        ]
        .into_iter()
        .filter(|p| !p.local_only() || cfg!(target_os = "macos"))
        .map(NativeProvider::as_str)
        .collect();
        assert_eq!(
            rows.iter()
                .map(|r| r["provider"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(rows[0]["failed_deliveries"], 1);
        assert_eq!(rows[0]["pending_deliveries"], 3);
        for row in &rows[1..] {
            assert_eq!(row["failed_deliveries"], 0);
            assert_eq!(row["pending_deliveries"], 0);
        }
    }

    #[test]
    fn idle_scan_does_not_rewrite_streams_or_publish_history() {
        use rusqlite::hooks::{AuthAction, Authorization};
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        let scan = scan("fixture-idle", 1, jiff::Timestamp::now().as_millisecond());
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &scan,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        db.sync_notification_channels_from_config(&|| Ok(config.clone()))
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_idle_stream_update BEFORE UPDATE ON native_probe_streams
            WHEN OLD.identity=NEW.identity AND OLD.cursor=NEW.cursor
            BEGIN SELECT RAISE(ABORT,'idle stream update'); END;",
            )
            .unwrap();
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        db.conn
            .lock()
            .unwrap()
            .authorizer(Some(
                |context: rusqlite::hooks::AuthContext<'_>| match context.action {
                    AuthAction::Read {
                        table_name: "probe_events" | "probe_error_incidents",
                        ..
                    } => Authorization::Deny,
                    _ => Authorization::Allow,
                },
            ))
            .unwrap();
        db.sync_notification_channels_from_config(&|| Ok(config.clone()))
            .unwrap();
        assert!(db.due_notification_deliveries(10).unwrap().is_empty());
    }

    #[test]
    fn unchanged_scans_only_refresh_their_time_every_five_minutes() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        let mut scan = scan("fixture-idle", 1, jiff::Timestamp::now().as_millisecond());
        let stage = |scan: &NativeScan| {
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                scan,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap()
        };
        let age = |seconds: i64| {
            db.conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE native_probe_providers SET scanned_at=unixepoch()-?1",
                    [seconds],
                )
                .unwrap();
        };
        let changes = || {
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        stage(&scan);
        age(200);
        let before = changes();
        stage(&scan);
        assert_eq!(changes(), before);
        // New statistics are visible at once.
        scan.errors = 1;
        stage(&scan);
        assert_eq!(changes(), before + 1);
        age(300);
        let before = changes();
        stage(&scan);
        assert_eq!(changes(), before + 1);
        stage(&scan);
        assert_eq!(changes(), before + 1);
    }

    #[test]
    fn hourly_maintenance_returns_a_batch_of_free_pages() {
        let path =
            std::env::temp_dir().join(format!("agenthub-vacuum-{}.sqlite", uuid::Uuid::new_v4()));
        let db = PanelDb::open_with_secret_box(
            &path,
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_setting("filler", &"x".repeat(4 << 20)).unwrap();
        db.set_setting("filler", "").unwrap();
        let free_pages = || {
            db.conn
                .lock()
                .unwrap()
                .query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let before = free_pages();
        assert!(before > 512);
        db.maintain_notification_history_if_due(7).unwrap();
        // Maintenance frees and reuses a few pages of its own.
        assert!((before - 256 - 8..=before - 256 + 8).contains(&free_pages()));
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn retention_keeps_mutable_cursor_identity_without_body_then_prunes_unknown_after_progress() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let mut config = config();
        config.probe.notifications.notify_antigravity = true;
        config.probe.notifications.notify_antigravity_completion = true;
        let old_ms = (PanelDb::now() - 8 * 86_400) * 1000;
        let mut scan = scan("fixture-ag", 5, old_ms);
        scan.streams[0].provider = NativeProvider::Antigravity;
        std::sync::Arc::make_mut(&mut scan.streams[0].events).clear();
        db.stage_native_notifications_from_config(
            NativeProvider::Antigravity,
            &scan,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute("UPDATE native_probe_providers SET activated_ms=1", [])
            .unwrap();
        std::sync::Arc::make_mut(&mut scan.streams[0].events).push(NativeTurnEvent {
            prompt_id: None,
            position: 5,
            turn_id: "finished".into(),
            kind: "completion".into(),
            body: "private fixture".repeat(80),
            timestamp_ms: old_ms,
            background: false,
        });
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Antigravity,
                &scan,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        let delivery = db
            .pending_native_deliveries_with_retired(1, None)
            .unwrap()
            .0
            .remove(0);
        let raw: String = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT event_json FROM native_probe_deliveries",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!raw.contains("private fixture"));
        db.claim_native_delivery(&delivery.event_key).unwrap();
        db.finish_native_delivery(&delivery, json!({"status":"unknown","sent":false}))
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE native_probe_deliveries SET updated_at=?1",
                [old_ms / 1000],
            )
            .unwrap();
        db.maintain_notification_history_if_due(7).unwrap();
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Antigravity,
                &scan,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        assert_eq!(db.conn.lock().unwrap().query_row("SELECT count(*) FROM native_probe_deliveries WHERE status='unknown' AND ciphertext IS NULL AND nonce IS NULL", [], |row| row.get::<_,usize>(0)).unwrap(), 1);
        scan.streams[0].record_count = 6;
        scan.streams[0].settled_count = 6;
        std::sync::Arc::make_mut(&mut scan.streams[0].events).clear();
        db.stage_native_notifications_from_config(
            NativeProvider::Antigravity,
            &scan,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM settings WHERE key='probe_event_retention_last_run'",
                [],
            )
            .unwrap();
        db.maintain_notification_history_if_due(7).unwrap();
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT count(*) FROM native_probe_deliveries", [], |row| {
                    row.get::<_, usize>(0)
                })
                .unwrap(),
            0
        );
    }
    #[test]
    fn claude_enable_baselines_old_streams_and_keeps_channel_delivery_ownership() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let config = config();
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        let mut old = scan("fixture", 1, now);
        old.streams[0].provider = NativeProvider::Claude;
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Claude,
                &old,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        old.streams[0].record_count = 2;
        old.streams[0].settled_count = 2;
        old.streams[0].events = vec![NativeTurnEvent {
            prompt_id: None,
            position: 2,
            turn_id: "new-turn".into(),
            kind: "completion".into(),
            body: "Fixture complete".into(),
            timestamp_ms: now,
            background: false,
        }]
        .into();
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Claude,
                &old,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        let delivery = db
            .pending_native_deliveries_with_retired(10, None)
            .unwrap()
            .0
            .pop()
            .unwrap();
        assert!(db.claim_native_delivery(&delivery.event_key).unwrap());
        db.finish_native_delivery(
            &delivery,
            json!({"sent":false,"skipped":false,"http_status":503}),
        )
        .unwrap();
        assert!(!db.claim_native_delivery(&delivery.event_key).unwrap());
        assert!(db
            .pending_native_deliveries_with_retired(10, None)
            .unwrap()
            .0
            .is_empty());
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT status FROM native_probe_deliveries", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "failed"
        );
    }

    #[test]
    fn grokbot_upgrade_cutoff_is_fixed_for_nonzero_and_later_empty_streams() {
        let path = std::env::temp_dir().join(format!(
            "agenthub-grok-cutoff-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let open = || {
            PanelDb::open_with_secret_box(
                &path,
                crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap()
        };
        let db = open();
        let mut config = config();
        config.probe.notifications.notify_grokbot = true;
        let cutoff = (PanelDb::now() + 1) * 1000;
        let mut old = scan("old", 3, cutoff - 100);
        old.streams[0].provider = NativeProvider::GrokBot;
        db.stage_native_notifications_from_config(
            NativeProvider::GrokBot,
            &old,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "DELETE FROM settings WHERE key='grokbot_resume_cutoff_ms'",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE native_probe_providers SET activated_ms=1,scanned_at=?1",
                [cutoff / 1000 - 1],
            )
            .unwrap();
        }
        let mut resumed = scan("old", 6, cutoff - 1);
        resumed.streams[0].provider = NativeProvider::GrokBot;
        std::sync::Arc::make_mut(&mut resumed.streams[0].events)[5].timestamp_ms = cutoff + 1;
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::GrokBot,
                &resumed,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.pending_native_deliveries_with_retired(10, Some(NativeProvider::GrokBot))
                .unwrap()
                .0[0]
                .event
                .position,
            6
        );
        let mut empty = scan("later", 0, cutoff + 100);
        empty.streams[0].provider = NativeProvider::GrokBot;
        db.stage_native_notifications_from_config(
            NativeProvider::GrokBot,
            &empty,
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE native_probe_providers SET scanned_at=?1",
                [cutoff / 1000 + 10],
            )
            .unwrap();
        drop(db);
        let db = open();
        let mut message = scan("later", 1, cutoff + 200);
        message.streams[0].provider = NativeProvider::GrokBot;
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::GrokBot,
                &message,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::GrokBot,
                &message,
                &|| Ok(config.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.get_setting("grokbot_resume_cutoff_ms").unwrap(),
            Some(cutoff.to_string())
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    fn config() -> Config {
        let mut c = Config::current_defaults().unwrap();
        c.probe.notifications.enabled = true;
        c
    }
    fn scan(id: &str, count: u64, now: i64) -> NativeScan {
        NativeScan {
            errors: 0,
            streams: vec![NativeStreamSnapshot {
                provider: NativeProvider::Grok,
                session_key: id.into(),
                id: "duplicate-native-id".into(),
                title: "test".into(),
                identity: id.into(),
                record_count: count,
                settled_count: count,
                events: (1..=count)
                    .map(|n| NativeTurnEvent {
                        prompt_id: None,
                        position: n,
                        turn_id: format!("turn-{n}"),
                        kind: "completion".into(),
                        body: "test reply".into(),
                        timestamp_ms: now,
                        background: false,
                    })
                    .collect::<Vec<_>>()
                    .into(),
            }],
            needs_followup: false,
        }
    }
    #[test]
    fn baseline_restart_partial_failure_and_duplicate_native_ids_use_durable_keys() {
        let p = std::env::temp_dir().join(format!("native-db-{}.sqlite", uuid::Uuid::new_v4()));
        let db = PanelDb::open_with_secret_box(
            &p,
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let c = config();
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan("a", 1, now),
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan("a", 2, now),
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        let d = db
            .pending_native_deliveries_with_retired(100, None)
            .unwrap()
            .0
            .pop()
            .unwrap();
        assert!(db.claim_native_delivery(&d.event_key).unwrap());
        assert!(!db.claim_native_delivery(&d.event_key).unwrap());
        db.finish_native_delivery(&d, json!({"sent":true})).unwrap();
        drop(db);
        let db = PanelDb::open_with_secret_box(
            &p,
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan("a", 2, now),
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        assert!(db
            .pending_native_deliveries_with_retired(100, None)
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan("b", 1, now),
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        let other = db
            .pending_native_deliveries_with_retired(100, None)
            .unwrap()
            .0
            .pop()
            .unwrap();
        assert_ne!(d.event_key, other.event_key);
        db.claim_native_delivery(&other.event_key).unwrap();
        db.finish_native_delivery(
            &other,
            json!({"sent":false,"skipped":false,"reason":"http_status"}),
        )
        .unwrap();
        assert_eq!(
            db.native_notification_status()
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .find(|status| status["provider"] == "grok")
                .unwrap()["failed_deliveries"],
            1
        );
        assert_eq!(db.list_probe_events(10).unwrap().len(), 2);
        drop(db);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn disabled_poll_preserves_database_until_statistics_change() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let mut c = config();
        c.probe.notifications.notify_grok = false;
        let mut empty = NativeScan {
            streams: vec![],
            errors: 0,
            needs_followup: false,
        };
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &empty,
            &|| Ok(c.clone()),
            false,
            true,
        )
        .unwrap();
        let changes = {
            let conn = db.conn.lock().unwrap();
            conn.execute("UPDATE native_probe_providers SET scanned_at=1", [])
                .unwrap();
            conn.query_row("SELECT total_changes()", [], |row| row.get::<_, u64>(0))
                .unwrap()
        };
        for _ in 0..3 {
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &empty,
                &|| Ok(c.clone()),
                false,
                true,
            )
            .unwrap();
        }
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT total_changes()", [], |row| row.get::<_, u64>(0))
                .unwrap(),
            changes
        );
        empty.errors = 1;
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &empty,
            &|| Ok(c.clone()),
            false,
            true,
        )
        .unwrap();
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT total_changes()", [], |row| row.get::<_, u64>(0))
                .unwrap(),
            changes + 1
        );
        c.probe.notifications.notify_grok = true;
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &empty,
            &|| Ok(c.clone()),
            false,
            true,
        )
        .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute("UPDATE native_probe_providers SET scanned_at=1", [])
            .unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &empty,
            &|| Ok(c.clone()),
            false,
            true,
        )
        .unwrap();
        let scanned: i64 = db
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT scanned_at FROM native_probe_providers", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(scanned > 1);
    }

    #[test]
    fn disabled_provider_and_reenabled_provider_never_replay_history() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let mut c = config();
        let now = jiff::Timestamp::now().as_millisecond() + 1000;
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &scan("a", 1, now),
            &|| Ok(c.clone()),
            false,
            true,
        )
        .unwrap();
        c.probe.notifications.notify_grok = false;
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &scan("a", 2, now),
            &|| Ok(c.clone()),
            false,
            true,
        )
        .unwrap();
        c.probe.notifications.notify_grok = true;
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &scan("a", 3, now),
            &|| Ok(c.clone()),
            false,
            true,
        )
        .unwrap();
        assert!(db
            .pending_native_deliveries_with_retired(100, None)
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &scan("a", 4, now),
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        let old = scan("imported", 20, now - 86_400_000);
        assert_eq!(
            db.stage_native_notifications_from_config(
                NativeProvider::Grok,
                &old,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
    }
}

#[cfg(test)]
mod local_provider_tests {
    use super::*;
    use crate::native_probe::NativeStreamSnapshot;
    fn config() -> Config {
        let mut c = Config::current_defaults().unwrap();
        c.probe.enabled = true;
        c.probe.notifications.enabled = true;
        let n = &mut c.probe.notifications;
        n.notify_antigravity = true;
        n.notify_antigravity_completion = true;
        n.notify_antigravity_failure = true;
        n.notify_antigravity_reply_needed = true;
        n.notify_antigravity_authorization = true;
        n.notify_dsh = true;
        n.notify_dsh_completion = true;
        n.notify_dsh_failure = true;
        n.notify_dsh_reply_needed = true;
        n.notify_dsh_authorization = true;
        n.notify_pi = true;
        n.notify_pi_completion = true;
        n.notify_pi_failure = true;
        n.notify_pi_reply_needed = true;
        n.notify_pi_authorization = true;
        c
    }
    fn scan(provider: NativeProvider, kind: &str, request: &str) -> NativeScan {
        NativeScan {
            errors: 0,
            streams: vec![NativeStreamSnapshot {
                provider,
                session_key: "fixture".into(),
                id: "fixture".into(),
                title: "Fixture".into(),
                identity: "source".into(),
                record_count: 2,
                settled_count: 0,
                events: vec![NativeTurnEvent {
                    prompt_id: None,
                    position: 2,
                    turn_id: request.into(),
                    kind: kind.into(),
                    body: "Fixture question".into(),
                    timestamp_ms: jiff::Timestamp::now().as_millisecond() + 1000,
                    background: false,
                }]
                .into(),
            }],
            needs_followup: false,
        }
    }
    #[test]
    fn grokbot_live_cursor_exempt_markers_survive_retention_and_failed_reads() {
        for terminal in ["sent", "failed", "skipped", "unknown"] {
            let db = PanelDb::open_with_secret_box(
                ":memory:",
                crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            let mut config = config();
            config.probe.notifications.notify_grokbot = true;
            let provider = NativeProvider::GrokBot;
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan::default(),
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            let mut live = scan(provider, "reply_needed", "long-pending");
            live.streams[0].settled_count = 2;
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &live,
                    &|| Ok(config.clone()),
                    false,
                    true
                )
                .unwrap(),
                1
            );
            let old = PanelDb::now() - 8 * 86_400;
            db.conn.lock().unwrap().execute("UPDATE native_probe_deliveries SET status=?1,updated_at=?2,ciphertext=NULL,nonce=NULL", params![terminal,old]).unwrap();
            // Also represents the first scan after being stopped longer than retention.
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &live,
                    &|| Ok(config.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            db.maintain_notification_history_if_due(7).unwrap();
            assert_eq!(
                db.conn
                    .lock()
                    .unwrap()
                    .query_row("SELECT count(*) FROM native_probe_deliveries", [], |r| {
                        r.get::<_, usize>(0)
                    })
                    .unwrap(),
                1
            );
            db.conn.lock().unwrap().execute_batch("CREATE TRIGGER no_frequent_marker_touch BEFORE UPDATE ON native_probe_deliveries BEGIN SELECT RAISE(ABORT,'marker touched within hour'); END;").unwrap();
            db.stage_native_notifications_from_config(
                provider,
                &live,
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            db.conn.lock().unwrap().execute_batch("DROP TRIGGER no_frequent_marker_touch; DELETE FROM settings WHERE key='probe_event_retention_last_run';").unwrap();
            db.conn
                .lock()
                .unwrap()
                .execute("UPDATE native_probe_deliveries SET updated_at=?1", [old])
                .unwrap();
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan {
                    streams: vec![],
                    errors: 1,
                    needs_followup: false,
                },
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            db.maintain_notification_history_if_due(7).unwrap();
            assert_eq!(
                db.conn
                    .lock()
                    .unwrap()
                    .query_row("SELECT count(*) FROM native_probe_deliveries", [], |r| {
                        r.get::<_, usize>(0)
                    })
                    .unwrap(),
                1
            );
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan::default(),
                &|| Ok(config.clone()),
                false,
                true,
            )
            .unwrap();
            db.conn
                .lock()
                .unwrap()
                .execute(
                    "DELETE FROM settings WHERE key='probe_event_retention_last_run'",
                    [],
                )
                .unwrap();
            db.maintain_notification_history_if_due(7).unwrap();
            assert_eq!(
                db.conn
                    .lock()
                    .unwrap()
                    .query_row("SELECT count(*) FROM native_probe_deliveries", [], |r| {
                        r.get::<_, usize>(0)
                    })
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn pending_baseline_restart_and_reenable_preserve_dedupe_without_losing_same_step_completion() {
        for provider in [
            NativeProvider::Antigravity,
            NativeProvider::Dsh,
            NativeProvider::Pi,
        ] {
            let mut c = config();
            let db = PanelDb::open_with_secret_box(
                ":memory:",
                crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            let old = scan(provider, "reply_needed", "execution-1");
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &old,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &old,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            let completed = scan(provider, "completion", "execution-1");
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &completed,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                1
            );
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &completed,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            c.probe.notifications.enabled = false;
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan::default(),
                &|| Ok(c.clone()),
                false,
                true,
            )
            .unwrap();
            c.probe.notifications.enabled = true;
            let new = scan(provider, "authorization", "request-2");
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &new,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &new,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            let later = scan(provider, "authorization", "request-3");
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &later,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                1
            );
        }
    }
    #[test]
    fn disabled_categories_do_not_replay_existing_waits_when_enabled() {
        for provider in [
            NativeProvider::Antigravity,
            NativeProvider::Dsh,
            NativeProvider::Pi,
        ] {
            let mut c = config();
            let db = PanelDb::open_with_secret_box(
                ":memory:",
                crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            db.stage_native_notifications_from_config(
                provider,
                &NativeScan::default(),
                &|| Ok(c.clone()),
                false,
                true,
            )
            .unwrap();
            c.probe.notifications.notify_antigravity_reply_needed = false;
            c.probe.notifications.notify_dsh_reply_needed = false;
            c.probe.notifications.notify_pi_reply_needed = false;
            let waiting = scan(provider, "reply_needed", "request");
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &waiting,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
            c.probe.notifications.notify_antigravity_reply_needed = true;
            c.probe.notifications.notify_dsh_reply_needed = true;
            c.probe.notifications.notify_pi_reply_needed = true;
            assert_eq!(
                db.stage_native_notifications_from_config(
                    provider,
                    &waiting,
                    &|| Ok(c.clone()),
                    false,
                    true
                )
                .unwrap(),
                0
            );
        }
    }

    #[test]
    fn new_interaction_on_a_baselined_step_keeps_its_original_creation_time() {
        let provider = NativeProvider::Antigravity;
        let c = config();
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let mut waiting = scan(provider, "reply_needed", "old-request");
        std::sync::Arc::make_mut(&mut waiting.streams[0].events)[0].timestamp_ms = 1;
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &waiting,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &waiting,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        std::sync::Arc::make_mut(&mut waiting.streams[0].events)[0].turn_id = "new-request".into();
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &waiting,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &waiting,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn unrecorded_event_at_cursor_queues_once_when_post_activation_and_skips_pre_activation_or_before_cursor(
    ) {
        let provider = NativeProvider::Antigravity;
        let c = config();
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();

        // Baseline stream at record_count = 5, settled_count = 5 -> cursor = 5
        let baseline_scan = NativeScan {
            errors: 0,
            streams: vec![NativeStreamSnapshot {
                provider,
                session_key: "cursor-boundary".into(),
                id: "cursor-boundary".into(),
                title: "Cursor boundary".into(),
                identity: "source".into(),
                record_count: 5,
                settled_count: 5,
                events: vec![].into(),
            }],
            needs_followup: false,
        };
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &baseline_scan,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.native_probe_stream_cursor(provider, "cursor-boundary")
                .unwrap(),
            Some(5)
        );

        let post_activation_ms = jiff::Timestamp::now().as_millisecond() + 5_000;

        // 1. Pre-activation event at cursor (position == 5, timestamp_ms < activated_ms) -> skipped (0)
        let mut at_cursor = baseline_scan.clone();
        at_cursor.streams[0].events = vec![NativeTurnEvent {
            prompt_id: None,
            position: 5,
            turn_id: "exec-pre-activation".into(),
            kind: "completion".into(),
            body: "Old completion at cursor".into(),
            timestamp_ms: 1,
            background: false,
        }]
        .into();
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &at_cursor,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );

        // 2. Post-activation event strictly before cursor (position == 4 < 5) -> skipped (0)
        std::sync::Arc::make_mut(&mut at_cursor.streams[0].events)[0].position = 4;
        std::sync::Arc::make_mut(&mut at_cursor.streams[0].events)[0].turn_id =
            "exec-before-cursor".into();
        std::sync::Arc::make_mut(&mut at_cursor.streams[0].events)[0].timestamp_ms =
            post_activation_ms;
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &at_cursor,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );

        // 3. Post-activation event exactly at cursor (position == 5, timestamp_ms >= activated_ms)
        // queues 1 on first scan and 0 on repeat scan.
        std::sync::Arc::make_mut(&mut at_cursor.streams[0].events)[0].position = 5;
        std::sync::Arc::make_mut(&mut at_cursor.streams[0].events)[0].turn_id =
            "exec-at-cursor".into();
        std::sync::Arc::make_mut(&mut at_cursor.streams[0].events)[0].timestamp_ms =
            post_activation_ms;
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &at_cursor,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &at_cursor,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn antigravity_cli_upgrade_cutoff_skips_pre_upgrade_cli_history_and_delivers_post_upgrade() {
        let provider = NativeProvider::Antigravity;
        let c = config();
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let now_sec = PanelDb::now();
        let activated_ms = (now_sec - 86_400) * 1000;
        let pre_upgrade_cli_ms = (now_sec - 3_600) * 1000;
        let last_v2133_scan_sec = now_sec - 10;
        let post_upgrade_cli_ms = (now_sec + 5) * 1000;

        // Simulate existing v2.1.33 database where Antigravity was already enabled & scanned before upgrade
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO native_probe_providers(provider,enabled,activated_ms,scanned_at,stream_count,error_count) VALUES('antigravity',1,?1,?2,2,0)",
                params![activated_ms, last_v2133_scan_sec],
            )
            .unwrap();

        let make_cli_stream = |id: &str, ts_ms: i64| NativeStreamSnapshot {
            provider,
            session_key: id.into(),
            id: id.into(),
            title: "CLI Session".into(),
            identity: format!("cli:source-{id}"),
            record_count: 2,
            settled_count: 2,
            events: vec![NativeTurnEvent {
                prompt_id: None,
                position: 2,
                turn_id: "cli-turn:0".into(),
                kind: "completion".into(),
                body: "Done".into(),
                timestamp_ms: ts_ms,
                background: false,
            }]
            .into(),
        };

        let first_scan = NativeScan {
            errors: 0,
            streams: vec![
                make_cli_stream("old-cli-1", pre_upgrade_cli_ms),
                make_cli_stream("new-cli-2", post_upgrade_cli_ms),
            ],
            needs_followup: false,
        };
        assert_eq!(
            db.stage_native_notifications_from_config(
                provider,
                &first_scan,
                &|| Ok(c.clone()),
                false,
                true
            )
            .unwrap(),
            1,
            "pre-upgrade CLI session must be skipped while post-upgrade CLI session queues once"
        );
        let pending = db
            .pending_native_deliveries_with_retired(10, Some(provider))
            .unwrap()
            .0;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].session_key, "new-cli-2");
    }

    #[test]
    fn corrupt_native_deliveries_skip_past_bad_rows_preserve_key_error_and_isolate_providers() {
        let db = PanelDb::open_with_secret_box(
            ":memory:",
            crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let make_delivery = |provider: NativeProvider, key: &str, id: &str| NativeDelivery {
            event_key: key.to_owned(),
            provider,
            session_key: id.to_owned(),
            thread_id: id.to_owned(),
            title: "Fixture".to_owned(),
            event: NativeTurnEvent {
                prompt_id: None,
                position: 1,
                turn_id: "t1".to_owned(),
                kind: "completion".to_owned(),
                body: "done".to_owned(),
                timestamp_ms: 1_800_000_000_000,
                background: false,
            },
        };
        let insert_raw = |key: &str,
                          provider: NativeProvider,
                          status: &str,
                          ct: &[u8],
                          nonce: &[u8],
                          created: i64,
                          updated: i64| {
            db.conn
                .lock()
                .unwrap()
                .execute(
                    "INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,ciphertext,nonce,created_at,updated_at)
                     VALUES(?1,?2,'{}',?3,?4,?5,?6,?7)",
                    params![key, provider.as_str(), status, ct, nonce, created, updated],
                )
                .unwrap();
        };
        let insert_good = |delivery: &NativeDelivery, status: &str, created: i64, updated: i64| {
            let (ct, nonce) = db
                .crypto
                .encrypt(
                    &["native_notification", &delivery.event_key],
                    &serde_json::to_vec(delivery).unwrap(),
                )
                .unwrap();
            insert_raw(
                &delivery.event_key,
                delivery.provider,
                status,
                &ct,
                &nonce,
                created,
                updated,
            );
        };

        // Case 1: All bad ciphertexts -> returns Err and leaves DB untouched (protects key/config error).
        insert_raw(
            "all-bad-1",
            NativeProvider::Grok,
            "pending",
            b"corrupt-bytes",
            &[0u8; 12],
            1,
            1,
        );
        assert!(db
            .pending_native_deliveries_with_retired(100, None)
            .is_err());
        let (st_unchanged, ct_present): (String, bool) = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT status, ciphertext IS NOT NULL FROM native_probe_deliveries WHERE event_key='all-bad-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(st_unchanged, "pending");
        assert!(ct_present);

        // Case 2: 1 bad + 1 good -> retires bad row (keeps event_key, clears ciphertext) and returns good row.
        let good_one = make_delivery(NativeProvider::Grok, "good-after-bad", "g1");
        insert_good(&good_one, "pending", 2, 2);
        let (decoded_1, retired_1) = db
            .pending_native_deliveries_with_retired(100, Some(NativeProvider::Grok))
            .unwrap();
        assert_eq!(retired_1, 1);
        assert_eq!(decoded_1.len(), 1);
        assert_eq!(decoded_1[0].event_key, "good-after-bad");
        let (bad_status, bad_ct_null): (String, bool) = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT status, ciphertext IS NULL AND nonce IS NULL FROM native_probe_deliveries WHERE event_key='all-bad-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(bad_status, "failed");
        assert!(bad_ct_null);
        db.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM native_probe_deliveries", [])
            .unwrap();

        // Case 3: 100 bad + 1 good -> limit counts decodable rows, skips past 100 bad rows and retires all 100.
        for idx in 0..100 {
            let k = format!("bad-batch-{idx:03}");
            insert_raw(
                &k,
                NativeProvider::Grok,
                "pending",
                b"corrupt",
                &[1u8; 12],
                10 + idx,
                10 + idx,
            );
        }
        let good_101 = make_delivery(NativeProvider::Grok, "good-101", "g101");
        insert_good(&good_101, "pending", 200, 200);
        let (decoded_101, retired_100) = db
            .pending_native_deliveries_with_retired(100, Some(NativeProvider::Grok))
            .unwrap();
        assert_eq!(retired_100, 100);
        assert_eq!(decoded_101.len(), 1);
        assert_eq!(decoded_101[0].event_key, "good-101");
        db.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM native_probe_deliveries", [])
            .unwrap();

        // Case 4: Provider-scoped Hook calls do not read or retire other providers' bad rows.
        let stale = PanelDb::now() - 300;
        insert_raw(
            "grok-bad-pending",
            NativeProvider::Grok,
            "pending",
            b"bad",
            &[2u8; 12],
            1,
            1,
        );
        insert_raw(
            "grok-bad-delivering",
            NativeProvider::Grok,
            "delivering",
            b"bad",
            &[3u8; 12],
            1,
            stale,
        );
        let claude_good = make_delivery(NativeProvider::Claude, "claude-ok", "c1");
        insert_good(&claude_good, "pending", 2, 2);

        assert_eq!(
            db.recover_interrupted_native_deliveries(Some(NativeProvider::Claude))
                .unwrap(),
            0
        );
        let (claude_pending, claude_retired) = db
            .pending_native_deliveries_with_retired(100, Some(NativeProvider::Claude))
            .unwrap();
        assert_eq!(claude_retired, 0);
        assert_eq!(claude_pending.len(), 1);
        assert_eq!(claude_pending[0].event_key, "claude-ok");
        let grok_untouched: i64 = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM native_probe_deliveries WHERE provider='grok' AND ciphertext IS NOT NULL AND status IN ('pending','delivering')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(grok_untouched, 2);

        // Case 5: Timed-out `delivering` bad + good rows settle from Bark ledger (or `unknown`) without Probe events for bad rows.
        insert_raw(
            "grok-bad-sent-ledger",
            NativeProvider::Grok,
            "delivering",
            b"bad",
            &[4u8; 12],
            2,
            stale,
        );
        let grok_good_delivering =
            make_delivery(NativeProvider::Grok, "grok-good-delivering", "g-int");
        insert_good(&grok_good_delivering, "delivering", 3, stale);
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO probe_notification_deliveries(event_key,channel,status,outcome_json,attempts,created_ms,updated_ms)
                 VALUES('native:grok-bad-sent-ledger','bark','sent','{\"sent\":true,\"skipped\":false,\"status\":\"sent\"}',1,1,1),
                       ('native:grok-good-delivering','bark','sent','{\"sent\":true,\"skipped\":false,\"status\":\"sent\"}',1,1,1)",
                [],
            )
            .unwrap();

        let recovered_retired = db.recover_interrupted_native_deliveries(None).unwrap();
        assert_eq!(recovered_retired, 2);

        let check_row = |k: &str| -> (String, bool) {
            db.conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT status, ciphertext IS NULL AND nonce IS NULL FROM native_probe_deliveries WHERE event_key=?1",
                    [k],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        assert_eq!(check_row("grok-bad-delivering"), ("unknown".into(), true));
        assert_eq!(check_row("grok-bad-sent-ledger"), ("sent".into(), true));
        assert_eq!(check_row("grok-good-delivering"), ("sent".into(), true));

        let events = db.list_probe_events(10).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].dedupe_key.as_deref(),
            Some("grok-good-delivering")
        );

        // Case 6: Wrong-key rows return Err without wiping wrong-key ciphertexts even when an
        // unrelated valid `pending` row or structurally corrupt sibling row exists in the same call;
        // structural row corruption (`NULL`, non-BLOB column types, malformed nonce length) settles /
        // retires unconditionally without setting `any_decrypted`.
        db.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM native_probe_deliveries", [])
            .unwrap();
        let wrong_key = crate::crypto::SecretBox::from_key_material(&"22".repeat(32)).unwrap();
        let legit_wrong_key = make_delivery(NativeProvider::Grok, "wrong-key-delivering", "wk1");
        let (wk_ct, wk_nonce) = wrong_key
            .encrypt(
                &["native_notification", &legit_wrong_key.event_key],
                &serde_json::to_vec(&legit_wrong_key).unwrap(),
            )
            .unwrap();
        insert_raw(
            &legit_wrong_key.event_key,
            NativeProvider::Grok,
            "delivering",
            &wk_ct,
            &wk_nonce,
            10,
            stale,
        );
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO native_probe_deliveries(event_key,provider,event_json,ciphertext,nonce,status,created_at,updated_at)
                 VALUES('struct-sibling-deliv','grok','{}',X'ABCD',NULL,'delivering',9,?1)",
                [stale],
            )
            .unwrap();
        let valid_pending = make_delivery(NativeProvider::Grok, "grok-valid-pending", "vp1");
        insert_good(&valid_pending, "pending", 11, 11);
        assert!(db.recover_interrupted_native_deliveries(None).is_err());
        assert_eq!(check_row("struct-sibling-deliv"), ("unknown".into(), true));
        assert_eq!(
            check_row("wrong-key-delivering"),
            ("delivering".into(), false),
            "wrong key delivering row must not be wiped via an unrelated pending row or structurally corrupt sibling"
        );

        db.conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM native_probe_deliveries WHERE event_key='wrong-key-delivering'",
                [],
            )
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(&format!(
                "INSERT INTO native_probe_deliveries(event_key,provider,event_json,ciphertext,nonce,status,created_at,updated_at)
                 VALUES('struct-deliv-null-nonce','grok','{{}}',X'ABCD',NULL,'delivering',1,{stale}),
                       ('struct-deliv-text-ct','grok','{{}}','not-a-blob',X'000000000000000000000000','delivering',2,{stale}),
                       ('struct-deliv-int-nonce','grok','{{}}',X'ABCD',42,'delivering',3,{stale}),
                       ('struct-deliv-real-ct','grok','{{}}',3.14,X'000000000000000000000000','delivering',4,{stale}),
                       ('struct-deliv-bad-nonce-len','grok','{{}}',X'ABCD',X'010203','delivering',5,{stale});
                 INSERT INTO probe_notification_deliveries(event_key,channel,status,outcome_json,attempts,created_ms,updated_ms)
                 VALUES('native:struct-deliv-null-nonce','bark','sent','{{\"sent\":true,\"skipped\":false,\"status\":\"sent\"}}',1,1,1);"
            ))
            .unwrap();
        assert_eq!(db.recover_interrupted_native_deliveries(None).unwrap(), 5);
        assert_eq!(check_row("struct-deliv-null-nonce"), ("sent".into(), true));
        for key in [
            "struct-deliv-text-ct",
            "struct-deliv-int-nonce",
            "struct-deliv-real-ct",
            "struct-deliv-bad-nonce-len",
        ] {
            assert_eq!(check_row(key), ("unknown".into(), true));
        }

        // Mixed structurally corrupt + wrong-key `pending` rows when `limit < total pending`:
        // structurally corrupt row retires unconditionally while wrong-key row stays untouched and returns Err.
        let wrong_pending = make_delivery(NativeProvider::Claude, "claude-wrong-key-pend", "cwk1");
        let (cwk_ct, cwk_nonce) = wrong_key
            .encrypt(
                &["native_notification", &wrong_pending.event_key],
                &serde_json::to_vec(&wrong_pending).unwrap(),
            )
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO native_probe_deliveries(event_key,provider,event_json,ciphertext,nonce,status,created_at,updated_at)
                 VALUES('struct-pend-mixed-null','claude_code','{}',NULL,NULL,'pending',0,0)",
                [],
            )
            .unwrap();
        insert_raw(
            &wrong_pending.event_key,
            NativeProvider::Claude,
            "pending",
            &cwk_ct,
            &cwk_nonce,
            1,
            1,
        );
        assert!(db
            .pending_native_deliveries_with_retired(1, Some(NativeProvider::Claude))
            .is_err());
        assert_eq!(check_row("struct-pend-mixed-null"), ("failed".into(), true));
        assert_eq!(
            check_row("claude-wrong-key-pend"),
            ("pending".into(), false),
            "wrong key pending row must remain untouched alongside structurally corrupt row"
        );
        db.conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM native_probe_deliveries WHERE event_key='claude-wrong-key-pend'",
                [],
            )
            .unwrap();

        // Sole structurally corrupt `pending` rows (with NO decodable pending rows for that provider) retire cleanly.
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO native_probe_deliveries(event_key,provider,event_json,ciphertext,nonce,status,created_at,updated_at)
                 VALUES('struct-pend-null','claude_code','{}',NULL,NULL,'pending',1,1),
                       ('struct-pend-text','claude_code','{}','corrupt-text','bad-nonce','pending',2,2),
                       ('struct-pend-int-real','claude_code','{}',99,1.5,'pending',3,3),
                       ('struct-pend-short-nonce','claude_code','{}',X'ABCD',X'0200','pending',4,4);",
            )
            .unwrap();
        let (claude_struct_decoded, claude_struct_retired) = db
            .pending_native_deliveries_with_retired(10, Some(NativeProvider::Claude))
            .unwrap();
        assert!(claude_struct_decoded.is_empty());
        assert_eq!(claude_struct_retired, 4);
        for key in [
            "struct-pend-null",
            "struct-pend-text",
            "struct-pend-int-real",
            "struct-pend-short-nonce",
        ] {
            assert_eq!(check_row(key), ("failed".into(), true));
        }

        // Case 7: Encrypted JSON with mismatched payload `event_key` is retired as corrupt JSON.
        let mismatched_inner = make_delivery(NativeProvider::Grok, "other-inner-key", "m1");
        let (mm_ct, mm_nonce) = db
            .crypto
            .encrypt(
                &["native_notification", "outer-row-key"],
                &serde_json::to_vec(&mismatched_inner).unwrap(),
            )
            .unwrap();
        insert_raw(
            "outer-row-key",
            NativeProvider::Grok,
            "pending",
            &mm_ct,
            &mm_nonce,
            12,
            12,
        );
        let (decoded_after_mm, retired_mm) = db
            .pending_native_deliveries_with_retired(10, Some(NativeProvider::Grok))
            .unwrap();
        assert_eq!(retired_mm, 1);
        assert_eq!(decoded_after_mm.len(), 1);
        assert_eq!(decoded_after_mm[0].event_key, "grok-valid-pending");
        assert_eq!(check_row("outer-row-key"), ("failed".into(), true));
    }
}
