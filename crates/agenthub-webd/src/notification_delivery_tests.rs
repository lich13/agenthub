use super::*;
use crate::api::test_support::{spawn_http_server_on, TestHttpRequest, TestHttpResponse};
use agenthub_core::{
    db::{NewProbeEvent, NOTIFICATION_LIFETIME_MS, NOTIFICATION_SOURCE_WAIT_MS},
    native_probe::{NativeProvider, NativeTurnEvent},
    platform::PlatformKind,
};
use reqwest::{Method, StatusCode};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
};

const TOKEN: &str = "fixture-bark-device-key";
const BODY: &str = "这是虚构完成正文。\n中文、换行与标点应完整到达。";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

async fn native(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    delivery: &NativeDelivery,
    timeout: Duration,
) -> Result<ProbeBarkOutcome> {
    let prepared = prepare_native(load_config, db, delivery).await?;
    super::native(load_config, db, &prepared, timeout).await
}

async fn current(config: &Config, db: &PanelDb, candidate: &Candidate) -> bool {
    source_state(config, db, &mut candidate.clone(), true).await == SourceState::Current
}

async fn retry_pending(config: &Config, db: &PanelDb) -> Result<()> {
    retry_pending_with_config(db, &|| Ok(config.clone()))
        .await
        .map(drop)
}

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    body: Vec<u8>,
    delay: Duration,
    headers: Vec<(String, String)>,
}

impl Reply {
    fn json(status: StatusCode, value: Value) -> Self {
        Self {
            status,
            body: serde_json::to_vec(&value).unwrap(),
            delay: Duration::ZERO,
            headers: Vec::new(),
        }
    }

