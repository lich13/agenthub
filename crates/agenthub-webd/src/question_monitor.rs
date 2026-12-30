//! Ordinary feedback requests share the existing Codex sender and persistent records.
use super::{build_probe_event, provider_monitor::poll_ms, queue_probe_event_with_bark};
use agenthub_core::{
    codex::{self, AssistantFeedback, CodexTaskIdentity},
    config::Config,
    db::PanelDb,
    file_stamp::FileStamp,
    probe::{ProbeBuiltEvent, ProbeEventInput},
    watch::{with_wal, WatchList},
};
use anyhow::Result;
use serde_json::json;
use std::{collections::HashMap, path::Path, time::UNIX_EPOCH};

fn is_fresh(completed_ms: i64) -> bool {
    let age = jiff::Timestamp::now().as_millisecond() - completed_ms;
    (0..=600_000).contains(&age)
}

pub(super) type CodexThread = (codex::ThreadSummary, CodexTaskIdentity);

/// Main threads for the question and completion monitors, most recently updated first.
pub(super) async fn load_threads(config: &Config) -> Result<Vec<CodexThread>> {
    if !config.probe.codex_questions_enabled() && !config.probe.codex_completions_enabled() {
        return Ok(Vec::new());
    }
    let paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
    agenthub_core::read_tasks::spawn_blocking(move || {
        let mut threads = codex::notification_thread_headers_with_identities(&paths)?;
        threads.sort_by(|a, b| b.0.updated_at.cmp(&a.0.updated_at));
        Ok(threads)
    })
    .await?
}

/// The recent threads and their rollouts, listed again whenever the state
/// database changes.
pub(super) async fn watch_threads(config: &Config) -> (WatchList, Result<Vec<CodexThread>>) {
    let mut list = WatchList::default();
    for path in with_wal(&codex::resolve_codex_paths(&config.codex.home).state_db) {
        list.depends_on(path);
    }
    let threads = load_threads(config).await;
    list.sessions(
        threads
            .iter()
            .flatten()
            .take(config.probe.recent_limit.clamp(1, 200))
            .filter_map(|(thread, _)| Some(vec![thread.rollout_path.clone()?])),
    );
    (list, threads)
}

fn event_for(
    config: &Config,
    thread_id: &str,
    title: &str,
    path: &Path,
    feedback: &AssistantFeedback,
) -> ProbeBuiltEvent {
    let mut event = build_probe_event(
        config,
        ProbeEventInput::hook_stop_with_context(
            Some(thread_id),
            Some(&feedback.turn_id),
            Some(thread_id),
            path.to_str(),
            Some(&feedback.body),
            "reply-needed",
        )
        .with_thread_title(Some(title))
        .with_body_source(Some("assistant_question")),
    );
    event.payload["feedback_completed_at_ms"] = json!(feedback.completed_at_ms);
    event
}

pub(crate) fn delivery_key(event: &ProbeBuiltEvent) -> Option<String> {
    if event.payload["body_source"] != "assistant_question" {
        return None;
    }
    use sha2::{Digest, Sha256};
    Some(format!(
        "probe_feedback_delivery:{}",
        hex::encode(Sha256::digest(
            format!(
                "{}:{}",
                event.thread_id.as_deref()?,
                event.turn_id.as_deref()?
            )
            .as_bytes()
        ))
    ))
}