    fn bark() -> Self {
        Self::json(StatusCode::OK, json!({"code":200}))
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

#[derive(Clone)]
struct CapturedRequest {
    method: Method,
    uri: String,
    body: Value,
}

#[derive(Default)]
struct RequestGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct ServerState {
    reply: Mutex<Reply>,
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<CapturedRequest>>,
    request_gate: Mutex<Option<Arc<RequestGate>>>,
}

struct LoopbackServer {
    url: String,
    state: Arc<ServerState>,
    task: tokio::task::JoinHandle<()>,
}

async fn capture_request(state: Arc<ServerState>, request: TestHttpRequest) -> TestHttpResponse {
    let body = request.json();
    state.requests.lock().unwrap().push(CapturedRequest {
        method: request.method,
        uri: request.uri,
        body,
    });
    let request_gate = state.request_gate.lock().unwrap().take();
    if let Some(gate) = request_gate {
        gate.entered.notify_one();
        gate.release.notified().await;
    }
    let reply = state
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| state.reply.lock().unwrap().clone());
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    TestHttpResponse {
        status: reply.status,
        headers: reply.headers,
        body: reply.body,
    }
}

impl LoopbackServer {
    async fn new(reply: Reply) -> Self {
        let state = Arc::new(ServerState {
            reply: Mutex::new(reply),
            replies: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            request_gate: Mutex::new(None),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handler_state = state.clone();
        let task = spawn_http_server_on(listener, move |req| {
            capture_request(handler_state.clone(), req)
        });
        Self { url, state, task }
    }

    fn reply(&self, reply: Reply) {
        *self.state.reply.lock().unwrap() = reply;
    }

    fn replies(&self, replies: Vec<Reply>) {
        *self.state.replies.lock().unwrap() = replies.into();
    }

    fn gate_next_request(&self) -> Arc<RequestGate> {
        let gate = Arc::new(RequestGate::default());
        *self.state.request_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn requests(&self) -> Vec<CapturedRequest> {
        self.state.requests.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.state.requests.lock().unwrap().len()
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Fixture {
    root: PathBuf,
    rollout: PathBuf,
    config: Config,
    db: PanelDb,
    bark: LoopbackServer,
    /// Codex still has the thread open.
    _writer_lock: fs::File,
}

impl Fixture {
    async fn new() -> Self {
        let bark = LoopbackServer::new(Reply::bark()).await;
        let root = std::env::temp_dir().join(format!(
            "agenthub-channel-delivery-{}",
            uuid::Uuid::new_v4()
        ));
        let home = root.join("codex");
        fs::create_dir_all(home.join("sessions")).unwrap();
        let rollout = home.join("sessions/rollout.jsonl");
        let records = [
            json!({"type":"session_meta","payload":{"id":"fixture-main"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"fixture-turn"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":BODY}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"fixture-turn","status":"completed"}}),
        ];
        fs::write(
            &rollout,
            records
                .iter()
                .map(|value| format!("{value}\n"))
                .collect::<String>(),
        )
        .unwrap();
        fs::write(home.join("session_index.jsonl"), "").unwrap();
        fs::create_dir(home.join("thread-writer-locks")).unwrap();
        let writer_lock =
            fs::File::create(home.join("thread-writer-locks/fixture-main.lock")).unwrap();
        writer_lock.try_lock().unwrap();
        let connection = Connection::open(home.join("state_5.sqlite")).unwrap();
        connection.execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, name TEXT, title TEXT, source TEXT, thread_source TEXT,
                agent_path TEXT, rollout_path TEXT, updated_at INTEGER, archived_at INTEGER,
                archived INTEGER, cwd TEXT, model TEXT, has_user_event INTEGER, first_user_message TEXT
             );",
        ).unwrap();
        connection.execute(
            "INSERT INTO threads VALUES ('fixture-main','Fixture task','Fixture task','vscode','user',NULL,?1,?2,NULL,0,'/workspace/fixture','fixture',1,'fixture question')",
            params![rollout.to_str().unwrap(), PanelDb::now()],
        ).unwrap();
        drop(connection);
        let mut config = Config::for_platform_kind_with_home(PlatformKind::Linux, &root);
        config.codex.home = home;
        config.codex.workspace = root.join("workspace");
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.notify_codex = true;
        config.probe.notifications.notify_completion = true;
        config.probe.notifications.notify_grok = true;
        config.probe.notifications.notify_grok_completion = true;
        config.probe.notifications.notify_claude = true;
        config.probe.notifications.notify_claude_reply_needed = true;
        config.probe.notifications.server_url = bark.url.clone();
        let db = PanelDb::open_with_secret_box(
            root.join("panel.sqlite"),
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING, TOKEN.as_bytes())
            .unwrap();
        db.sync_notification_channels_from_config(&|| Ok(config.clone()))
            .unwrap();
        Self {
            root,
            rollout,
            config,
            db,
            bark,
            _writer_lock: writer_lock,
        }
    }

    fn connection(&self) -> Connection {
        Connection::open(self.db.path()).unwrap()
    }

    fn event_ms(&self) -> i64 {
        self.connection()
            .query_row(
                "SELECT activated_ms + 1 FROM probe_notification_channels WHERE channel='bark'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn request(&self) -> ProbeBarkRequest {
        ProbeBarkRequest {
            url: None,
            presentation: None,
            title: "完成 · 中文 fixture".into(),
            body: BODY.into(),
            dedupe_key: "fixture-event".into(),
        }
    }

    fn event(&self) -> ProbeBuiltEvent {
        ProbeBuiltEvent {
            kind: "completion".into(),
            event_type: "task_complete".into(),
            thread_id: Some("fixture-main".into()),
            turn_id: Some("fixture-turn".into()),
            title: "Fixture task".into(),
            message: "Fixture completion".into(),
            bark_title: "完成 · 中文 fixture".into(),
            bark_body: BODY.into(),
            dedupe_namespace: "fixture-completion".into(),
            dedupe_key: "fixture-event".into(),
            ttl_seconds: 3_600,
            source: "fixture-hook".into(),
            payload: json!({"body_source":"assistant_final","feedback_completed_at_ms":self.event_ms()}),
            suppression_reason: None,
        }
    }

    fn native_delivery(&self, provider: NativeProvider, kind: &str) -> NativeDelivery {
        NativeDelivery {
            event_key: format!("fixture-{}-{kind}", provider.as_str()),
            provider,
            session_key: "fixture-native-session".into(),
            thread_id: "fixture-native-thread".into(),
            title: "原生测试线程".into(),
            event: NativeTurnEvent {
                prompt_id: None,
                position: 3,
                turn_id: "fixture-native-turn".into(),
                kind: kind.into(),
                body: BODY.into(),
                timestamp_ms: self.event_ms(),
                background: false,
            },
        }
    }

    fn due_now(&self, key: &str) {
        self.connection()
            .execute(
                "UPDATE probe_notification_deliveries SET next_ms=0 WHERE event_key=?1",
                [key],
            )
            .unwrap();
    }

    /// Moves a time of the delivery into the past.
    fn age(&self, key: &str, field: &str, by_ms: i64) {
        let past = Timestamp::now().as_millisecond() - by_ms;
        let set = if field.starts_with('$') {
            format!("outcome_json=json_set(outcome_json,'{field}',?1)")
        } else {
            format!("{field}=?1")
        };
        let changed = self
            .connection()
            .execute(
                &format!("UPDATE probe_notification_deliveries SET {set} WHERE event_key=?2"),
                params![past, key],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    /// Counted attempts and requests of the delivery.
    fn attempts(&self, key: &str) -> (usize, usize) {
        self.connection()
            .query_row(
                "SELECT chunk_attempts,attempts FROM probe_notification_deliveries WHERE event_key=?1",
                [key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    fn reopen(&self) -> PanelDb {
        PanelDb::open_with_secret_box(
            self.db.path(),
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap()
    }

    /// Stages completions of the fixture turn as if the service had stopped
    /// before their first send.
    fn stage_events<const N: usize>(&self, names: [&str; N]) -> [String; N] {
        names.map(|name| {
            let mut event = self.event();
            event.dedupe_key = name.into();
            let candidate = queued_candidate(
                &self.config,
                &self.db,
                Source::Codex {
                    original_body: None,
                    event: Box::new(event.clone()),
                    fingerprint: codex_fingerprint(&self.config, &event).unwrap(),
                },
                self.request(),
                self.event_ms(),
            )
            .unwrap();
            let key = codex_key(&event);
            let payload = serde_json::to_value(&candidate).unwrap();
            assert!(self
                .db
                .stage_notification_delivery(&key, candidate.event_ms, &payload)
                .unwrap());
            key
        })
    }

    fn status(&self, key: &str) -> String {
        self.connection().query_row(
            "SELECT status FROM probe_notification_deliveries WHERE channel='bark' AND event_key=?1",
            [key],
            |row| row.get(0),
        ).unwrap()
    }

    fn assert_payload_cleared(&self, key: &str) {
        let cleared = self.connection().query_row(
            "SELECT ciphertext IS NULL AND nonce IS NULL FROM probe_notification_deliveries WHERE channel='bark' AND event_key=?1",
            [key],
            |row| row.get::<_, bool>(0),
        ).unwrap();
        assert!(cleared);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn bark_posts_the_complete_chinese_body_without_exposing_the_key_in_outcomes() {
    let fixture = Fixture::new().await;
    let request = fixture.request();
    let outcome = crate::bark::send_chunk(
        &fixture.config,
        TOKEN.as_bytes(),
        &request,
        &request.body,
        0,
        1,
        "fixture-request",
        1,
        REQUEST_TIMEOUT,
    )
    .await;
    assert!(outcome.sent && !outcome.skipped);
    assert_eq!(outcome.http_status, Some(200));
    assert_eq!(outcome.request_count, 1);
    let requests = fixture.bark.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, Method::POST);
    assert_eq!(requests[0].uri, "/push");
    assert_eq!(requests[0].body["device_key"], TOKEN);
    assert_eq!(requests[0].body["body"], BODY);
    assert_eq!(requests[0].body["title"], request.title);
    let serialized = serde_json::to_string(&outcome).unwrap();
    assert!(!serialized.contains(TOKEN));
    assert!(!serialized.contains(BODY));
}

#[tokio::test]
async fn bark_respects_enablement_secret_and_legacy_dedupe_before_sending() {
    for suppression in ["disabled", "missing-secret", "legacy-dedupe"] {
        let mut fixture = Fixture::new().await;
        if suppression == "disabled" {
            fixture.config.probe.notifications.enabled = false;
        }
        if suppression == "missing-secret" {
            fixture
                .db
                .set_setting(PROBE_BARK_DEVICE_KEY_SETTING, "")
                .unwrap();
        }
        let (_, _, bark) = codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &fixture.event(),
            None,
            suppression == "legacy-dedupe",
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(bark.skipped && !bark.sent, "{suppression}");
        assert_eq!(fixture.bark.count(), 0, "{suppression}");
    }
}

fn assert_same_outcome(actual: &ProbeBarkOutcome, expected: &ProbeBarkOutcome, case: &str) {
    // Debug output also covers the fields that are never serialized.
    assert_eq!(format!("{actual:?}"), format!("{expected:?}"), "{case}");
}

fn queued_deliveries(fixture: &Fixture) -> i64 {
    fixture
        .connection()
        .query_row(
            "SELECT count(*) FROM probe_notification_deliveries",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn codex_skips_known_before_staging_keep_their_outcomes_and_queue_nothing() {
    let event_switch = || ProbeBarkOutcome::skipped("event_switch_disabled", true, false, false);
    for (case, expected) in [
        (
            "channel",
            ProbeBarkOutcome::skipped("notifications_disabled", false, true, false),
        ),
        (
            "channel-and-event",
            ProbeBarkOutcome::skipped("notifications_disabled", false, false, false),
        ),
        ("probe", event_switch()),
        ("provider", event_switch()),
        ("event", event_switch()),
        ("error-monitor", event_switch()),
        (
            "legacy-dedupe",
            ProbeBarkOutcome::skipped("dedupe", true, true, true),
        ),
    ] {
        let mut fixture = Fixture::new().await;
        let mut event = fixture.event();
        let probe = &mut fixture.config.probe;
        match case {
            "channel" => probe.notifications.enabled = false,
            "channel-and-event" => {
                probe.notifications.enabled = false;
                probe.notifications.notify_completion = false;
            }
            "probe" => probe.enabled = false,
            "provider" => probe.notifications.notify_codex = false,
            "event" => probe.notifications.notify_completion = false,
            "error-monitor" => {
                probe.error_monitor.enabled = false;
                event.payload["scan_source"] = json!("logs_2-turn-error");
            }
            "legacy-dedupe" => {}
            _ => unreachable!(),
        }
        let (_, _, outcome) = codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &event,
            None,
            case == "legacy-dedupe",
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert_same_outcome(&outcome, &expected, case);
        assert_eq!(queued_deliveries(&fixture), 0, "{case}");
        assert_eq!(fixture.bark.count(), 0, "{case}");
    }
}

#[tokio::test]
async fn codex_skips_decided_while_staging_keep_the_dedupe_outcome() {
    let dedupe = ProbeBarkOutcome::skipped("dedupe", true, true, true);

    let fixture = Fixture::new().await;
    let event = fixture.event();
    let load_config = || Ok(fixture.config.clone());
    let (fb_first, claimed_first, first) = codex_with_claims(
        &load_config,
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(fb_first && claimed_first && first.sent);
    let (fb_rep, claimed_rep, repeated) = codex_with_claims(
        &load_config,
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(fb_rep && !claimed_rep);
    assert_same_outcome(&repeated, &dedupe, "existing delivery");
    assert_eq!(queued_deliveries(&fixture), 1);
    assert_eq!(fixture.bark.count(), 1);

    let mut fixture = Fixture::new().await;
    for enabled in [false, true] {
        fixture.config.probe.notifications.enabled = enabled;
        fixture
            .db
            .sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
            .unwrap();
    }
    let mut event = fixture.event();
    event.payload["feedback_completed_at_ms"] = json!(fixture.event_ms() - 60_000);
    let (_, _, before_baseline) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_same_outcome(&before_baseline, &dedupe, "before baseline");
    assert_eq!(queued_deliveries(&fixture), 0);
    assert_eq!(fixture.bark.count(), 0);
}

#[tokio::test]
async fn a_staged_codex_delivery_keeps_its_rollout_proof_for_the_retry_source_check() {
    let fixture = Fixture::new().await;
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error":"fixture transient failure"}),
    ));
    let event = fixture.event();
    let key = codex_key(&event);
    let (_, claimed, first) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(claimed);
    assert_eq!(first.status.as_deref(), Some("waiting_retry"));
    fixture.due_now(&key);
    let mut queued = fixture.db.due_notification_deliveries(10).unwrap();
    assert_eq!(queued.len(), 1);
    let candidate: Candidate = serde_json::from_value(queued.remove(0).payload).unwrap();
    let Source::Codex {
        fingerprint: Some(proof),
        ..
    } = &candidate.source
    else {
        panic!("a staged Codex delivery must carry its rollout proof");
    };
    let rollout = fs::read(&fixture.rollout).unwrap();
    assert_eq!(
        proof.identity,
        native_probe::file_identity(&fixture.rollout).unwrap()
    );
    assert_eq!(proof.length, rollout.len() as u64);
    assert_eq!(proof.digest, hex::encode(Sha256::digest(&rollout)));
    assert!(current(&fixture.config, &fixture.db, &candidate).await);
    fixture.bark.reply(Reply::bark());
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.status(&key), "sent");
    assert_eq!(fixture.bark.count(), 2);
}

#[tokio::test]
async fn concurrent_codex_entrances_send_bark_once_and_reopening_does_not_replay() {
    let fixture = Fixture::new().await;
    let event = fixture.event();
    let load_config = || Ok(fixture.config.clone());
    let gate = fixture.bark.gate_next_request();
    let overlap = async {
        tokio::time::timeout(REQUEST_TIMEOUT, gate.entered.notified())
            .await
            .expect("first delivery reached the endpoint");
        let result = codex_with_claims(
            &load_config,
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await;
        gate.release.notify_one();
        result
    };
    let (first, second) = tokio::join!(
        codex_with_claims(
            &load_config,
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT
        ),
        overlap,
    );
    let (_, first_claimed, first_bark) = first.unwrap();
    assert!(first_claimed && first_bark.sent);
    let (_, second_claimed, concurrent) = second.unwrap();
    assert!(!second_claimed);
    assert!(!concurrent.sent && concurrent.skipped);
    assert_eq!(concurrent.reason.as_deref(), Some("dedupe"));
    assert_eq!(fixture.bark.count(), 1);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    let (_, dup_claimed, duplicate) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &reopened,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(!dup_claimed);
    assert!(duplicate.sent || duplicate.skipped);
    retry_pending(&fixture.config, &reopened).await.unwrap();
    assert_eq!(fixture.bark.count(), 1);
}

#[tokio::test]
async fn an_initial_lease_claimed_elsewhere_stays_retrying_at_repeated_entrances() {
    let fixture = Fixture::new().await;
    let event = fixture.event();
    let key = codex_key(&event);
    let candidate = queued_candidate(
        &fixture.config,
        &fixture.db,
        Source::Codex {
            original_body: None,
            event: Box::new(event.clone()),
            fingerprint: codex_fingerprint(&fixture.config, &event).unwrap(),
        },
        fixture.request(),
        fixture.event_ms(),
    )
    .unwrap();
    assert!(fixture
        .db
        .stage_notification_delivery(
            &key,
            candidate.event_ms,
            &serde_json::to_value(&candidate).unwrap(),
        )
        .unwrap());
    let other_entrance = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    let lease = other_entrance
        .claim_notification_delivery(&key)
        .unwrap()
        .unwrap();
    assert_eq!((lease.chunk_index, lease.chunk_attempts), (0, 1));
    let stored = fixture
        .db
        .notification_delivery_outcome(&key)
        .unwrap()
        .expect("the first in-flight attempt must expose its durable status");
    let outcomes = [
        serde_json::from_value::<ProbeBarkOutcome>(stored).unwrap(),
        process(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &key,
            &candidate,
            REQUEST_TIMEOUT,
            false,
        )
        .await
        .unwrap(),
        codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap()
        .2,
    ];
    for outcome in outcomes {
        assert_eq!(outcome.status.as_deref(), Some("retrying"));
        assert!(!outcome.sent && !outcome.skipped);
        assert_eq!(outcome.attempts, 1);
        assert_eq!(outcome.request_count, 1);
        assert_eq!(outcome.chunk_count, 1);
        assert_eq!(outcome.confirmed_chunks, 0);
        assert!(outcome.next_retry_ms.is_none());
    }
    assert_eq!(fixture.status(&key), "delivering");
    assert_eq!(fixture.bark.count(), 0);
}

#[tokio::test]
async fn bark_reenable_baseline_skips_old_codex_and_native_events() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.notifications.enabled = false;
    fixture
        .db
        .sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    fixture.config.probe.notifications.enabled = true;
    fixture
        .db
        .sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let mut event = fixture.event();
    event.payload["feedback_completed_at_ms"] = json!(fixture.event_ms() - 60_000);
    let (_, _, bark) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(bark.skipped && !bark.sent);
    let mut delivery = fixture.native_delivery(NativeProvider::Grok, "completion");
    delivery.event.timestamp_ms = fixture.event_ms() - 60_000;
    let bark = native(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &delivery,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(bark.skipped && !bark.sent);
    assert_eq!(fixture.bark.count(), 0);
}

#[tokio::test]
async fn bark_native_events_require_live_claude_evidence_and_do_not_replay() {
    for (provider, kind) in [
        (NativeProvider::Grok, "completion"),
        (NativeProvider::Claude, "reply_needed"),
    ] {
        let fixture = Fixture::new().await;
        let grok_root = fixture.root.join("grok");
        let _env_guard =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let mut delivery = fixture.native_delivery(provider, kind);
        if provider == NativeProvider::Grok {
            let stream = crate::api::test_support::write_grok_notification_fixture(
                &grok_root,
                kind,
                BODY,
                fixture.event_ms(),
            )
            .streams
            .remove(0);
            delivery.event = stream.events[0].clone();
            delivery.event_key = stream.event_key(&delivery.event);
            delivery.thread_id = stream.id;
            delivery.session_key = stream.session_key;
        }
        let bark = native(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &delivery,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        if provider == NativeProvider::Claude {
            assert!(!bark.sent && !bark.skipped);
            assert_eq!(bark.status.as_deref(), Some("waiting_retry"));
            assert_eq!(
                fixture.bark.count(),
                0,
                "unverified synthetic identities must not send"
            );
            continue;
        }
        assert!(bark.sent);
        let requests = fixture.bark.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].body["body"], BODY);
        assert!(requests[0].body["title"].as_str().unwrap().contains(
            if provider == NativeProvider::Claude {
                "Claude Code"
            } else {
                "Grok"
            }
        ));
        let reopened = PanelDb::open_with_secret_box(
            fixture.db.path(),
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        let duplicate = native(
            &|| Ok(fixture.config.clone()),
            &reopened,
            &delivery,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(duplicate.sent || duplicate.skipped);
        assert_eq!(fixture.bark.count(), 1);
    }
}

#[tokio::test]
async fn grok_retry_rechecks_read_errors_recovery_and_obsolete_turns() {
    for resolution in ["recover", "changed", "unreadable"] {
        let fixture = Fixture::new().await;
        let grok_root = fixture.root.join("grok");
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok_root)]).await;
        let stream = crate::api::test_support::write_grok_notification_fixture(
            &grok_root,
            "completion",
            BODY,
            fixture.event_ms(),
        )
        .streams
        .remove(0);
        let mut delivery = fixture.native_delivery(NativeProvider::Grok, "completion");
        delivery.event = stream.events[0].clone();
        delivery.event_key = stream.event_key(&delivery.event);
        delivery.thread_id = stream.id;
        delivery.session_key = stream.session_key;
        let key = format!("native:{}", delivery.event_key);
        fixture.bark.reply(Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"fixture transient failure"}),
        ));
        let first = native(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &delivery,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(first.http_status, Some(503));
        let path = grok_root
            .join("sessions/workspace")
            .join(&delivery.thread_id)
            .join("events.jsonl");
        let saved = path.with_extension("saved");
        fs::rename(&path, &saved).unwrap();
        fs::create_dir(&path).unwrap();
        fixture.due_now(&key);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(fixture.status(&key), "pending");
        assert_eq!(fixture.attempts(&key), (1, 1));
        assert_eq!(fixture.bark.count(), 1);
        if resolution == "unreadable" {
            fixture.age(&key, "$.source_since_ms", NOTIFICATION_SOURCE_WAIT_MS);
        } else {
            fs::remove_dir(&path).unwrap();
            fs::rename(&saved, &path).unwrap();
            if resolution == "changed" {
                writeln!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{}", json!({"type":"turn_started","session_id":delivery.thread_id,"session_relationship":"primary","ts":fixture.event_ms()+1000})).unwrap();
            }
        }
        fixture.bark.reply(Reply::bark());
        fixture.due_now(&key);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        let expected = match resolution {
            "recover" => "sent",
            "changed" => "skipped",
            _ => "failed",
        };
        assert_eq!(fixture.status(&key), expected);
        assert_eq!(
            fixture.bark.count(),
            if resolution == "recover" { 2 } else { 1 }
        );
        fixture.due_now(&key);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(
            fixture.bark.count(),
            if resolution == "recover" { 2 } else { 1 }
        );
    }
}

#[tokio::test]
async fn invalid_bark_acknowledgement_is_retried_and_recovers_after_restart() {
    let fixture = Fixture::new().await;
    let mut invalid = Reply::bark();
    invalid.body = b"fixture-invalid-json".to_vec();
    fixture.bark.reply(invalid);
    let event = fixture.event();
    let key = codex_key(&event);
    let (_, _, outcome) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(!outcome.sent && !outcome.skipped);
    assert_eq!(outcome.reason.as_deref(), Some("response_decode"));
    assert_eq!(outcome.status.as_deref(), Some("waiting_retry"));
    assert_eq!(fixture.status(&key), "pending");
    fixture.bark.reply(Reply::bark());
    fixture.due_now(&key);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    retry_pending(&fixture.config, &reopened).await.unwrap();
    assert_eq!(fixture.bark.count(), 2);
    assert_eq!(fixture.status(&key), "sent");
    fixture.assert_payload_cleared(&key);
    let requests = fixture.bark.requests();
    assert_eq!(requests[0].body["id"], requests[1].body["id"]);
}

#[tokio::test]
async fn explicit_transient_failures_are_retried_across_restart_until_the_lifetime_ends() {
    for status in [408, 429, 500, 502, 503, 504] {
        let fixture = Fixture::new().await;
        fixture.bark.reply(Reply::json(
            StatusCode::from_u16(status).unwrap(),
            json!({"error":"fixture temporary rejection"}),
        ));
        let event = fixture.event();
        assert!(codex_fingerprint(&fixture.config, &event)
            .unwrap()
            .is_some());
        let key = codex_key(&event);
        let (_, _, first) = codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(!first.sent && !first.skipped);
        assert_eq!(first.http_status, Some(status));
        assert_eq!(fixture.status(&key), "pending");
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(fixture.bark.count(), 1);
        for attempt in 2..=5 {
            fixture.due_now(&key);
            let reopened = fixture.reopen();
            retry_pending(&fixture.config, &reopened).await.unwrap();
            assert_eq!(fixture.bark.count(), attempt);
            assert_eq!(fixture.status(&key), "pending");
        }
        fixture.due_now(&key);
        fixture.age(&key, "first_attempt_ms", NOTIFICATION_LIFETIME_MS);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(fixture.status(&key), "failed");
        fixture.assert_payload_cleared(&key);
        fixture.due_now(&key);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        let (_, dup_claimed, duplicate) = codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(!dup_claimed && !duplicate.sent && duplicate.skipped);
        assert_eq!(duplicate.reason.as_deref(), Some("dedupe"));
        assert_eq!(fixture.status(&key), "failed");
        assert_eq!(fixture.bark.count(), 5);
        let requests = fixture.bark.requests();
        let id = requests[0].body["id"].as_str().unwrap();
        assert!(!id.is_empty());
        assert!(requests.iter().all(|request| request.body["id"] == id));
        for private in [TOKEN, BODY, "fixture-main", "fixture-event"] {
            assert!(!id.contains(private));
        }
    }
}

#[tokio::test]
async fn a_successful_bark_retry_updates_the_existing_business_event() {
    let fixture = Fixture::new().await;
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error":"fixture rejection"}),
    ));
    let event = fixture.event();
    let key = codex_key(&event);
    let (_, _, bark) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(!bark.sent && !bark.skipped);
    fixture
        .db
        .record_probe_event(NewProbeEvent {
            kind: "completion",
            thread_id: Some("fixture-main"),
            title: Some("Fixture task"),
            message: Some("Fixture completion"),
            dedupe_key: Some("fixture-event"),
            source: "fixture-hook",
            payload: json!({"notification_event_key":key,"bark":bark}),
        })
        .unwrap();
    fixture.bark.reply(Reply::bark());
    fixture.due_now(&key);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    retry_pending(&fixture.config, &reopened).await.unwrap();
    assert_eq!(fixture.bark.count(), 2);
    assert_eq!(fixture.status(&key), "sent");
    fixture.assert_payload_cleared(&key);
    let (count, payload) = fixture
        .connection()
        .query_row(
            "SELECT count(*),payload_json FROM probe_events WHERE dedupe_key='fixture-event'",
            [],
            |row| Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap();
    assert_eq!(count, 1);
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["bark"]["sent"], true);
    assert!(!payload.to_string().contains(TOKEN));
}

#[tokio::test]
async fn retry_rechecks_source_identity_fingerprint_provider_event_and_channel_switches() {
    for change in [
        "transcript",
        "rewritten",
        "replaced",
        "identity",
        "provider",
        "event",
        "channel",
        "target",
        "secret",
    ] {
        let mut fixture = Fixture::new().await;
        fixture.bark.reply(Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"fixture rejection"}),
        ));
        let event = fixture.event();
        let key = codex_key(&event);
        let (_, _, outcome) = codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(!outcome.sent);
        fixture.due_now(&key);
        match change {
            "transcript" => writeln!(fs::OpenOptions::new().append(true).open(&fixture.rollout).unwrap(), "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"next-fixture-turn"}})).unwrap(),
            "rewritten" => fs::write(&fixture.rollout, "{}\n").unwrap(),
            "replaced" => {
                let bytes = fs::read(&fixture.rollout).unwrap();
                fs::rename(&fixture.rollout, fixture.rollout.with_extension("previous")).unwrap();
                fs::write(&fixture.rollout, bytes).unwrap();
            }
            "target" => fixture.config.probe.notifications.server_url = format!("{}/different-target", fixture.bark.url),
            "secret" => fixture.db.set_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING, b"fixture-replacement-device-key").unwrap(),
            "identity" => {
                Connection::open(fixture.config.codex.home.join("state_5.sqlite")).unwrap().execute("DELETE FROM threads WHERE id='fixture-main'", []).unwrap();
            }
            "provider" => fixture.config.probe.notifications.notify_codex = false,
            "event" => fixture.config.probe.notifications.notify_completion = false,
            "channel" => fixture.config.probe.notifications.enabled = false,
            _ => unreachable!(),
        }
        fixture.bark.reply(Reply::bark());
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(fixture.bark.count(), 1, "{change}");
        assert_eq!(fixture.status(&key), "skipped", "{change}");
        fixture.assert_payload_cleared(&key);
    }
}

#[tokio::test]
async fn retry_batch_reloads_configuration_after_an_earlier_request_has_started() {
    for change in ["target", "channel", "provider", "event"] {
        let fixture = Fixture::new().await;
        let replacement = LoopbackServer::new(Reply::bark()).await;
        fixture.bark.reply(Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"fixture rejection"}),
        ));
        let mut keys = Vec::new();
        for dedupe_key in ["fixture-first-event", "fixture-second-event"] {
            let mut event = fixture.event();
            event.dedupe_key = dedupe_key.into();
            let key = codex_key(&event);
            let (_, _, outcome) = codex_with_claims(
                &|| Ok(fixture.config.clone()),
                &fixture.db,
                &event,
                None,
                false,
                REQUEST_TIMEOUT,
            )
            .await
            .unwrap();
            assert_eq!(outcome.status.as_deref(), Some("waiting_retry"));
            fixture.due_now(&key);
            keys.push(key);
        }
        assert_eq!(fixture.bark.count(), 2);
        fixture.bark.reply(Reply::bark());
        let gate = fixture.bark.gate_next_request();
        let live_config = Mutex::new(fixture.config.clone());
        let load_config = || Ok(live_config.lock().unwrap().clone());
        let update_config = async {
            tokio::time::timeout(REQUEST_TIMEOUT, gate.entered.notified())
                .await
                .expect("the first queued retry must reach the original endpoint");
            {
                let mut config = live_config.lock().unwrap();
                match change {
                    "target" => config.probe.notifications.server_url = replacement.url.clone(),
                    "channel" => config.probe.notifications.enabled = false,
                    "provider" => config.probe.notifications.notify_codex = false,
                    "event" => config.probe.notifications.notify_completion = false,
                    _ => unreachable!(),
                }
            }
            gate.release.notify_one();
        };
        let (result, ()) = tokio::join!(
            retry_pending_with_config(&fixture.db, &load_config),
            update_config
        );
        result.unwrap();
        assert_eq!(fixture.bark.count(), 3, "{change}");
        assert_eq!(replacement.count(), 0, "{change}");
        let mut statuses: Vec<_> = keys.iter().map(|key| fixture.status(key)).collect();
        statuses.sort();
        assert_eq!(statuses, ["sent", "skipped"], "{change}");
    }
}

#[tokio::test]
async fn first_delivery_reads_live_configuration_after_claiming_before_http() {
    for change in ["target", "channel", "provider", "event"] {
        let fixture = Fixture::new().await;
        let replacement = LoopbackServer::new(Reply::bark()).await;
        let event = fixture.event();
        let key = codex_key(&event);
        let load_config = || {
            let mut config = fixture.config.clone();
            // Observe the committed claim from an independent reader: production
            // configuration loaders do not re-enter the PanelDb transaction.
            let claimed = fixture.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM probe_notification_deliveries
                 WHERE channel='bark' AND event_key=?1 AND status='delivering')",
                [&key],
                |row| row.get::<_, bool>(0),
            )?;
            if claimed {
                match change {
                    "target" => config.probe.notifications.server_url = replacement.url.clone(),
                    "channel" => config.probe.notifications.enabled = false,
                    "provider" => config.probe.notifications.notify_codex = false,
                    "event" => config.probe.notifications.notify_completion = false,
                    _ => unreachable!(),
                }
            }
            Ok(config)
        };
        let (_, _, outcome) = codex_with_claims(
            &load_config,
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(outcome.skipped && !outcome.sent, "{change}");
        assert_eq!(fixture.bark.count(), 0, "{change}");
        assert_eq!(replacement.count(), 0, "{change}");
        fixture.assert_payload_cleared(&key);
    }
}

#[tokio::test]
async fn retry_reloads_configuration_after_source_validation_before_sending() {
    for change in ["target", "channel", "provider", "event", "home"] {
        let fixture = Fixture::new().await;
        let replacement = LoopbackServer::new(Reply::bark()).await;
        let event = fixture.event();
        let key = codex_key(&event);
        let candidate = queued_candidate(
            &fixture.config,
            &fixture.db,
            Source::Codex {
                original_body: None,
                event: Box::new(event.clone()),
                fingerprint: codex_fingerprint(&fixture.config, &event).unwrap(),
            },
            fixture.request(),
            fixture.event_ms(),
        )
        .unwrap();
        assert!(current(&fixture.config, &fixture.db, &candidate).await);
        assert!(fixture
            .db
            .stage_notification_delivery(
                &key,
                candidate.event_ms,
                &serde_json::to_value(&candidate).unwrap(),
            )
            .unwrap());
        let mut changed_config = fixture.config.clone();
        match change {
            "target" => changed_config.probe.notifications.server_url = replacement.url.clone(),
            "channel" => changed_config.probe.notifications.enabled = false,
            "provider" => changed_config.probe.notifications.notify_codex = false,
            "event" => changed_config.probe.notifications.notify_completion = false,
            "home" => changed_config.codex.home = fixture.root.join("replacement-codex"),
            _ => unreachable!(),
        }
        let initial_config = Mutex::new(Some(fixture.config.clone()));
        let load_config = || {
            Ok(initial_config
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| changed_config.clone()))
        };
        let outcome = process(
            &load_config,
            &fixture.db,
            &key,
            &candidate,
            REQUEST_TIMEOUT,
            true,
        )
        .await
        .unwrap();
        assert!(outcome.skipped && !outcome.sent, "{change}");
        assert_eq!(outcome.status.as_deref(), Some("skipped"), "{change}");
        assert_eq!(fixture.bark.count(), 0, "{change}");
        assert_eq!(replacement.count(), 0, "{change}");
        assert_eq!(fixture.status(&key), "skipped");
        fixture.assert_payload_cleared(&key);
    }
}

#[tokio::test]
async fn timeout_retries_only_the_unconfirmed_request_after_restart() {
    let fixture = Fixture::new().await;
    let mut delayed = Reply::bark();
    delayed.delay = Duration::from_secs(1);
    fixture.bark.reply(delayed);
    let event = fixture.event();
    let key = codex_key(&event);
    let (_, _, outcome) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        Duration::from_millis(100),
    )
    .await
    .unwrap();
    assert!(!outcome.sent && !outcome.skipped);
    assert_eq!(outcome.reason.as_deref(), Some("timeout"));
    assert_eq!(outcome.status.as_deref(), Some("waiting_retry"));
    assert!(outcome.http_status.is_none());
    assert_eq!(outcome.request_count, 1);
    assert_eq!(fixture.bark.count(), 1);
    assert_eq!(fixture.status(&key), "pending");
    fixture.bark.reply(Reply::bark());
    fixture.due_now(&key);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    retry_pending(&fixture.config, &reopened).await.unwrap();
    assert_eq!(fixture.status(&key), "sent");
    fixture.assert_payload_cleared(&key);
    let requests = fixture.bark.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body["id"], requests[1].body["id"]);
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &reopened,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(fixture.bark.count(), 2);
}

#[tokio::test]
async fn permanent_http_and_apns_rejections_never_enter_retry_queue() {
    let mut cases: Vec<Reply> = [400, 401, 403, 404, 413, 425, 501, 599]
        .into_iter()
        .map(|status| Reply::json(StatusCode::from_u16(status).unwrap(), json!({"code":200})))
        .collect();
    for reason in ["BadDeviceToken", "Unregistered", "DeviceTokenNotForTopic"] {
        cases.push(Reply::json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"code":500,"message":format!("{reason} {TOKEN}")}),
        ));
    }
    for reply in cases {
        let fixture = Fixture::new().await;
        fixture.bark.reply(reply);
        let event = fixture.event();
        let key = codex_key(&event);
        let (_, _, outcome) = codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(!outcome.sent && !outcome.skipped);
        assert_eq!(outcome.status.as_deref(), Some("failed"));
        assert_eq!(fixture.status(&key), "failed");
        fixture.assert_payload_cleared(&key);
        let rendered = serde_json::to_string(&outcome).unwrap();
        assert!(!rendered.contains(TOKEN));
        assert!(!rendered.contains(&fixture.bark.url));
        fixture.due_now(&key);
        let reopened = PanelDb::open_with_secret_box(
            fixture.db.path(),
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        retry_pending(&fixture.config, &reopened).await.unwrap();
        assert_eq!(fixture.bark.count(), 1);
    }
}

#[tokio::test]
async fn bark_requires_both_a_successful_http_status_and_code_200() {
    for (status, body, sent, retryable, uncertain) in [
        (200, json!({"code":200}), true, false, false),
        (202, json!({"code":200}), true, false, false),
        (200, json!({"code":429}), false, true, false),
        (200, json!({"code":400}), false, false, false),
        (
            200,
            json!({"message":"fixture missing acknowledgement"}),
            false,
            true,
            true,
        ),
        (400, json!({"code":200}), false, false, false),
        (503, json!({"code":200}), false, true, false),
    ] {
        let fixture = Fixture::new().await;
        fixture
            .bark
            .reply(Reply::json(StatusCode::from_u16(status).unwrap(), body));
        let outcome = crate::bark::send_chunk(
            &fixture.config,
            TOKEN.as_bytes(),
            &fixture.request(),
            &fixture.request().body,
            0,
            1,
            "fixture-request",
            1,
            REQUEST_TIMEOUT,
        )
        .await;
        assert_eq!(
            (outcome.sent, outcome.retryable, outcome.uncertain),
            (sent, retryable, uncertain)
        );
        assert_eq!(outcome.http_status, Some(status));
        assert_eq!(fixture.bark.count(), 1);
    }
}

#[tokio::test]
async fn redirects_are_rejected_without_forwarding_the_device_key() {
    let fixture = Fixture::new().await;
    let destination = LoopbackServer::new(Reply::bark()).await;
    fixture.bark.reply(
        Reply::json(StatusCode::TEMPORARY_REDIRECT, json!({"code":200}))
            .header("Location", &format!("{}/push", destination.url)),
    );
    let outcome = crate::bark::send_chunk(
        &fixture.config,
        TOKEN.as_bytes(),
        &fixture.request(),
        &fixture.request().body,
        0,
        1,
        "fixture-request",
        1,
        REQUEST_TIMEOUT,
    )
    .await;
    assert!(!outcome.sent && !outcome.retryable);
    assert_eq!(outcome.reason.as_deref(), Some("redirect_rejected"));
    assert_eq!(fixture.bark.count(), 1);
    assert_eq!(destination.count(), 0);
    assert!(!serde_json::to_string(&outcome)
        .unwrap()
        .contains(&destination.url));
}