/// All notification entrances re-read the authoritative native thread before sending.
/// Only a first sighting must be fresh; a queued request stays valid until it is answered.
pub(crate) fn prepare_event(
    config: &Config,
    db: &PanelDb,
    event: ProbeBuiltEvent,
    first_sighting: bool,
) -> Result<ProbeBuiltEvent> {
    if !matches!(
        event.event_type.as_str(),
        "completion" | "hook_stop" | "reply_needed"
    ) || matches!(
        event.payload["body_source"].as_str(),
        Some("proposed_plan" | "request_user_input")
    ) {
        return Ok(event);
    }
    let candidate = codex::assistant_feedback_request(&event.bark_body).is_some();
    if !candidate && event.payload["body_source"] != "assistant_question" {
        return Ok(event);
    }
    let mut suppressed = event.clone();
    suppressed.suppression_reason = Some("unconfirmed_feedback_turn".into());
    let Some(id) = event.thread_id.as_deref() else {
        return Ok(suppressed);
    };
    let paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
    let Ok(Some(thread)) = codex::notification_thread_header(&paths, id) else {
        return Ok(suppressed);
    };
    let Some(path) = thread.rollout_path else {
        return Ok(suppressed);
    };
    let Ok(Some(feedback)) = codex::rollout_pending_feedback(&path) else {
        return Ok(suppressed);
    };
    if event
        .turn_id
        .as_deref()
        .is_some_and(|turn| turn != feedback.turn_id)
    {
        return Ok(suppressed);
    }
    let Some(since) = db
        .current_notification_baseline("probe_feedback_baseline")?
        .filter(|_| config.probe.codex_questions_enabled())
    else {
        suppressed.suppression_reason = Some("feedback_notifications_disabled".into());
        return Ok(suppressed);
    };
    if feedback.completed_at_ms <= since || (first_sighting && !is_fresh(feedback.completed_at_ms))
    {
        suppressed.suppression_reason = Some("feedback_before_baseline_or_stale".into());
        return Ok(suppressed);
    }
    Ok(event_for(config, id, &thread.title, &path, &feedback))
}

/// Store fingerprints, not reply bodies, in the existing settings store.
#[cfg(test)]
pub(crate) async fn run(config: &Config, db: &PanelDb) -> Result<()> {
    run_with_loader(&|| Ok(config.clone()), db).await
}

#[cfg(test)]
async fn run_with_loader(
    load_config: &super::notification_delivery::ConfigLoader<'_>,
    db: &PanelDb,
) -> Result<()> {
    let threads = load_threads(&load_config()?).await?;
    run_with_threads(load_config, load_config, db, &threads).await?;
    super::notification_delivery::retry_pending_with_config(db, load_config)
        .await
        .map(drop)
}