#[tokio::test]
async fn retry_after_headers_reach_the_persistent_schedule() {
    let fixture = Fixture::new().await;
    fixture.bark.reply(
        Reply::json(StatusCode::TOO_MANY_REQUESTS, json!({"code":429}))
            .header("Retry-After", "120"),
    );
    let before = jiff::Timestamp::now().as_millisecond();
    let (_, _, outcome) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &fixture.event(),
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    let after = jiff::Timestamp::now().as_millisecond();
    assert_eq!(outcome.status.as_deref(), Some("waiting_retry"));
    assert!((before + 120_000..=after + 120_000).contains(&outcome.next_retry_ms.unwrap()));
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.bark.count(), 1);
    // A delay past the delivery's lifetime ends it.
    fixture.bark.reply(
        Reply::json(StatusCode::TOO_MANY_REQUESTS, json!({"code":429}))
            .header("Retry-After", "7201"),
    );
    let mut late = fixture.event();
    late.dedupe_key = "fixture-late".into();
    let late = deliver_codex(&fixture, &late).await;
    assert_eq!(late.status.as_deref(), Some("failed"));

    let date = (jiff::Timestamp::now() + jiff::SignedDuration::from_secs(120))
        .strftime("%a, %d %b %Y %T +0000")
        .to_string();
    fixture.bark.reply(
        Reply::json(StatusCode::SERVICE_UNAVAILABLE, json!({"code":503}))
            .header("Retry-After", &date),
    );
    let outcome = crate::bark::send_chunk(
        &fixture.config,
        TOKEN.as_bytes(),
        &fixture.request(),
        &fixture.request().body,
        0,
        1,
        "fixture-request",
        1,
        REQUEST_TIMEOUT,
    )
    .await;
    assert!((118_000..=120_000).contains(&outcome.retry_after_ms.unwrap()));
}

#[tokio::test]
async fn incomplete_http_response_is_classified_without_leaking_transport_details() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut fixture = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.config.probe.notifications.server_url =
        format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 4096];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 512\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}").await.unwrap();
        socket.shutdown().await.unwrap();
    });
    let outcome = crate::bark::send_chunk(
        &fixture.config,
        TOKEN.as_bytes(),
        &fixture.request(),
        &fixture.request().body,
        0,
        1,
        "fixture-request",
        1,
        REQUEST_TIMEOUT,
    )
    .await;
    task.await.unwrap();
    assert!(!outcome.sent && outcome.retryable && outcome.uncertain);
    assert_eq!(outcome.reason.as_deref(), Some("response_read"));
    let rendered = serde_json::to_string(&outcome).unwrap();
    assert!(!rendered.contains(TOKEN));
    assert!(!rendered.contains(&fixture.config.probe.notifications.server_url));
}

#[tokio::test]
async fn refused_loopback_connection_is_retryable_and_has_only_a_safe_category() {
    let mut fixture = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    for path in ["", "certificate", "ssl", "dns", "certificate/ssl/dns"] {
        fixture.config.probe.notifications.server_url = format!("http://{address}/{path}");
        let outcome = crate::bark::send_chunk(
            &fixture.config,
            TOKEN.as_bytes(),
            &fixture.request(),
            &fixture.request().body,
            0,
            1,
            "fixture-request",
            1,
            REQUEST_TIMEOUT,
        )
        .await;
        assert!(
            !outcome.sent && outcome.retryable && !outcome.uncertain,
            "{path}"
        );
        assert_eq!(outcome.reason.as_deref(), Some("connection"), "{path}");
        assert_eq!(
            outcome.error_category.as_deref(),
            Some("connection"),
            "{path}"
        );
        let rendered = serde_json::to_string(&outcome).unwrap();
        assert!(!rendered.contains(TOKEN));
        assert!(!rendered.contains("127.0.0.1"));
        assert!(!rendered.contains(&fixture.config.probe.notifications.server_url));
    }
}

#[tokio::test]
async fn invalid_acknowledgements_end_unknown_with_the_lifetime_and_do_not_replay() {
    let fixture = Fixture::new().await;
    let mut invalid = Reply::bark();
    invalid.body = b"fixture invalid acknowledgement".to_vec();
    fixture.bark.reply(invalid);
    let event = fixture.event();
    let key = codex_key(&event);
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    for attempt in 2..=4 {
        fixture.due_now(&key);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(fixture.bark.count(), attempt);
        assert_eq!(fixture.status(&key), "pending");
    }
    fixture.due_now(&key);
    fixture.age(&key, "first_attempt_ms", NOTIFICATION_LIFETIME_MS);
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.status(&key), "unknown");
    fixture.assert_payload_cleared(&key);
    fixture.bark.reply(Reply::bark());
    fixture.due_now(&key);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    retry_pending(&fixture.config, &reopened).await.unwrap();
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &reopened,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(fixture.bark.count(), 4);
}

#[tokio::test]
async fn segmented_delivery_resumes_after_restart_without_repeating_confirmed_chunks() {
    let fixture = Fixture::new().await;
    fixture.bark.replies(vec![
        Reply::bark(),
        Reply::json(StatusCode::SERVICE_UNAVAILABLE, json!({"code":503})),
    ]);
    let mut event = fixture.event();
    event.bark_body = "甲\n乙\n丙".into();
    let key = codex_key(&event);
    // Simulate an already-encrypted pre-upgrade payload, including its saved chunks.
    let mut candidate = queued_candidate(
        &fixture.config,
        &fixture.db,
        Source::Codex {
            original_body: None,
            event: Box::new(event.clone()),
            fingerprint: codex_fingerprint(&fixture.config, &event).unwrap(),
        },
        fixture.request(),
        fixture.event_ms(),
    )
    .unwrap();
    candidate.request.body = event.bark_body.clone();
    candidate.legacy_chunks = Some(vec![
        "第 1/3 段\n\n甲\n".into(),
        "第 2/3 段\n\n乙\n".into(),
        "第 3/3 段\n\n丙".into(),
    ]);
    assert!(fixture
        .db
        .stage_notification_delivery(
            &key,
            candidate.event_ms,
            &serde_json::to_value(&candidate).unwrap()
        )
        .unwrap());
    // An upgrade can find a multi-part delivery staged long ago with no first attempt.
    let conn = rusqlite::Connection::open(fixture.db.path()).unwrap();
    conn.execute("UPDATE probe_notification_deliveries SET created_ms=created_ms-3600000 WHERE event_key=?1 AND first_attempt_ms IS NULL", [&key]).unwrap();
    drop(conn);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    retry_pending(&fixture.config, &reopened).await.unwrap();
    let first: ProbeBarkOutcome = serde_json::from_value(
        reopened
            .notification_delivery_outcome(&key)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first.status.as_deref(), Some("waiting_retry"));
    assert!(first.chunk_count >= 3);
    assert_eq!(first.confirmed_chunks, 1);
    assert_eq!(fixture.bark.count(), 2);
    fixture.due_now(&key);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    retry_pending(&fixture.config, &reopened).await.unwrap();
    let outcome = reopened
        .notification_delivery_outcome(&key)
        .unwrap()
        .unwrap();
    assert_eq!(outcome["status"], "sent");
    assert_eq!(outcome["confirmed_chunks"], first.chunk_count);
    assert_eq!(outcome["request_count"], first.chunk_count + 1);
    let requests = fixture.bark.requests();
    assert_eq!(requests.len(), first.chunk_count + 1);
    assert_ne!(requests[0].body["id"], requests[1].body["id"]);
    assert_eq!(requests[1].body["id"], requests[2].body["id"]);
    assert_eq!(requests[1].body["body"], requests[2].body["body"]);
    let confirmed: Vec<_> = requests
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 1)
        .map(|(_, request)| request)
        .collect();
    let reconstructed: String = confirmed
        .iter()
        .enumerate()
        .map(|(index, request)| {
            let prefix = format!("第 {}/{} 段\n\n", index + 1, first.chunk_count);
            request.body["body"]
                .as_str()
                .unwrap()
                .strip_prefix(&prefix)
                .unwrap()
        })
        .collect();
    assert_eq!(reconstructed, event.bark_body);
    let ids: std::collections::HashSet<_> = confirmed
        .iter()
        .map(|request| request.body["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), first.chunk_count);
    fixture.assert_payload_cleared(&key);
}

#[tokio::test]
async fn unrelated_append_only_records_do_not_cancel_a_valid_retry() {
    let fixture = Fixture::new().await;
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"code":503}),
    ));
    let event = fixture.event();
    let key = codex_key(&event);
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(&fixture.rollout)
            .unwrap(),
        "{}",
        json!({"type":"event_msg","payload":{"type":"token_count","turn_id":"fixture-turn"}})
    )
    .unwrap();
    fixture.bark.reply(Reply::bark());
    fixture.due_now(&key);
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.bark.count(), 2);
    assert_eq!(fixture.status(&key), "sent");
}

#[tokio::test]
async fn repeated_entrance_keeps_the_original_encrypted_message_and_identifier() {
    let fixture = Fixture::new().await;
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"code":503}),
    ));
    let mut event = fixture.event();
    let key = codex_key(&event);
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    event.bark_body = "fixture replacement body must not overwrite the queue".into();
    event.bark_title = "fixture replacement title".into();
    fixture.bark.reply(Reply::bark());
    fixture.due_now(&key);
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(
        fixture.bark.count(),
        1,
        "duplicate entrances leave retries to the monitor"
    );
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    let requests = fixture.bark.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body["body"], BODY);
    assert_eq!(requests[0].body, requests[1].body);
    assert_eq!(fixture.status(&key), "sent");
}

#[tokio::test]
async fn concurrent_retry_workers_claim_one_http_attempt() {
    let fixture = Fixture::new().await;
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"code":503}),
    ));
    let event = fixture.event();
    let key = codex_key(&event);
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    fixture.bark.reply(Reply::bark());
    fixture.due_now(&key);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    let (first, second) = tokio::join!(
        retry_pending(&fixture.config, &fixture.db),
        retry_pending(&fixture.config, &reopened)
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(fixture.bark.count(), 2);
    assert_eq!(fixture.status(&key), "sent");
}

#[tokio::test]
async fn a_real_pending_retry_contains_no_token_or_plaintext_message_in_the_database() {
    let fixture = Fixture::new().await;
    fixture.bark.reply(Reply::json(
        StatusCode::TOO_MANY_REQUESTS,
        json!({"error":TOKEN}),
    ));
    let event = fixture.event();
    let key = codex_key(&event);
    let (_, _, outcome) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(!serde_json::to_string(&outcome).unwrap().contains(TOKEN));
    assert!(!serde_json::to_string(&fixture.config)
        .unwrap()
        .contains(TOKEN));
    fixture.due_now(&key);
    let queued = fixture.db.due_notification_deliveries(100).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].payload["request"]["body"], BODY);
    assert!(!queued[0].payload.to_string().contains(TOKEN));
    for path in [
        fixture.db.path().to_path_buf(),
        fixture.db.path().with_extension("sqlite-wal"),
    ] {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => panic!("cannot read fixture database: {error}"),
        };
        for secret in [TOKEN, BODY] {
            assert!(!bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()));
        }
    }
}

fn ci_event(fixture: &Fixture) -> agenthub_core::github_ci::Event {
    serde_json::from_value(json!({
        "observed_ms": Timestamp::now().as_millisecond(),
        "account": {"id": 1, "login": "fixture"},
        "run": {
            "id": 42,
            "run_attempt": 1,
            "name": "CI",
            "head_branch": "main",
            "head_sha": "0123456789",
            "status": "completed",
            "conclusion": "success",
            "html_url": "https://example.invalid/actions/runs/42?attempt=1",
            "repository_id": 10,
            "repository_name": "fixture/repo",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:01:00Z"
        },
        "fixture_ms": fixture.event_ms()
    }))
    .unwrap()
}

fn store_ci(fixture: &Fixture, event: &agenthub_core::github_ci::Event) {
    fixture
        .db
        .set_setting(
            "github_ci_state",
            &json!({
                "snapshot": {"enabled": true, "account": event.account, "runs": [event.run]},
                "baseline_ms": event.observed_ms - 1000
            })
            .to_string(),
        )
        .unwrap();
}

#[tokio::test]
async fn github_ci_delivery_uses_run_link_and_deduplicates_after_restart() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.notifications.notify_github_ci = true;
    let event = ci_event(&fixture);
    store_ci(&fixture, &event);
    github_ci(&|| Ok(fixture.config.clone()), &fixture.db, event.clone())
        .await
        .unwrap();
    assert_eq!(fixture.bark.count(), 1);
    assert_eq!(fixture.bark.requests()[0].body["url"], event.run.html_url);
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    github_ci(&|| Ok(fixture.config.clone()), &reopened, event.clone())
        .await
        .unwrap();
    assert_eq!(fixture.bark.count(), 1);
    fixture.assert_payload_cleared(&event.key());
}
#[tokio::test]
async fn github_ci_retry_stops_after_disable_account_switch_or_new_attempt() {
    for change in ["disable", "account", "attempt", "reenable"] {
        let mut fixture = Fixture::new().await;
        fixture.config.probe.notifications.notify_github_ci = true;
        fixture.bark.reply(Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":503}),
        ));
        let event = ci_event(&fixture);
        store_ci(&fixture, &event);
        let key = event.key();
        github_ci(&|| Ok(fixture.config.clone()), &fixture.db, event.clone())
            .await
            .unwrap();
        assert_eq!(fixture.bark.count(), 1);
        fixture.due_now(&key);
        let mut next = event.clone();
        match change {
            "disable" => fixture.config.probe.notifications.notify_github_ci = false,
            "account" => next.account.id = 2,
            "attempt" => next.run.run_attempt = 2,
            "reenable" => next.observed_ms += 5000,
            _ => unreachable!(),
        }
        store_ci(&fixture, &next);
        retry_pending_with_config(&fixture.db, &|| Ok(fixture.config.clone()))
            .await
            .unwrap();
        assert_eq!(fixture.bark.count(), 1, "{change}");
        fixture.assert_payload_cleared(&key);
    }
}
#[test]
fn older_bark_payload_without_run_url_still_deserializes() {
    let request: ProbeBarkRequest =
        serde_json::from_value(json!({"title":"fixture","body":"fixture","dedupe_key":"fixture"}))
            .unwrap();
    assert!(request.url.is_none());
}

#[tokio::test]
async fn github_ci_batch_acknowledges_success_before_an_enqueue_failure() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.notifications.notify_github_ci = true;
    let first = ci_event(&fixture);
    let mut second = first.clone();
    second.run.id += 1;
    let events = vec![first.clone(), second.clone()];
    fixture
        .db
        .set_setting(
            "github_ci_state",
            &json!({
                "snapshot": {"enabled": true, "account": first.account, "runs": [first.run, second.run]},
                "baseline_ms": first.observed_ms - 1000,
                "pending": events
            })
            .to_string(),
        )
        .unwrap();
    fixture
        .connection()
        .execute_batch(&format!(
            "CREATE TRIGGER fail_ci_enqueue BEFORE INSERT ON probe_notification_deliveries
             WHEN NEW.event_key='{}'
             BEGIN SELECT RAISE(FAIL, 'fixture enqueue failure'); END;",
            second.key()
        ))
        .unwrap();
    assert!(
        crate::github_ci_monitor::deliver_events(&fixture.db, events, &|| Ok(fixture
            .config
            .clone()))
        .await
        .is_err()
    );
    let raw = fixture.db.get_setting("github_ci_state").unwrap().unwrap();
    let state: Value = serde_json::from_str(&raw).unwrap();
    let pending: Vec<agenthub_core::github_ci::Event> =
        serde_json::from_value(state["pending"].clone()).unwrap();
    assert_eq!(pending, vec![second]);
    assert_eq!(fixture.bark.count(), 1);
    fixture
        .connection()
        .execute_batch("DROP TRIGGER fail_ci_enqueue")
        .unwrap();
    crate::github_ci_monitor::deliver_events(&fixture.db, pending, &|| Ok(fixture.config.clone()))
        .await
        .unwrap();
    assert_eq!(fixture.bark.count(), 2);
    let raw = fixture.db.get_setting("github_ci_state").unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap()["pending"],
        json!([])
    );
}