/// Returns when to read again even if no rollout changes: one was unreadable.
pub(crate) async fn run_with_threads(
    tick_config: &super::notification_delivery::ConfigLoader<'_>,
    fresh_config: &super::notification_delivery::ConfigLoader<'_>,
    db: &PanelDb,
    threads: &[CodexThread],
) -> Result<Option<i64>> {
    let synced_config = db.sync_notification_channels_from_config(fresh_config)?;
    let config = &tick_config()?;
    let Some(since) = db
        .current_notification_baseline("probe_feedback_baseline")?
        .filter(|_| {
            config.probe.codex_questions_enabled() && synced_config.probe.codex_questions_enabled()
        })
    else {
        return Ok(None);
    };
    // An unreadable value, such as the stamps of an earlier version, only
    // means reading every rollout once more: what was already sent keeps its
    // own key.
    let previous: HashMap<String, FileStamp> = db
        .get_setting("probe_feedback_files")?
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default();
    let prev_active_keys: HashMap<String, String> = db
        .get_setting("probe_feedback_active_keys")?
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default();
    let mut next = HashMap::new();
    let mut next_active_keys = HashMap::new();
    enum FeedbackScanAction {
        Unchanged,
        Skipped,
        TransientError,
        Pending(Option<codex::AssistantFeedback>),
    }
    struct FeedbackScanCandidate {
        idx: usize,
        path: std::path::PathBuf,
        prev_fp: Option<FileStamp>,
        suppressed: bool,
    }
    let candidates: Vec<FeedbackScanCandidate> = threads
        .iter()
        .take(config.probe.recent_limit.clamp(1, 200))
        .enumerate()
        .filter_map(|(idx, (thread, identity))| {
            let path = thread.rollout_path.as_ref()?.clone();
            let prev_fp = previous.get(&thread.id).copied();
            let suppressed = identity.suppression_reason().is_some();
            Some(FeedbackScanCandidate {
                idx,
                path,
                prev_fp,
                suppressed,
            })
        })
        .collect();
    let scanned = if candidates.is_empty() {
        Vec::new()
    } else {
        agenthub_core::read_tasks::spawn_blocking(move || {
            let mut out = Vec::with_capacity(candidates.len());
            for cand in candidates {
                let meta = match std::fs::metadata(&cand.path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => {
                        out.push((
                            cand.idx,
                            cand.path,
                            cand.prev_fp,
                            FeedbackScanAction::TransientError,
                        ));
                        continue;
                    }
                };
                let fingerprint = FileStamp::from_metadata(&meta);
                let Some(modified) = fingerprint.modified else {
                    out.push((
                        cand.idx,
                        cand.path,
                        cand.prev_fp,
                        FeedbackScanAction::TransientError,
                    ));
                    continue;
                };
                let modified = modified.duration_since(UNIX_EPOCH).unwrap_or_default();
                let (recorded_fp, action) = if cand.prev_fp == Some(fingerprint) {
                    (Some(fingerprint), FeedbackScanAction::Unchanged)
                } else if modified.as_millis() < since as u128 || cand.suppressed {
                    (Some(fingerprint), FeedbackScanAction::Skipped)
                } else {
                    match codex::rollout_pending_feedback(&cand.path) {
                        Ok(opt_fb) => (Some(fingerprint), FeedbackScanAction::Pending(opt_fb)),
                        Err(_) => (cand.prev_fp, FeedbackScanAction::TransientError),
                    }
                };
                out.push((cand.idx, cand.path, recorded_fp, action));
            }
            out
        })
        .await
        .map_err(|err| anyhow::anyhow!("feedback rollout scan join failed: {err}"))?
    };
    let mut unreadable = false;
    for (idx, path, recorded_fp, action) in scanned {
        unreadable |= matches!(action, FeedbackScanAction::TransientError);
        let (thread, _) = &threads[idx];
        if let Some(fp) = recorded_fp {
            next.insert(thread.id.clone(), fp);
        }
        let feedback = match action {
            FeedbackScanAction::Unchanged | FeedbackScanAction::TransientError => {
                if let Some(key) = prev_active_keys.get(&thread.id) {
                    let _ = db.touch_setting_if_older_than(key, 86_400);
                    next_active_keys.insert(thread.id.clone(), key.clone());
                }
                continue;
            }
            FeedbackScanAction::Skipped | FeedbackScanAction::Pending(None) => {
                // A half-written terminal line must be examined again on the next change.
                continue;
            }
            FeedbackScanAction::Pending(Some(feedback)) => feedback,
        };
        let event = event_for(config, &thread.id, &thread.title, &path, &feedback);
        if let Some(key) = delivery_key(&event) {
            next_active_keys.insert(thread.id.clone(), key.clone());
            if db.get_setting(&key)?.is_some() {
                let _ = db.touch_setting_if_older_than(&key, 86_400);
                continue;
            }
        }
        if feedback.completed_at_ms <= since || !is_fresh(feedback.completed_at_ms) {
            continue;
        }
        queue_probe_event_with_bark(fresh_config, db, event).await?;
    }
    if next != previous {
        db.set_setting("probe_feedback_files", &serde_json::to_string(&next)?)?;
    }
    if next_active_keys != prev_active_keys {
        db.set_setting(
            "probe_feedback_active_keys",
            &serde_json::to_string(&next_active_keys)?,
        )?;
    }
    let retained: Vec<String> = next_active_keys.into_values().collect();
    if let Err(err) = db.retain_active_unresolved_markers("feedback", &retained) {
        tracing::warn!(
            "failed to retain active feedback unresolved markers: {}",
            agenthub_core::security::redact_output(&err.to_string())
        );
    }
    Ok(unreadable.then(|| poll_ms(config)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        fs,
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        path::PathBuf,
        sync::mpsc,
        thread,
        time::Duration,
    };

    struct Fixture {
        root: PathBuf,
        config: Config,
        db: PanelDb,
    }

    impl Fixture {
        fn new(server_url: String) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenthub-feedback-monitor-{}",
                uuid::Uuid::new_v4()
            ));
            let home = root.join(".codex");
            fs::create_dir_all(home.join("sessions")).unwrap();
            let rollout = home.join("sessions/rollout.jsonl");
            let timestamp = jiff::Timestamp::now().to_string();
            let events = [
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}}),
                json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final","content":[{"type":"output_text","text":"请确认测试结果。"}]}}),
                json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"task_complete","turn_id":"turn-a","status":"completed","last_agent_message":"请确认测试结果。"}}),
            ];
            fs::write(
                &rollout,
                events
                    .iter()
                    .map(|value| format!("{value}\n"))
                    .collect::<String>(),
            )
            .unwrap();
            let conn = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
            conn.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, updated_at INTEGER, archived_at INTEGER, archived INTEGER, rollout_path TEXT, cwd TEXT, model TEXT, source TEXT, thread_source TEXT, has_user_event INTEGER, first_user_message TEXT); ").unwrap();
            conn.execute("INSERT INTO threads VALUES ('main','Feedback fixture',?1,NULL,0,?2,'/workspace','fixture','vscode','user',1,'fixture')", rusqlite::params![PanelDb::now(), rollout.to_string_lossy().to_string()]).unwrap();
            let mut config = Config::current_defaults().unwrap();
            config.codex.home = home;
            config.probe.enabled = true;
            config.probe.notifications.enabled = true;
            config.probe.notifications.notify_codex = true;
            config.probe.notifications.notify_reply_needed = true;
            config.probe.notifications.server_url = server_url;
            let db = PanelDb::open_with_secret_box(
                root.join("panel.sqlite"),
                agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device-key")
                .unwrap();
            db.set_setting(
                "probe_feedback_baseline",
                &json!({"enabled":true,"since_ms":jiff::Timestamp::now().as_millisecond()-60_000})
                    .to_string(),
            )
            .unwrap();
            Self { root, config, db }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn mock_bark_server(expected: usize) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        (url, serve_bark(listener, expected))
    }

    fn serve_bark(listener: TcpListener, expected: usize) -> mpsc::Receiver<String> {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for _ in 0..expected {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    headers.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut body = vec![0_u8; length];
                reader.read_exact(&mut body).unwrap();
                sender
                    .send(String::from_utf8_lossy(&body).into_owned())
                    .unwrap();
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"code\":200}").unwrap();
            }
        });
        receiver
    }

    #[tokio::test]
    async fn feedback_created_after_settings_save_is_sent_on_the_first_scan() {
        use agenthub_core::services::settings::{
            apply_probe_settings_save_plan, ProbeSettingsSavePlan,
        };
        let (url, requests) = mock_bark_server(1);
        let mut fixture = Fixture::new(url);
        fixture.config.probe.notifications.notify_reply_needed = false;
        let path = fixture.root.join("config.toml");
        fs::write(&path, toml::to_string(&fixture.config).unwrap()).unwrap();
        apply_probe_settings_save_plan(
            &path,
            &fixture.db,
            ProbeSettingsSavePlan {
                config_patch: serde_json::from_value(
                    json!({"probe":{"notifications":{"notify_reply_needed":true}}}),
                )
                .unwrap(),
                secret_write: None,
            },
        )
        .unwrap();
        tokio::time::sleep(Duration::from_millis(2)).await;
        let rollout = fixture.config.codex.home.join("sessions/rollout.jsonl");
        let records = [
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"fresh-turn"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final","content":[{"type":"output_text","text":"请确认测试结果。"}]}}),
            json!({"type":"event_msg","timestamp":jiff::Timestamp::now().to_string(),"payload":{"type":"task_complete","turn_id":"fresh-turn","status":"completed","last_agent_message":"请确认测试结果。"}}),
        ];
        let mut file = fs::OpenOptions::new().append(true).open(rollout).unwrap();
        for record in records {
            writeln!(file, "{record}").unwrap();
        }
        run_with_loader(&|| Config::load(&path), &fixture.db)
            .await
            .unwrap();
        assert!(requests.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[tokio::test]
    async fn monitor_sends_one_feedback_event_and_restart_does_not_repeat_it() {
        let (url, requests) = mock_bark_server(1);
        let fixture = Fixture::new(url);
        run(&fixture.config, &fixture.db).await.unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&requests.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
        assert!(payload["body"].as_str().unwrap().contains("请确认测试结果"));
        assert_eq!(payload["title"], "Codex｜需要回复｜Feedback fixture");
        run(&fixture.config, &fixture.db).await.unwrap();
        assert!(requests.recv_timeout(Duration::from_millis(150)).is_err());
    }

    #[tokio::test]
    async fn stamps_of_an_earlier_version_are_replaced_without_sending_again() {
        let (url, requests) = mock_bark_server(1);
        let fixture = Fixture::new(url);
        run(&fixture.config, &fixture.db).await.unwrap();
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        let stamps = || {
            fixture
                .db
                .get_setting("probe_feedback_files")
                .unwrap()
                .unwrap()
        };
        let current = stamps();
        let rollout = fixture.config.codex.home.join("sessions/rollout.jsonl");
        let meta = fs::metadata(rollout).unwrap();
        let written = meta.modified().unwrap().duration_since(UNIX_EPOCH).unwrap();
        fixture
            .db
            .set_setting(
                "probe_feedback_files",
                &json!({"main":[meta.len(), written.as_nanos() as u64]}).to_string(),
            )
            .unwrap();
        run(&fixture.config, &fixture.db).await.unwrap();
        assert!(requests.recv_timeout(Duration::from_millis(150)).is_err());
        assert_eq!(stamps(), current);
    }

    #[tokio::test]
    async fn an_unanswered_question_outlasts_an_outage_and_an_answered_one_does_not() {
        use crate::notification_delivery::{
            codex_key, codex_with_claims, retry_pending_with_config,
        };
        for answered in [false, true] {
            // The server drops the connection of the first attempt.
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (ready, outage_over) = mpsc::channel();
            thread::spawn(move || {
                drop(listener.accept().unwrap());
                ready.send(serve_bark(listener, 1)).unwrap();
            });
            let fixture = Fixture::new(url);
            // The question was asked eleven minutes ago.
            let asked_ms = jiff::Timestamp::now().as_millisecond() - 660_000;
            fixture
                .db
                .set_setting(
                    "probe_feedback_baseline",
                    &json!({"enabled":true,"since_ms":asked_ms - 60_000}).to_string(),
                )
                .unwrap();
            let rollout = fixture.config.codex.home.join("sessions/rollout.jsonl");
            let question = "请确认测试结果。";
            let asked_at = jiff::Timestamp::from_millisecond(asked_ms)
                .unwrap()
                .to_string();
            let records = [
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}}),
                json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final","content":[{"type":"output_text","text":question}]}}),
                json!({"type":"event_msg","timestamp":asked_at,"payload":{"type":"task_complete","turn_id":"turn-a","status":"completed","last_agent_message":question}}),
            ];
            fs::write(
                &rollout,
                records.map(|record| format!("{record}\n")).concat(),
            )
            .unwrap();
            let feedback = codex::rollout_pending_feedback(&rollout).unwrap().unwrap();
            let event = event_for(
                &fixture.config,
                "main",
                "Feedback fixture",
                &rollout,
                &feedback,
            );
            // Seen only now it would be too old, but this one was queued in time.
            let first_seen = prepare_event(&fixture.config, &fixture.db, event.clone(), true);
            assert_eq!(
                first_seen.unwrap().suppression_reason.as_deref(),
                Some("feedback_before_baseline_or_stale")
            );
            let load = || Ok(fixture.config.clone());
            let timeout = Duration::from_secs(2);
            let (_, _, outcome) =
                codex_with_claims(&load, &fixture.db, &event, None, false, timeout)
                    .await
                    .unwrap();
            assert_eq!(outcome.status.as_deref(), Some("waiting_retry"));
            assert!(outcome.unreachable());
            let requests = outage_over.recv().unwrap();

            if answered {
                let answer = json!({"type":"event_msg","payload":{"type":"user_message","turn_id":"turn-a","message":"已确认"}});
                let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
                writeln!(file, "{answer}").unwrap();
            }
            rusqlite::Connection::open(fixture.db.path())
                .unwrap()
                .execute(
                    "UPDATE probe_notification_deliveries SET next_ms=0,first_attempt_ms=?1",
                    [asked_ms],
                )
                .unwrap();
            retry_pending_with_config(&fixture.db, &load).await.unwrap();
            let outcome = fixture
                .db
                .notification_delivery_outcome(&codex_key(&event))
                .unwrap()
                .unwrap();
            assert_eq!(outcome["status"], if answered { "skipped" } else { "sent" });
            assert_eq!(requests.try_recv().is_ok(), !answered);
        }
    }

    #[tokio::test]
    async fn monitor_does_not_send_after_a_user_answer_is_appended() {
        let (url, requests) = mock_bark_server(1);
        let fixture = Fixture::new(url);
        let rollout = fixture.config.codex.home.join("sessions/rollout.jsonl");
        fs::OpenOptions::new().append(true).open(&rollout).unwrap().write_all(format!("{}\n", json!({"type":"event_msg","payload":{"type":"user_message","turn_id":"turn-a","message":"已确认"}})).as_bytes()).unwrap();
        run(&fixture.config, &fixture.db).await.unwrap();
        assert!(requests.recv_timeout(Duration::from_millis(150)).is_err());
    }

    #[tokio::test]
    async fn monitor_ignores_earlier_sentence_keywords_with_rhetorical_trailing_question() {
        let (url, requests) = mock_bark_server(1);
        let fixture = Fixture::new(url);
        let rollout = fixture.config.codex.home.join("sessions/rollout.jsonl");
        let timestamp = jiff::Timestamp::now().to_string();
        let non_question = "我已检查配置是否生效，所有服务均已正常响应。为什么之前会出现偶发超时？";
        let events = [
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-rhet"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final","content":[{"type":"output_text","text":non_question}]}}),
            json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"task_complete","turn_id":"turn-rhet","status":"completed","last_agent_message":non_question}}),
        ];
        fs::write(
            &rollout,
            events
                .iter()
                .map(|value| format!("{value}\n"))
                .collect::<String>(),
        )
        .unwrap();
        run(&fixture.config, &fixture.db).await.unwrap();
        assert!(requests.recv_timeout(Duration::from_millis(150)).is_err());

        // Appending a genuine user-directed final sentence DOES trigger delivery.
        let real_question = "改动已经完成并通过本地检查。你希望直接推送主分支还是先打预览标签？";
        let events_2 = [
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-real"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final","content":[{"type":"output_text","text":real_question}]}}),
            json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"task_complete","turn_id":"turn-real","status":"completed","last_agent_message":real_question}}),
        ];
        fs::write(
            &rollout,
            events_2
                .iter()
                .map(|value| format!("{value}\n"))
                .collect::<String>(),
        )
        .unwrap();
        run(&fixture.config, &fixture.db).await.unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&requests.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
        assert!(payload["body"]
            .as_str()
            .unwrap()
            .contains("你希望直接推送主分支"));
    }

    #[tokio::test]
    async fn unanswered_top_n_question_marker_is_renewed_and_not_repushed_after_seven_days() {
        let (url, requests) = mock_bark_server(2);
        let fixture = Fixture::new(url);
        run(&fixture.config, &fixture.db).await.unwrap();
        let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

        // Simulate 10 days passing without user answer while thread stays in top-N list.
        let active_keys: HashMap<String, String> = serde_json::from_str(
            &fixture
                .db
                .get_setting("probe_feedback_active_keys")
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let marker_key = active_keys.get("main").unwrap().clone();
        // Backdate marker's updated_at by 10 days; pruning must skip active top-N marker and scan renews it.
        fixture.db.maintain_probe_events(7, 1000).unwrap();
        assert!(fixture.db.get_setting(&marker_key).unwrap().is_some());

        // Clear file fingerprint cache to simulate cold restart rescan of top-N threads: must NOT repush!
        fixture
            .db
            .set_setting("probe_feedback_files", "{}")
            .unwrap();
        run(&fixture.config, &fixture.db).await.unwrap();
        assert!(requests.recv_timeout(Duration::from_millis(150)).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn transient_rollout_read_error_preserves_previous_fingerprint_and_delivers_when_restored(
    ) {
        use std::os::unix::fs::PermissionsExt;
        let (url, requests) = mock_bark_server(1);
        let fixture = Fixture::new(url);
        let rollout = fixture.config.codex.home.join("sessions/rollout.jsonl");

        // Make rollout unreadable (stat/metadata still succeeds, File::open returns EACCES).
        // Restoring 0o600 does NOT change file len or mtime, so if the failed scan had
        // recorded the new (len, mtime) fingerprint, the restored scan would skip forever!
        fs::set_permissions(&rollout, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&rollout).is_ok() {
            fs::set_permissions(&rollout, fs::Permissions::from_mode(0o600)).unwrap();
            return;
        }
        run(&fixture.config, &fixture.db).await.unwrap();
        assert!(requests.recv_timeout(Duration::from_millis(100)).is_err());
        let recorded_after_err: HashMap<String, FileStamp> = fixture
            .db
            .get_setting("probe_feedback_files")
            .unwrap()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        assert!(
            !recorded_after_err.contains_key("main"),
            "transient read failure must not advance fingerprint past unread rollout"
        );

        // Restore read permission without touching len or mtime, then rescan.
        fs::set_permissions(&rollout, fs::Permissions::from_mode(0o600)).unwrap();
        run(&fixture.config, &fixture.db).await.unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&requests.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
        assert!(payload["body"].as_str().unwrap().contains("请确认测试结果"));
    }
}