#[tokio::test]
async fn synchronous_question_retry_survives_parallel_tools_but_stops_when_resolved() {
    for change in [
        "parallel",
        "answered",
        "cancelled",
        "new-turn",
        "context-switch",
    ] {
        let fixture = Fixture::new().await;
        let rows = [
            json!({"type":"session_meta","payload":{"id":"fixture-main"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"fixture-turn"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"fixture-question","arguments":json!({"questions":[{"id":"mode","question":"Fixture choice?"}]}).to_string()}}),
        ];
        fs::write(
            &fixture.rollout,
            rows.iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let mut event = fixture.event();
        event.kind = "reply_needed".into();
        event.event_type = "reply_needed".into();
        event.payload["body_source"] = json!("request_user_input");
        event.payload["call_id"] = json!("fixture-question");
        fixture.bark.reply(Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":503}),
        ));
        let key = codex_key(&event);
        let (_, _, first) = codex_with_claims(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            &event,
            None,
            false,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(first.status.as_deref(), Some("waiting_retry"));
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&fixture.rollout)
            .unwrap();
        for row in [
            json!({"type":"turn_context","payload":{"turn_id":"fixture-turn"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"exec","call_id":"parallel-tool"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"patch","call_id":"parallel-patch"}}),
        ] {
            writeln!(file, "{row}").unwrap();
        }
        let resolution = match change {
            "answered" => Some(
                json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"fixture-question","output":"fixture answer"}}),
            ),
            "cancelled" => Some(
                json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"fixture-turn"}}),
            ),
            "new-turn" => Some(
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"next-turn"}}),
            ),
            "context-switch" => {
                Some(json!({"type":"turn_context","payload":{"turn_id":"next-turn"}}))
            }
            _ => None,
        };
        if let Some(row) = resolution {
            writeln!(file, "{row}").unwrap();
        }
        fixture.due_now(&key);
        fixture.bark.reply(Reply::bark());
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(
            fixture.bark.count(),
            if change == "parallel" { 2 } else { 1 },
            "{change}"
        );
    }
}

async fn run_large_source_proof_keeps_retry_and_detects_rewrites(min_bytes: u64) {
    let fixture = Fixture::new().await;
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&fixture.rollout)
        .unwrap();
    let block = [vec![b' '; 65535], vec![b'\n']].concat();
    while file.metadata().unwrap().len() <= min_bytes {
        file.write_all(&block).unwrap();
    }
    let event = fixture.event();
    let proof = codex_fingerprint(&fixture.config, &event).unwrap().unwrap();
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"code":503}),
    ));
    let key = codex_key(&event);
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    fixture.due_now(&key);
    fixture.bark.reply(Reply::bark());
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.bark.count(), 2);
    let mut rewrite = fs::OpenOptions::new()
        .write(true)
        .open(&fixture.rollout)
        .unwrap();
    rewrite.seek(SeekFrom::Start(proof.length / 2)).unwrap();
    rewrite.write_all(b"x").unwrap();
    assert!(!same_source(&fixture.rollout, &proof).unwrap());
}

#[tokio::test]
async fn large_source_proof_keeps_retry_and_detects_rewrites() {
    run_large_source_proof_keeps_retry_and_detects_rewrites(256 * 1024).await;
}

#[tokio::test]
#[ignore]
async fn large_128_mib_source_proof_keeps_retry_and_detects_rewrites() {
    run_large_source_proof_keeps_retry_and_detects_rewrites(128 * 1024 * 1024).await;
}

#[tokio::test]
async fn explicit_bark_test_remains_available_when_probe_is_off() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.enabled = false;
    let path = fixture.root.join("config.toml");
    fs::write(&path, toml::to_string(&fixture.config).unwrap()).unwrap();
    let outcome = test(&path, &fixture.db).await.unwrap();
    assert!(outcome.sent);
    assert_eq!(fixture.bark.count(), 1);
    fixture.config.probe.notifications.enabled = false;
    fs::write(&path, toml::to_string(&fixture.config).unwrap()).unwrap();
    let outcome = test(&path, &fixture.db).await.unwrap();
    assert!(!outcome.sent && outcome.skipped);
    assert_eq!(fixture.bark.count(), 1);
}

#[tokio::test]
async fn an_explicit_test_ends_early_and_leaves_the_rest_of_the_queue_alone() {
    let fixture = Fixture::new().await;
    let unavailable = Reply::json(StatusCode::SERVICE_UNAVAILABLE, json!({"code":503}));
    let load = || Ok(fixture.config.clone());
    let staged = |key: &str, age_ms: i64| {
        let candidate = queued_candidate(
            &fixture.config,
            &fixture.db,
            Source::Test,
            fixture.request(),
            Timestamp::now().as_millisecond() - age_ms,
        )
        .unwrap();
        let payload = serde_json::to_value(&candidate).unwrap();
        assert!(fixture
            .db
            .stage_notification_delivery(key, Timestamp::now().as_millisecond(), &payload)
            .unwrap());
        candidate
    };
    fixture.bark.reply(unavailable.clone());
    let candidate = staged("test:attempts", 0);
    for expected in ["waiting_retry", "waiting_retry", "failed"] {
        fixture.due_now("test:attempts");
        let outcome = process(
            &load,
            &fixture.db,
            "test:attempts",
            &candidate,
            REQUEST_TIMEOUT,
            true,
        )
        .await
        .unwrap();
        assert_eq!(outcome.status.as_deref(), Some(expected));
    }
    fixture.assert_payload_cleared("test:attempts");
    // The monitor may pick up what a stopped job left, but sends it neither
    // late nor a fourth time.
    let asked = fixture.bark.count();
    staged("test:left", TEST_LIFETIME_MS);
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.status("test:left"), "failed");
    staged("test:interrupted", 0);
    for _ in 0..TEST_ATTEMPTS {
        fixture.due_now("test:interrupted");
        let lease = fixture
            .db
            .claim_notification_delivery("test:interrupted")
            .unwrap()
            .unwrap();
        fixture.db.begin_notification_send(&lease).unwrap().unwrap();
        fixture
            .connection()
            .execute(
                "UPDATE probe_notification_deliveries SET lease_until_ms=1 WHERE event_key='test:interrupted'",
                [],
            )
            .unwrap();
        fixture.db.due_notification_deliveries(10).unwrap();
        assert_eq!(fixture.status("test:interrupted"), "pending");
    }
    fixture.due_now("test:interrupted");
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.status("test:interrupted"), "unknown");
    fixture.assert_payload_cleared("test:interrupted");
    assert_eq!(fixture.bark.count(), asked);

    let [other] = fixture.stage_events(["fixture-other"]);
    let path = fixture.root.join("config.toml");
    fs::write(&path, toml::to_string(&fixture.config).unwrap()).unwrap();
    let asked = fixture.bark.count();
    fixture.bark.replies(vec![unavailable]);
    fixture.bark.reply(Reply::bark());
    let connection = fixture.connection();
    let hurry = async {
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            connection
                .execute(
                    "UPDATE probe_notification_deliveries SET next_ms=0 WHERE status='pending' AND event_key LIKE 'test:%'",
                    [],
                )
                .unwrap();
        }
    };
    let outcome = tokio::select! {
        outcome = test(&path, &fixture.db) => outcome.unwrap(),
        () = hurry => unreachable!(),
    };
    assert!(outcome.sent);
    assert_eq!(fixture.bark.count(), asked + 2);
    assert_eq!(fixture.status(&other), "pending");
    assert_eq!(fixture.attempts(&other), (0, 0));
}

#[tokio::test]
async fn one_failing_delivery_does_not_hold_back_the_rest_of_its_round() {
    let fixture = Fixture::new().await;
    let keys = fixture.stage_events(["fixture-first", "fixture-second"]);
    let loads = std::sync::atomic::AtomicUsize::new(0);
    // The round loads the configuration once itself; the next load is the
    // first delivery's.
    let load = || {
        let count = loads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        anyhow::ensure!(count != 1, "fixture configuration error");
        Ok(fixture.config.clone())
    };
    retry_pending_with_config(&fixture.db, &load).await.unwrap();
    assert_eq!(fixture.status(&keys[0]), "pending");
    assert_eq!(fixture.attempts(&keys[0]), (0, 0));
    assert_eq!(fixture.status(&keys[1]), "sent");
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.status(&keys[0]), "sent");
}

#[tokio::test]
async fn an_unreachable_server_ends_the_round_without_counting_the_rest() {
    let mut fixture = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reachable = std::mem::replace(
        &mut fixture.config.probe.notifications.server_url,
        format!("http://{}", listener.local_addr().unwrap()),
    );
    drop(listener);
    let keys = fixture.stage_events(["fixture-first", "fixture-second", "fixture-third"]);
    let attempts = |fixture: &Fixture| keys.each_ref().map(|key| fixture.attempts(key).0);
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(attempts(&fixture), [1, 0, 0]);
    let outcome = fixture.db.notification_delivery_outcome(&keys[0]).unwrap();
    assert_eq!(outcome.unwrap()["error_category"], "connection");
    // The next round goes on with the others.
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(attempts(&fixture), [1, 1, 0]);

    // A server that answers does not end the round.
    fixture.config.probe.notifications.server_url = reachable;
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"code":503}),
    ));
    let answered = fixture.stage_events(["fixture-fourth", "fixture-fifth"]);
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.bark.count(), 2);
    assert!(answered.iter().all(|key| fixture.attempts(key) == (1, 1)));
}

#[tokio::test]
async fn error_monitor_switch_stops_its_retry_without_disabling_other_codex_events() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.error_monitor.enabled = false;
    let ordinary = fixture.event();
    let mut error = ordinary.clone();
    error.dedupe_key = "fixture-error-event".into();
    error.payload["scan_source"] = json!("logs_2-turn-error");
    let (_, _, outcome) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &error,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(outcome.skipped && !outcome.sent);
    let (_, _, outcome) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &ordinary,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert!(outcome.sent);
    assert_eq!(fixture.bark.count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn transient_rollout_permission_error_keeps_codex_source_pending_until_restored() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new().await;
    fixture.bark.reply(Reply::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"code":503}),
    ));
    let event = fixture.event();
    let key = codex_key(&event);
    let (_, _, first) = codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        &event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(first.status.as_deref(), Some("waiting_retry"));

    let rollout_dir = fixture.rollout.parent().unwrap().to_path_buf();
    fs::set_permissions(&rollout_dir, fs::Permissions::from_mode(0o000)).unwrap();
    fixture.due_now(&key);
    fixture.bark.reply(Reply::bark());
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    fs::set_permissions(&rollout_dir, fs::Permissions::from_mode(0o755)).unwrap();

    // EACCES must keep the retry pending as codex_source_pending rather than permanently skipping!
    assert_eq!(fixture.status(&key), "pending");
    let pending_outcome = fixture
        .db
        .notification_delivery_outcome(&key)
        .unwrap()
        .unwrap();
    assert_eq!(
        pending_outcome["reason"].as_str(),
        Some("codex_source_pending")
    );
    assert_eq!(fixture.bark.count(), 1);

    // Once directory permissions recover, the retry succeeds and sends Bark!
    fixture.due_now(&key);
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
    assert_eq!(fixture.status(&key), "sent");
    assert_eq!(fixture.bark.count(), 2);
}

/// Ends the fixture turn the way Codex records it, which a proof taken after
/// the event needs.
fn end_fixture_turn(fixture: &Fixture) {
    let records = [
        json!({"type":"turn_context","payload":{"turn_id":"fixture-turn"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"fixture-turn","status":"completed"}}),
    ];
    let mut rollout = fs::OpenOptions::new()
        .append(true)
        .open(&fixture.rollout)
        .unwrap();
    for record in records {
        writeln!(rollout, "{record}").unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_codex_event_queued_without_a_proof_takes_one_once_its_rollout_is_readable() {
    use std::os::unix::fs::PermissionsExt;

    for next_turn in [false, true] {
        let fixture = Fixture::new().await;
        end_fixture_turn(&fixture);
        let rollout_dir = fixture.rollout.parent().unwrap().to_path_buf();
        let readable = |mode| {
            fs::set_permissions(&rollout_dir, fs::Permissions::from_mode(mode)).unwrap();
        };
        let proof = || {
            fixture.due_now(&codex_key(&fixture.event()));
            let mut due = fixture.db.due_notification_deliveries(10).unwrap();
            let candidate: Candidate = serde_json::from_value(due.remove(0).payload).unwrap();
            match candidate.source {
                Source::Codex { fingerprint, .. } => fingerprint.map(|proof| proof.length),
                _ => unreachable!(),
            }
        };
        fixture.bark.reply(Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":503}),
        ));
        readable(0o000);
        let event = fixture.event();
        let key = codex_key(&event);
        let first = deliver_codex(&fixture, &event).await;
        assert_eq!(first.status.as_deref(), Some("waiting_retry"));
        assert_eq!(proof(), None);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        let pending = fixture.db.notification_delivery_outcome(&key).unwrap();
        assert_eq!(pending.unwrap()["reason"], "codex_source_pending");
        assert_eq!(fixture.attempts(&key), (1, 1));
        readable(0o755);

        if next_turn {
            let started = json!({"type":"turn_context","payload":{"turn_id":"next-turn"}});
            let mut rollout = fs::OpenOptions::new()
                .append(true)
                .open(&fixture.rollout)
                .unwrap();
            writeln!(rollout, "{started}").unwrap();
        }
        fixture.due_now(&key);
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        if next_turn {
            assert_eq!(fixture.status(&key), "skipped");
            assert_eq!(fixture.bark.count(), 1);
            continue;
        }
        assert_eq!(fixture.bark.count(), 2);
        assert_eq!(proof(), Some(fs::metadata(&fixture.rollout).unwrap().len()));
        fixture.bark.reply(Reply::bark());
        retry_pending(&fixture.config, &fixture.db).await.unwrap();
        assert_eq!(fixture.status(&key), "sent");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_completion_released_after_hours_still_waits_for_an_unreadable_rollout() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new().await;
    end_fixture_turn(&fixture);
    let now = Timestamp::now().as_millisecond();
    let event = held_event(&fixture, now - native_probe::BACKGROUND_HOLD_CAP_MS - 1_000);
    let key = codex_key(&event);
    deliver_codex(&fixture, &event).await;
    assert_eq!(fixture.status(&key), "held");
    fixture.age(&key, "created_ms", native_probe::BACKGROUND_HOLD_CAP_MS);
    let rollout_dir = fixture.rollout.parent().unwrap().to_path_buf();
    fs::set_permissions(&rollout_dir, fs::Permissions::from_mode(0o000)).unwrap();
    for _ in 0..3 {
        monitor_tick(&fixture.config, &fixture.db).await;
        assert_eq!(fixture.status(&key), "pending");
        assert_eq!(fixture.attempts(&key), (0, 0));
        fixture.due_now(&key);
    }
    fs::set_permissions(&rollout_dir, fs::Permissions::from_mode(0o755)).unwrap();
    monitor_tick(&fixture.config, &fixture.db).await;
    assert_eq!(fixture.status(&key), "sent");
    assert_eq!(fixture.bark.count(), 1);
}

#[tokio::test]
async fn an_idle_reminder_ends_with_a_turn_that_an_api_error_ended() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.notifications.notify_claude_completion = true;
    let (_env_guard, projects) = claude_projects(&fixture).await;
    let error = json!({"type":"assistant","uuid":"error","parentUuid":"request","isApiErrorMessage":true,"message":{"role":"assistant","content":[{"type":"text","text":"Fixture API error"}],"stop_reason":"stop_sequence"}});
    let working = call("tool", "Bash", json!({"command":"true"}));
    for (name, records, expected) in [
        ("ended", vec![error.clone()], "skipped"),
        ("retried", vec![error, working.clone()], "pending"),
        ("unfinished", vec![working], "pending"),
    ] {
        let path = projects.join(format!("fixture/{name}.jsonl"));
        append(&path, name, prompt("prompt"));
        for record in records {
            append(&path, name, record);
        }
        let idle = json!({"hook_event_name":"Notification","notification_type":"idle_prompt","message":"Fixture idle"});
        claude_hook(
            &|| Ok(fixture.config.clone()),
            &fixture.db,
            hook(name, &path, "prompt", idle),
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        let (status, attempts): (String, usize) = fixture
            .connection()
            .query_row(
                "SELECT status,attempts FROM probe_notification_deliveries ORDER BY rowid DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, expected, "{name}");
        assert_eq!(attempts, usize::from(expected == "skipped"), "{name}");
    }
    assert_eq!(fixture.bark.count(), 0);
}

/// Retries every Claude hook notification that still waits for its transcript.
async fn retry_claude_hooks(fixture: &Fixture) {
    fixture
        .connection()
        .execute(
            "UPDATE probe_notification_deliveries SET next_ms=0 WHERE status='pending'",
            [],
        )
        .unwrap();
    retry_pending(&fixture.config, &fixture.db).await.unwrap();
}

/// Points Claude at an empty root inside the fixture and returns its projects.
async fn claude_projects(fixture: &Fixture) -> (crate::api::test_support::AsyncEnvGuard, PathBuf) {
    let claude_root = fixture.root.join("claude");
    let guard =
        crate::api::test_support::AsyncEnvGuard::set_many(&[("CLAUDE_CONFIG_DIR", &claude_root)])
            .await;
    let projects = agenthub_core::claude::ClaudePaths::default_for_user()
        .unwrap()
        .projects;
    fs::create_dir_all(projects.join("fixture")).unwrap();
    (guard, projects)
}

fn append(path: &Path, session: &str, mut record: Value) {
    record.as_object_mut().unwrap().extend(
        json!({"sessionId":session,"version":"2.1.322","cwd":"/fixture/project","timestamp":Timestamp::now().to_string()})
            .as_object()
            .unwrap()
            .clone(),
    );
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{record}").unwrap();
}

fn prompt(id: &str) -> Value {
    json!({"type":"user","uuid":"request","parentUuid":null,"promptId":id,"message":{"role":"user","content":"Fixture request"}})
}

fn plan() -> Value {
    json!({"plan":"Fixture plan\nShip the change"})
}

fn call(id: &str, name: &str, input: Value) -> Value {
    json!({"type":"assistant","uuid":id,"parentUuid":"request","message":{"role":"assistant","content":[{"type":"tool_use","id":id,"name":name,"input":input}],"stop_reason":"tool_use"}})
}

fn answer(id: &str) -> Value {
    json!({"type":"user","uuid":format!("{id}-result"),"parentUuid":id,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"Fixture answer"}]}})
}

fn hook(
    session: &str,
    path: &Path,
    prompt: &str,
    mut value: Value,
) -> crate::claude_hook::HookEvent {
    value.as_object_mut().unwrap().extend(
        json!({"session_id":session,"prompt_id":prompt,"transcript_path":path})
            .as_object()
            .unwrap()
            .clone(),
    );
    crate::claude_hook::parse(&value).unwrap().unwrap()
}

fn request() -> Value {
    json!({"hook_event_name":"PermissionRequest","tool_name":"ExitPlanMode","tool_input":plan()})
}

fn notice() -> Value {
    json!({"hook_event_name":"Notification","notification_type":"permission_prompt","message":"Fixture permission notice"})
}

#[tokio::test]
async fn plan_notice_and_permission_request_send_once_in_either_order_and_tools_keep_authorization()
{
    let fixture = Fixture::new().await;
    let (_env_guard, projects) = claude_projects(&fixture).await;
    let load = || Ok(fixture.config.clone());
    let sent = |index: usize, status: &str, text: &str| {
        let body = &fixture.bark.requests()[index].body;
        assert!(body["title"].as_str().unwrap().contains(status), "{body}");
        assert!(body["body"].as_str().unwrap().contains(text), "{body}");
    };

    // The PermissionRequest is sent first. Its notice arrives before the
    // transcript shows the plan call and is read again only after the user
    // answered the plan; it still belongs to the plan.
    let (session, path) = (
        "00000000-0000-4000-8000-000000000041",
        projects.join("fixture/request-first.jsonl"),
    );
    append(&path, session, prompt("prompt-a"));
    claude_hook(
        &load,
        &fixture.db,
        hook(session, &path, "prompt-a", request()),
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(fixture.bark.count(), 1);
    sent(0, "需要回复", "Fixture plan");
    claude_hook(
        &load,
        &fixture.db,
        hook(session, &path, "prompt-a", notice()),
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    append(&path, session, call("plan-a", "ExitPlanMode", plan()));
    append(&path, session, answer("plan-a"));
    retry_claude_hooks(&fixture).await;
    assert_eq!(fixture.bark.count(), 1);

    // The notice comes first while the plan waits and carries the plan; the
    // PermissionRequest of the same call sends nothing more.
    let (session, path) = (
        "00000000-0000-4000-8000-000000000042",
        projects.join("fixture/notice-first.jsonl"),
    );
    append(&path, session, prompt("prompt-b"));
    append(&path, session, call("plan-b", "ExitPlanMode", plan()));
    claude_hook(
        &load,
        &fixture.db,
        hook(session, &path, "prompt-b", notice()),
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(fixture.bark.count(), 2);
    sent(1, "需要回复", "Fixture plan");
    claude_hook(
        &load,
        &fixture.db,
        hook(session, &path, "prompt-b", request()),
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(fixture.bark.count(), 2);

    // After the plan was answered, a tool asking for permission in the same
    // prompt keeps a permission notice of its own, also when the notice
    // arrives before the transcript shows that call.
    let (session, path) = (
        "00000000-0000-4000-8000-000000000043",
        projects.join("fixture/tool-after-plan.jsonl"),
    );
    append(&path, session, prompt("prompt-c"));
    append(&path, session, call("plan-c", "ExitPlanMode", plan()));
    claude_hook(
        &load,
        &fixture.db,
        hook(session, &path, "prompt-c", request()),
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(fixture.bark.count(), 3);
    append(&path, session, answer("plan-c"));
    claude_hook(
        &load,
        &fixture.db,
        hook(session, &path, "prompt-c", notice()),
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    assert_eq!(fixture.bark.count(), 3);
    append(
        &path,
        session,
        call("bash-c", "Bash", json!({"command":"true"})),
    );
    retry_claude_hooks(&fixture).await;
    assert_eq!(fixture.bark.count(), 4);
    sent(3, "需要授权", "Fixture permission notice");

    // A notice whose call never shows up still reports the permission after
    // its wait, none of which counts as an attempt.
    let (session, path) = (
        "00000000-0000-4000-8000-000000000044",
        projects.join("fixture/unread-call.jsonl"),
    );
    append(&path, session, prompt("prompt-d"));
    claude_hook(
        &load,
        &fixture.db,
        hook(session, &path, "prompt-d", notice()),
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap();
    for _ in 0..5 {
        retry_claude_hooks(&fixture).await;
        assert_eq!(fixture.bark.count(), 4);
    }
    let waiting = fixture
        .db
        .due_notification_deliveries(10)
        .unwrap()
        .is_empty();
    assert!(waiting, "a pending source is only due again after a pause");
    let (key, attempts): (String, usize) = fixture
        .connection()
        .query_row(
            "SELECT event_key,attempts FROM probe_notification_deliveries WHERE status='pending'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(attempts, 0);
    fixture.due_now(&key);
    let job = fixture
        .db
        .due_notification_deliveries(10)
        .unwrap()
        .remove(0);
    let mut waited: Candidate = serde_json::from_value(job.payload).unwrap();
    let Source::ClaudeHook { hook, .. } = &mut waited.source else {
        unreachable!();
    };
    hook.received_ms -= CLAUDE_PERMISSION_WAIT_MS;
    let lease = fixture
        .db
        .claim_notification_delivery(&key)
        .unwrap()
        .unwrap();
    fixture
        .db
        .update_notification_payload(&lease, &serde_json::to_value(&waited).unwrap())
        .unwrap();
    settle(
        &fixture.db,
        &lease,
        &pending_outcome("claude_identity_pending"),
    )
    .unwrap();
    retry_claude_hooks(&fixture).await;
    assert_eq!(fixture.bark.count(), 5);
    sent(4, "需要授权", "Fixture permission notice");
}

#[tokio::test]
async fn a_claude_hook_queued_by_an_earlier_version_is_still_read() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.notifications.notify_claude_completion = true;
    let (_env_guard, projects) = claude_projects(&fixture).await;
    let path = projects.join("fixture/earlier.jsonl");
    append(&path, "earlier", prompt("prompt"));
    let mut done = answer("request");
    done["type"] = "assistant".into();
    done["message"] =
        json!({"role":"assistant","content":"Fixture answer","stop_reason":"end_turn"});
    append(&path, "earlier", done);
    let stop = json!({"hook_event_name":"Stop","last_assistant_message":"Fixture answer","background_tasks":[]});
    let candidate = queued_candidate(
        &fixture.config,
        &fixture.db,
        Source::ClaudeHook {
            hook: hook("earlier", &path, "prompt", stop),
            proof: None,
            verified: false,
        },
        fixture.request(),
        fixture.event_ms(),
    )
    .unwrap();
    let mut earlier = serde_json::to_value(&candidate).unwrap();
    // It stored whether tasks ran instead of their IDs.
    let stored = earlier["source"]["hook"].as_object_mut().unwrap();
    assert!(stored.remove("tasks").is_some());
    for (running, held) in [
        (json!(true), true),
        (json!(false), false),
        (json!(null), false),
    ] {
        earlier["source"]["hook"]["background"] = running;
        let read: Candidate = serde_json::from_value(earlier.clone()).unwrap();
        assert_eq!(read.held(), held);
    }
    assert!(fixture
        .db
        .stage_notification_delivery("claude-hook:earlier", fixture.event_ms(), &earlier)
        .unwrap());
    retry_claude_hooks(&fixture).await;
    assert_eq!(fixture.bark.count(), 1);
}

#[tokio::test]
async fn an_answered_permission_question_or_plan_is_not_sent_by_a_retry() {
    let fixture = Fixture::new().await;
    let (_env_guard, projects) = claude_projects(&fixture).await;
    let load = || Ok(fixture.config.clone());
    let session = "00000000-0000-4000-8000-000000000051";
    let mut attempts = 0;
    for (name, tool, input, event) in [
        (
            "permission",
            "Bash",
            json!({"command":"true"}),
            json!({"hook_event_name":"Notification","notification_type":"permission_prompt","message":"Claude needs your permission to use Bash"}),
        ),
        ("plan-notice", "ExitPlanMode", plan(), notice()),
        ("plan-request", "ExitPlanMode", plan(), request()),
    ] {
        for answered in [true, false] {
            let path = projects.join(format!("fixture/{name}-{answered}.jsonl"));
            append(&path, session, prompt("prompt"));
            append(&path, session, call("asked", tool, input.clone()));
            fixture.bark.replies(vec![Reply::json(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"code":503}),
            )]);
            claude_hook(
                &load,
                &fixture.db,
                hook(session, &path, "prompt", event.clone()),
                REQUEST_TIMEOUT,
            )
            .await
            .unwrap();
            attempts += 1;
            assert_eq!(fixture.bark.count(), attempts, "{name}");
            if answered {
                append(&path, session, answer("asked"));
            }
            // Another call of the same turn waits either way.
            let mut other = call("other", "Bash", json!({"command":"sleep 1"}));
            other["parentUuid"] = if answered { "asked-result" } else { "asked" }.into();
            append(&path, session, other);
            retry_claude_hooks(&fixture).await;
            attempts += usize::from(!answered);
            assert_eq!(
                fixture.bark.count(),
                attempts,
                "{name}, answered: {answered}"
            );
        }
    }
}

fn held_event(fixture: &Fixture, event_ms: i64) -> ProbeBuiltEvent {
    let mut rollout = fs::OpenOptions::new()
        .append(true)
        .open(&fixture.rollout)
        .unwrap();
    let command = json!({"type":"world_state","payload":{"state":{"command_sessions":{"sessions":{"7":{"status":"Running"}}}}}});
    writeln!(rollout, "{command}").unwrap();
    let mut event = fixture.event();
    event.payload["feedback_completed_at_ms"] = json!(event_ms);
    event.payload[CODEX_BACKGROUND_FIELD] = json!(true);
    event
}

async fn deliver_codex(fixture: &Fixture, event: &ProbeBuiltEvent) -> ProbeBarkOutcome {
    codex_with_claims(
        &|| Ok(fixture.config.clone()),
        &fixture.db,
        event,
        None,
        false,
        REQUEST_TIMEOUT,
    )
    .await
    .unwrap()
    .2
}

async fn monitor_tick(config: &Config, db: &PanelDb) {
    review_held(db, &|| Ok(config.clone())).await.unwrap();
    retry_pending(config, db).await.unwrap();
}

#[tokio::test]
async fn a_completion_with_background_work_is_held_until_its_cap_and_sent_once() {
    let fixture = Fixture::new().await;
    let now = Timestamp::now().as_millisecond();
    let event = held_event(&fixture, now - native_probe::BACKGROUND_HOLD_CAP_MS - 1_000);
    let key = codex_key(&event);
    let outcome = deliver_codex(&fixture, &event).await;
    assert_eq!(outcome.status.as_deref(), Some("held"));
    assert!(!outcome.sent && !outcome.skipped);
    assert_eq!(fixture.bark.count(), 0);
    let repeated = deliver_codex(&fixture, &event).await;
    assert!(!repeated.sent);
    assert_eq!(fixture.status(&key), "held");

    // The commands kept writing while the completion waited, past what the
    // retry source check reads from an older proof.
    let mut rollout = fs::OpenOptions::new()
        .append(true)
        .open(&fixture.rollout)
        .unwrap();
    let filler = json!({"type":"world_state","payload":{"state":{"note":"x".repeat(1024 * 1024)}}});
    for _ in 0..3 {
        writeln!(rollout, "{filler}").unwrap();
    }
    drop(rollout);
    // The service restarted meanwhile.
    let reopened = PanelDb::open_with_secret_box(
        fixture.db.path(),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    monitor_tick(&fixture.config, &reopened).await;
    assert_eq!(fixture.status(&key), "sent");
    assert_eq!(fixture.bark.count(), 1);
    monitor_tick(&fixture.config, &reopened).await;
    deliver_codex(&fixture, &event).await;
    assert_eq!(fixture.bark.count(), 1);
}

#[tokio::test]
async fn a_held_completion_never_reaches_a_changed_target_or_a_reenabled_switch() {
    for change in ["target", "device", "event", "provider"] {
        let fixture = Fixture::new().await;
        let event = held_event(&fixture, Timestamp::now().as_millisecond());
        let key = codex_key(&event);
        deliver_codex(&fixture, &event).await;
        monitor_tick(&fixture.config, &fixture.db).await;
        assert_eq!(fixture.status(&key), "held", "{change}");
        let mut changed = fixture.config.clone();
        let notifications = &mut changed.probe.notifications;
        match change {
            "target" => notifications.server_url = "https://bark.example.invalid".into(),
            "device" => fixture
                .db
                .set_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING, b"fixture-other-device")
                .unwrap(),
            "event" => notifications.notify_completion = false,
            _ => notifications.notify_codex = false,
        }
        monitor_tick(&changed, &fixture.db).await;
        assert_eq!(fixture.status(&key), "skipped", "{change}");
        fixture.assert_payload_cleared(&key);
        monitor_tick(&fixture.config, &fixture.db).await;
        assert_eq!(fixture.bark.count(), 0, "{change}");
    }
}

#[tokio::test]
async fn a_hundred_held_completions_never_delay_a_failure_or_a_question() {
    let mut fixture = Fixture::new().await;
    fixture.config.probe.notifications.notify_claude_failure = true;
    let (_env_guard, projects) = claude_projects(&fixture).await;
    let load = || Ok(fixture.config.clone());
    let mut keys = Vec::new();
    for index in 0..100 {
        let mut delivery = fixture.native_delivery(NativeProvider::Grok, "completion");
        delivery.event_key = format!("fixture-held-{index}");
        delivery.event.background = true;
        delivery.event.timestamp_ms = Timestamp::now().as_millisecond();
        let outcome = native(&load, &fixture.db, &delivery, REQUEST_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(outcome.status.as_deref(), Some("held"));
        keys.push(format!("native:{}", delivery.event_key));
    }
    fixture.bark.replies(vec![
        Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":503})
        );
        2
    ]);
    for (name, event) in [
        (
            "failure",
            json!({"hook_event_name":"StopFailure","error":"rate_limit"}),
        ),
        ("question", request()),
    ] {
        let path = projects.join(format!("fixture/{name}.jsonl"));
        append(&path, name, prompt("prompt"));
        if name == "question" {
            append(&path, name, call("asked", "ExitPlanMode", plan()));
        }
        let event = hook(name, &path, "prompt", event);
        claude_hook(&load, &fixture.db, event, REQUEST_TIMEOUT)
            .await
            .unwrap();
    }
    assert_eq!(fixture.bark.count(), 2);
    fixture
        .connection()
        .execute(
            "UPDATE probe_notification_deliveries SET next_ms=0 WHERE status='pending'",
            [],
        )
        .unwrap();
    monitor_tick(&fixture.config, &fixture.db).await;
    let requests = fixture.bark.requests();
    let titles: Vec<_> = requests[2..]
        .iter()
        .map(|request| request.body["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles.len(), 2);
    assert!(titles.iter().any(|title| title.contains("失败")));
    assert!(titles.iter().any(|title| title.contains("需要回复")));
    assert!(keys.iter().all(|key| fixture.status(key) == "held"));
}
