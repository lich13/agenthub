use agenthub_core::{
    config::Config,
    db::{
        NewProbeErrorIncident, NewProbeEvent, NotificationLease, PanelDb, NOTIFICATION_LIFETIME_MS,
        NOTIFICATION_SOURCE_WAIT_MS,
    },
    native_probe::NativeProvider,
    platform::PlatformKind,
    services::settings::PROBE_BARK_DEVICE_KEY_SETTING,
};
use jiff::Timestamp;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Barrier},
};

const FIXTURE_TOKEN: &str = "fixture-bark-device-key";
const FIXTURE_BODY: &str = "独立通知队列的虚构正文，不得明文保存。";

struct Fixture {
    root: PathBuf,
    path: PathBuf,
    config: Config,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agenthub-notification-channels-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(root.join("codex/sessions")).unwrap();
        let path = root.join("panel.sqlite");
        let mut config = Config::for_platform_kind_with_home(PlatformKind::Linux, &root);
        config.codex.home = root.join("codex");
        config.codex.workspace = root.join("workspace");
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = "https://bark.example.invalid".into();
        Self { root, path, config }
    }

    fn open(&self) -> PanelDb {
        PanelDb::open_with_secret_box(
            &self.path,
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap()
    }

    fn connection(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    fn activated_ms(&self) -> i64 {
        self.connection()
            .query_row(
                "SELECT activated_ms FROM probe_notification_channels WHERE channel='bark'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn due_now(&self, key: &str) {
        self.connection()
            .execute(
                "UPDATE probe_notification_deliveries SET next_ms=0 WHERE channel='bark' AND event_key=?1",
                [key],
            )
            .unwrap();
    }

    fn row(&self, key: &str) -> DeliveryRow {
        self.connection()
            .query_row(
                "SELECT status,attempts,ciphertext IS NOT NULL,nonce IS NOT NULL,next_ms,
                 chunk_index,chunk_attempts,first_attempt_ms,lease_until_ms
                 FROM probe_notification_deliveries WHERE channel='bark' AND event_key=?1",
                [key],
                |row| {
                    Ok(DeliveryRow {
                        status: row.get(0)?,
                        attempts: row.get(1)?,
                        has_ciphertext: row.get(2)?,
                        has_nonce: row.get(3)?,
                        next_ms: row.get(4)?,
                        chunk_index: row.get(5)?,
                        chunk_attempts: row.get(6)?,
                        first_attempt_ms: row.get(7)?,
                        lease_until_ms: row.get(8)?,
                    })
                },
            )
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct DeliveryRow {
    status: String,
    attempts: u32,
    has_ciphertext: bool,
    has_nonce: bool,
    next_ms: i64,
    chunk_index: usize,
    chunk_attempts: usize,
    first_attempt_ms: Option<i64>,
    lease_until_ms: i64,
}

fn payload() -> Value {
    json!({"request":{"title":"通知 fixture","body":FIXTURE_BODY,"dedupe_key":"fixture-event"}})
}

fn http_failure(status: u16) -> Value {
    json!({"sent":false,"skipped":false,"http_status":status,"request_count":1,"reason":"http_status","retryable":true,"uncertain":false})
}

fn claim(db: &PanelDb, key: &str) -> NotificationLease {
    db.claim_notification_delivery(key)
        .unwrap()
        .expect("fixture delivery must be eligible")
}

fn finish(db: &PanelDb, lease: &NotificationLease, outcome: &Value) -> Value {
    db.finish_notification_delivery(lease, outcome)
        .unwrap()
        .expect("fixture lease must still own the delivery")
}

fn source_pending() -> Value {
    json!({"sent":false,"skipped":false,"reason":"claude_identity_pending","error_category":"source_pending"})
}

/// Claims the delivery and gives it back because its source is not ready.
fn defer(db: &PanelDb, key: &str) -> Value {
    let lease = claim(db, key);
    db.defer_notification_delivery(&lease, &source_pending())
        .unwrap()
        .expect("fixture lease must still own the delivery")
}

fn accepted() -> Value {
    json!({"sent":true,"skipped":false,"http_status":200,"retryable":false,"uncertain":false})
}

fn expire_lease(fixture: &Fixture, key: &str) {
    fixture
        .connection()
        .execute(
            "UPDATE probe_notification_deliveries SET lease_until_ms=0 WHERE event_key=?1",
            [key],
        )
        .unwrap();
}

/// Moves a time of the delivery into the past.
fn age(fixture: &Fixture, key: &str, column: &str, by_ms: i64) {
    let changed = fixture
        .connection()
        .execute(
            &format!("UPDATE probe_notification_deliveries SET {column}=?1 WHERE event_key=?2"),
            params![Timestamp::now().as_millisecond() - by_ms, key],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

fn due_keys(db: &PanelDb) -> Vec<String> {
    let due = db.due_notification_deliveries(100).unwrap();
    due.into_iter().map(|job| job.event_key).collect()
}

fn stage(db: &PanelDb, fixture: &Fixture, key: &str) {
    assert!(db
        .stage_notification_delivery(key, fixture.activated_ms() + 1, &payload())
        .unwrap());
}

fn assert_no_bytes(path: &Path, text: &str) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => panic!("cannot read fixture database: {error}"),
    };
    assert!(!bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes()));
}

#[test]
fn unreadable_bark_payload_stays_pending_for_the_correct_key() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    stage(&db, &fixture, "unreadable");
    let wrong = PanelDb::open_with_secret_box(
        &fixture.path,
        agenthub_core::crypto::SecretBox::from_key_material(&"22".repeat(32)).unwrap(),
    )
    .unwrap();
    assert!(wrong.due_notification_deliveries(10).is_err());
    let row = fixture.row("unreadable");
    assert_eq!(row.status, "pending");
    assert_eq!(row.attempts, 0);
    assert_eq!(
        db.due_notification_deliveries(10).unwrap()[0].payload,
        payload()
    );
}

#[test]
fn bark_enablement_controls_staging_and_preserves_the_initial_baseline() {
    for enabled in [false, true] {
        let mut fixture = Fixture::new();
        fixture.config.probe.notifications.enabled = enabled;
        let db = fixture.open();
        db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
            .unwrap();
        assert_eq!(fixture.config.probe.notifications.enabled, enabled);
        assert_eq!(fixture.activated_ms(), 0);
        assert_eq!(
            db.stage_notification_delivery("fixture-event", 1, &payload(),)
                .unwrap(),
            enabled,
        );
        assert_eq!(
            db.claim_notification_delivery("fixture-event")
                .unwrap()
                .is_some(),
            enabled,
        );
    }
}

#[test]
fn disabling_and_reenabling_bark_discards_pending_payloads_and_baselines_history() {
    let mut fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    stage(&db, &fixture, "old-event");
    fixture.config.probe.notifications.enabled = false;
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let disabled = fixture.row("old-event");
    assert_eq!(disabled.status, "skipped");
    assert!(!disabled.has_ciphertext && !disabled.has_nonce);
    assert!(db.due_notification_deliveries(100).unwrap().is_empty());
    fixture.config.probe.notifications.enabled = true;
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let baseline = fixture.activated_ms();
    assert!(baseline > 0);
    assert!(!db
        .stage_notification_delivery("disabled-period-event", baseline - 1, &payload(),)
        .unwrap());
    assert!(db
        .claim_notification_delivery("old-event")
        .unwrap()
        .is_none());
    assert!(db
        .stage_notification_delivery("after-reenable", baseline, &payload(),)
        .unwrap());
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    assert_eq!(fixture.activated_ms(), baseline);
}

#[test]
fn concurrent_database_connections_claim_one_bark_delivery() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    stage(&db, &fixture, "concurrent-event");
    let barrier = Arc::new(Barrier::new(8));
    let mut workers = Vec::new();
    for _ in 0..8 {
        let path = fixture.path.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            let db = PanelDb::open_with_secret_box(
                path,
                agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            barrier.wait();
            db.claim_notification_delivery("concurrent-event").unwrap()
        }));
    }
    let outcomes: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(outcomes.iter().flatten().count(), 1);
    assert_eq!(fixture.row("concurrent-event").attempts, 1);
}

#[test]
fn completed_bark_claims_survive_reopen_without_replay() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    stage(&db, &fixture, "restart-event");
    let lease = claim(&db, "restart-event");
    finish(&db, &lease, &accepted());
    drop(db);

    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    assert!(db
        .claim_notification_delivery("restart-event")
        .unwrap()
        .is_none());
    assert!(!db
        .stage_notification_delivery(
            "restart-event",
            Timestamp::now().as_millisecond(),
            &payload()
        )
        .unwrap());
    let row = fixture.row("restart-event");
    assert_eq!(row.status, "sent");
    assert_eq!(row.attempts, 1);
    assert!(!row.has_ciphertext && !row.has_nonce);
    assert!(db.due_notification_deliveries(100).unwrap().is_empty());
}

#[test]
fn transient_failures_back_off_to_ten_minutes_and_outlast_any_number_of_attempts() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    for status in [408, 429, 500, 502, 503, 504] {
        let key = format!("transient-{status}");
        stage(&db, &fixture, &key);
        let delays = [
            15_000, 60_000, 120_000, 300_000, 600_000, 600_000, 600_000, 600_000,
        ];
        for (attempt, base) in (1..).zip(delays) {
            let lease = claim(&db, &key);
            assert_eq!(lease.chunk_attempts, attempt);
            let before_finish = Timestamp::now().as_millisecond();
            let outcome = finish(&db, &lease, &http_failure(status));
            let after_finish = Timestamp::now().as_millisecond();
            let row = fixture.row(&key);
            assert_eq!(row.status, "pending");
            assert_eq!(row.attempts as usize, attempt);
            assert_eq!(outcome["status"], "waiting_retry");
            assert_eq!(outcome["attempts"], attempt);
            assert_eq!(outcome["request_count"], attempt);
            assert_eq!(outcome["confirmed_chunks"], 0);
            assert_eq!(outcome["next_retry_ms"], row.next_ms);
            for private_field in ["retryable", "uncertain", "retry_after_ms"] {
                assert!(outcome.get(private_field).is_none());
            }
            assert!(row.has_ciphertext && row.has_nonce);
            assert!(row.next_ms >= before_finish + base * 80 / 100);
            assert!(row.next_ms <= after_finish + base * 120 / 100);
            assert!(db.claim_notification_delivery(&key).unwrap().is_none());
            assert!(db.due_notification_deliveries(100).unwrap().is_empty());
            fixture.due_now(&key);
            let due = db.due_notification_deliveries(100).unwrap();
            assert_eq!(due.len(), 1);
            assert_eq!(due[0].event_key, key);
            assert_eq!(due[0].payload, payload());
        }
        let lease = claim(&db, &key);
        assert_eq!(finish(&db, &lease, &accepted())["status"], "sent");
        assert!(!fixture.row(&key).has_ciphertext);
    }
}

#[test]
fn permanent_failures_explicit_skips_and_unretryable_unknowns_stay_terminal() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let cases = [
        (
            "redirect",
            json!({"sent":false,"http_status":307,"retryable":false}),
            "failed",
        ),
        (
            "bad-request",
            json!({"sent":false,"http_status":400,"retryable":false}),
            "failed",
        ),
        (
            "unauthorized",
            json!({"sent":false,"http_status":401,"retryable":false}),
            "failed",
        ),
        (
            "explicit-skip",
            json!({"sent":false,"skipped":true,"retryable":true}),
            "skipped",
        ),
        (
            "unretryable-unknown",
            json!({"sent":false,"uncertain":true,"retryable":false}),
            "unknown",
        ),
    ];
    for (key, outcome, expected) in cases {
        stage(&db, &fixture, key);
        let lease = claim(&db, key);
        let result = finish(&db, &lease, &outcome);
        fixture.due_now(key);
        let row = fixture.row(key);
        assert_eq!(row.status, expected, "{key}");
        assert_eq!(result["status"], expected, "{key}");
        assert_eq!(row.attempts, 1);
        assert!(!row.has_ciphertext && !row.has_nonce);
        assert!(db.claim_notification_delivery(key).unwrap().is_none());
    }
    drop(db);
    assert!(fixture
        .open()
        .due_notification_deliveries(100)
        .unwrap()
        .is_empty());
}

#[test]
fn uncertain_attempts_retry_within_the_lifetime_and_end_unknown() {
    for reason in ["timeout", "network", "response_invalid"] {
        let fixture = Fixture::new();
        let db = fixture.open();
        db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
            .unwrap();
        stage(&db, &fixture, "uncertain-event");
        for _ in 1..=4 {
            let lease = claim(&db, "uncertain-event");
            let outcome = finish(
                &db,
                &lease,
                &json!({
                    "sent":false,"skipped":false,"retryable":true,"uncertain":true,"reason":reason
                }),
            );
            assert_eq!(outcome["status"], "waiting_retry");
            fixture.due_now("uncertain-event");
        }
        age(
            &fixture,
            "uncertain-event",
            "first_attempt_ms",
            NOTIFICATION_LIFETIME_MS,
        );
        assert!(due_keys(&db).is_empty());
        let row = fixture.row("uncertain-event");
        assert_eq!((row.status.as_str(), row.attempts), ("unknown", 4));
        assert!(!row.has_ciphertext && !row.has_nonce);
        drop(db);
        assert!(fixture
            .open()
            .due_notification_deliveries(100)
            .unwrap()
            .is_empty());
    }
}

#[test]
fn uncertainty_survives_later_rejections_and_resets_only_after_chunk_acceptance() {
    for accept_retry in [false, true] {
        let fixture = Fixture::new();
        let db = fixture.open();
        db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
            .unwrap();
        let key = "uncertainty-history";
        let mut queued = payload();
        queued["chunks"] = if accept_retry {
            json!(["first", "second"])
        } else {
            json!(["first"])
        };
        assert!(db
            .stage_notification_delivery(key, fixture.activated_ms() + 1, &queued)
            .unwrap());
        let first = claim(&db, key);
        finish(
            &db,
            &first,
            &json!({"sent":false,"retryable":true,"uncertain":true,"reason":"timeout"}),
        );
        fixture.due_now(key);
        let second = claim(&db, key);
        assert!(second.uncertain);
        if accept_retry {
            finish(&db, &second, &accepted());
            let next_chunk = claim(&db, key);
            assert_eq!(next_chunk.chunk_index, 1);
            assert!(!next_chunk.uncertain);
            let result = finish(
                &db,
                &next_chunk,
                &json!({"sent":false,"retryable":false,"uncertain":false,"http_status":401}),
            );
            assert_eq!(result["status"], "failed");
            assert_eq!(result["confirmed_chunks"], 1);
        } else {
            finish(&db, &second, &http_failure(503));
            fixture.due_now(key);
            let third = claim(&db, key);
            assert!(third.uncertain);
            let rejected = json!({"sent":false,"retryable":false,"http_status":401});
            assert_eq!(finish(&db, &third, &rejected)["status"], "unknown");
        }
    }
}

#[test]
fn retry_after_is_a_floor_and_cannot_extend_the_deadline() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    for (key, retry_after_ms, expected) in [
        ("server-delay", 3_600_000, "waiting_retry"),
        (
            "server-delay-exceeds-deadline",
            NOTIFICATION_LIFETIME_MS + 1,
            "failed",
        ),
    ] {
        stage(&db, &fixture, key);
        let lease = claim(&db, key);
        let before = Timestamp::now().as_millisecond();
        let mut rejection = http_failure(429);
        rejection["retry_after_ms"] = json!(retry_after_ms);
        let outcome = finish(&db, &lease, &rejection);
        let after = Timestamp::now().as_millisecond();
        assert_eq!(outcome["status"], expected);
        if expected == "waiting_retry" {
            let next = outcome["next_retry_ms"].as_i64().unwrap();
            assert!((before + retry_after_ms..=after + retry_after_ms).contains(&next));
            assert!(next < lease.deadline_ms);
        } else {
            assert!(outcome["next_retry_ms"].is_null());
            let row = fixture.row(key);
            assert!(!row.has_ciphertext && !row.has_nonce);
        }
    }
}

#[test]
fn lifetime_starts_at_first_claim_and_expired_pending_work_is_never_sent() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "lifetime-event";
    stage(&db, &fixture, key);
    age(&fixture, key, "created_ms", 3 * 3_600_000);
    assert!(fixture.row(key).first_attempt_ms.is_none());
    let before = Timestamp::now().as_millisecond();
    let lease = claim(&db, key);
    let after = Timestamp::now().as_millisecond();
    let first = fixture.row(key).first_attempt_ms.unwrap();
    assert!((before..=after).contains(&first));
    assert_eq!(NOTIFICATION_LIFETIME_MS, 2 * 3_600_000);
    assert_eq!(lease.deadline_ms, first + NOTIFICATION_LIFETIME_MS);
    finish(&db, &lease, &http_failure(503));
    fixture.due_now(key);
    age(
        &fixture,
        key,
        "first_attempt_ms",
        NOTIFICATION_LIFETIME_MS - 60_000,
    );
    assert_eq!(due_keys(&db), [key]);
    age(&fixture, key, "first_attempt_ms", NOTIFICATION_LIFETIME_MS);
    assert!(db.claim_notification_delivery(key).unwrap().is_none());
    assert!(db.due_notification_deliveries(100).unwrap().is_empty());
    let row = fixture.row(key);
    assert_eq!(row.status, "failed");
    assert_eq!(row.attempts, 1);
    assert!(!row.has_ciphertext && !row.has_nonce);
    assert_eq!(
        db.notification_delivery_outcome(key).unwrap().unwrap()["reason"],
        "retry_deadline_exceeded"
    );
}

#[test]
fn retry_is_not_scheduled_when_its_backoff_would_cross_the_deadline() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "nearly-expired-event";
    stage(&db, &fixture, key);
    age(
        &fixture,
        key,
        "first_attempt_ms",
        NOTIFICATION_LIFETIME_MS - 10_000,
    );
    let lease = claim(&db, key);
    let outcome = finish(&db, &lease, &http_failure(503));
    assert_eq!(outcome["status"], "failed");
    assert!(outcome["next_retry_ms"].is_null());
    assert!(db.due_notification_deliveries(100).unwrap().is_empty());
}

#[test]
fn expired_lease_is_recovered_after_restart_and_late_results_are_fenced() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "interrupted-event";
    stage(&db, &fixture, key);
    let before_claim = Timestamp::now().as_millisecond();
    let old_lease = claim(&db, key);
    let after_claim = Timestamp::now().as_millisecond();
    assert!(db.begin_notification_send(&old_lease).unwrap().is_some());
    let row = fixture.row(key);
    assert!((before_claim + 30_000..=after_claim + 30_000).contains(&row.lease_until_ms));
    let mut foreign = old_lease.clone();
    foreign.owner = "fixture-other-owner".into();
    assert!(db
        .finish_notification_delivery(&foreign, &accepted())
        .unwrap()
        .is_none());
    assert_eq!(fixture.row(key).status, "delivering");
    expire_lease(&fixture, key);
    assert!(db
        .finish_notification_delivery(&old_lease, &accepted())
        .unwrap()
        .is_none());
    drop(db);

    let db = fixture.open();
    let before_recovery = Timestamp::now().as_millisecond();
    assert!(db.due_notification_deliveries(100).unwrap().is_empty());
    let after_recovery = Timestamp::now().as_millisecond();
    let row = fixture.row(key);
    assert_eq!(row.status, "pending");
    assert_eq!(row.attempts, 1);
    assert!(row.has_ciphertext && row.has_nonce);
    assert!((before_recovery + 12_000..=after_recovery + 18_000).contains(&row.next_ms));
    assert!(db.claim_notification_delivery(key).unwrap().is_none());
    fixture.due_now(key);
    let new_lease = claim(&db, key);
    assert_ne!(new_lease.owner, old_lease.owner);
    assert_eq!(new_lease.chunk_index, old_lease.chunk_index);
    assert_eq!(new_lease.chunk_attempts, 2);
    assert!(new_lease.uncertain);
    assert_eq!(new_lease.deadline_ms, old_lease.deadline_ms);
    assert!(db
        .finish_notification_delivery(&old_lease, &accepted())
        .unwrap()
        .is_none());
    assert_eq!(fixture.row(key).status, "delivering");
    assert_eq!(finish(&db, &new_lease, &accepted())["status"], "sent");
    assert!(db
        .finish_notification_delivery(&new_lease, &accepted())
        .unwrap()
        .is_none());
    assert!(db.due_notification_deliveries(100).unwrap().is_empty());
}

#[test]
fn only_an_active_owned_delivery_lease_may_send() {
    for invalidation in [
        "foreign-owner",
        "expired-lease",
        "expired-deadline",
        "completed",
        "disabled",
    ] {
        let mut fixture = Fixture::new();
        let db = fixture.open();
        db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
            .unwrap();
        let key = "fixture-lease-remaining";
        stage(&db, &fixture, key);
        let mut lease = claim(&db, key);
        let remaining = db
            .begin_notification_send(&lease)
            .unwrap()
            .expect("a newly claimed lease must still be usable");
        assert!((1..=30_000).contains(&remaining));
        match invalidation {
            "foreign-owner" => lease.owner = "fixture-other-owner".into(),
            "expired-lease" => expire_lease(&fixture, key),
            "expired-deadline" => age(&fixture, key, "first_attempt_ms", NOTIFICATION_LIFETIME_MS),
            "completed" => {
                assert_eq!(finish(&db, &lease, &accepted())["status"], "sent");
            }
            "disabled" => {
                fixture.config.probe.notifications.enabled = false;
                db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(
            db.begin_notification_send(&lease).unwrap(),
            None,
            "{invalidation}"
        );
    }
}

#[test]
fn repeated_interrupted_sends_count_and_keep_the_final_result_unknown() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "repeated-interruption";
    stage(&db, &fixture, key);
    for attempt in 1..=4 {
        let lease = claim(&db, key);
        assert_eq!(lease.chunk_attempts, attempt);
        assert!(db.begin_notification_send(&lease).unwrap().is_some());
        expire_lease(&fixture, key);
        if attempt == 4 {
            age(&fixture, key, "first_attempt_ms", NOTIFICATION_LIFETIME_MS);
        }
        assert!(db.due_notification_deliveries(100).unwrap().is_empty());
        let row = fixture.row(key);
        assert_eq!(row.status, if attempt < 4 { "pending" } else { "unknown" });
        assert_eq!(row.attempts as usize, attempt);
        fixture.due_now(key);
    }
    let row = fixture.row(key);
    assert!(!row.has_ciphertext && !row.has_nonce);
    assert!(db.claim_notification_delivery(key).unwrap().is_none());
}

#[test]
fn disabling_bark_fences_an_inflight_lease_and_clears_its_pending_body() {
    let mut fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "disabled-inflight";
    stage(&db, &fixture, key);
    let lease = claim(&db, key);
    fixture.config.probe.notifications.enabled = false;
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let row = fixture.row(key);
    assert_eq!(row.status, "skipped");
    assert!(!row.has_ciphertext && !row.has_nonce);
    assert!(db
        .finish_notification_delivery(&lease, &accepted())
        .unwrap()
        .is_none());
    fixture.config.probe.notifications.enabled = true;
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    assert!(db.claim_notification_delivery(key).unwrap().is_none());
}

#[test]
fn interrupted_chunk_recovery_preserves_the_visible_delivery_progress() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "interrupted-chunk-progress";
    let mut queued = payload();
    queued["chunks"] = json!(["fixture first", "fixture second", "fixture third"]);
    assert!(db
        .stage_notification_delivery(key, fixture.activated_ms() + 1, &queued,)
        .unwrap());
    let first = claim(&db, key);
    let first_outcome = finish(&db, &first, &accepted());
    db.record_probe_event(NewProbeEvent {
        kind: "completion",
        thread_id: Some("fixture-progress-thread"),
        title: Some("Fixture progress"),
        message: Some("Fixture summary"),
        dedupe_key: Some(key),
        source: "fixture-source",
        payload: json!({"notification_event_key":key,"bark":first_outcome}),
    })
    .unwrap();
    let interrupted = claim(&db, key);
    assert_eq!(interrupted.chunk_index, 1);
    assert!(db.begin_notification_send(&interrupted).unwrap().is_some());
    expire_lease(&fixture, key);
    drop(db);

    let db = fixture.open();
    assert!(db.due_notification_deliveries(100).unwrap().is_empty());
    let outcome = db.notification_delivery_outcome(key).unwrap().unwrap();
    assert_eq!(outcome["status"], "waiting_retry");
    assert_eq!(outcome["chunk_count"], 3);
    assert_eq!(outcome["confirmed_chunks"], 1);
    assert_eq!(outcome["attempts"], 1);
    assert_eq!(outcome["request_count"], 2);
    assert!(outcome["next_retry_ms"].is_i64());
    let event: String = fixture
        .connection()
        .query_row(
            "SELECT payload_json FROM probe_events WHERE dedupe_key=?1",
            [key],
            |row| row.get(0),
        )
        .unwrap();
    let event: Value = serde_json::from_str(&event).unwrap();
    assert_eq!(event["bark"], outcome);
    fixture.due_now(key);
    let resumed = claim(&db, key);
    assert_eq!(resumed.chunk_index, 1);
    assert_eq!(resumed.chunk_attempts, 2);
    assert_eq!(resumed.attempts, 3);
}

#[test]
fn expiration_and_channel_disable_clear_native_pending_counts() {
    for provider in [NativeProvider::Grok, NativeProvider::Claude] {
        for (action, expected) in [
            ("deadline", "failed"),
            ("uncertain-deadline", "unknown"),
            ("disabled", "skipped"),
            ("disabled-inflight", "skipped"),
        ] {
            let mut fixture = Fixture::new();
            let db = fixture.open();
            db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
                .unwrap();
            let native_key = "fixture-native-terminal";
            let key = format!("native:{native_key}");
            fixture.connection().execute(
                "INSERT INTO native_probe_deliveries(event_key,provider,event_json,status,created_at,updated_at)
                 VALUES(?1,?2,'{}','queued',1,1)",
                params![native_key, provider.as_str()],
            ).unwrap();
            stage(&db, &fixture, &key);
            let lease = claim(&db, &key);
            if action != "disabled-inflight" {
                let mut rejection = http_failure(503);
                rejection["uncertain"] = json!(action == "uncertain-deadline");
                finish(&db, &lease, &rejection);
            }
            let before = db.native_notification_status().unwrap();
            let before = before
                .as_array()
                .unwrap()
                .iter()
                .find(|status| status["provider"] == provider.as_str())
                .unwrap();
            assert_eq!(before["pending_deliveries"], 1);
            if action.starts_with("disabled") {
                fixture.config.probe.notifications.enabled = false;
                db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
                    .unwrap();
            } else {
                fixture.due_now(&key);
                age(&fixture, &key, "first_attempt_ms", NOTIFICATION_LIFETIME_MS);
                assert!(db.due_notification_deliveries(100).unwrap().is_empty());
            }
            assert_eq!(fixture.row(&key).status, expected);
            let native_status: String = fixture
                .connection()
                .query_row(
                    "SELECT status FROM native_probe_deliveries WHERE event_key=?1",
                    [native_key],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(native_status, expected, "{action}");
            let after = db.native_notification_status().unwrap();
            let after = after
                .as_array()
                .unwrap()
                .iter()
                .find(|status| status["provider"] == provider.as_str())
                .unwrap();
            assert_eq!(after["pending_deliveries"], 0, "{action}");
            assert_eq!(
                after["failed_deliveries"],
                usize::from(expected == "failed")
            );
        }
    }
}

#[test]
fn a_successful_retry_updates_the_linked_error_incident_and_existing_event() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "fixture-error-delivery";
    stage(&db, &fixture, key);
    let first = claim(&db, key);
    let rejected = finish(&db, &first, &http_failure(503));
    assert_eq!(rejected["status"], "waiting_retry");
    db.record_probe_event(NewProbeEvent {
        kind: "error",
        thread_id: Some("fixture-error-thread"),
        title: Some("Fixture failure"),
        message: Some("Fixture error summary"),
        dedupe_key: Some(key),
        source: "fixture-error-monitor",
        payload: json!({"notification_event_key":key,"bark":rejected}),
    })
    .unwrap();
    let event_id = db.probe_event_id_by_dedupe_key(key).unwrap().unwrap();
    let incident_key = "fixture-retry-incident";
    assert!(db
        .claim_probe_error_incident(&NewProbeErrorIncident {
            incident_key: incident_key.into(),
            source_ts: 1,
            source_ts_nanos: 0,
            source_row_id: 1,
            thread_id: "fixture-error-thread".into(),
            turn_id: "fixture-error-turn".into(),
            classification: "capacity".into(),
            error_sha256: "0".repeat(64),
            error_summary: "Fixture error summary".into(),
        })
        .unwrap());
    db.update_probe_error_incident_delivery(incident_key, Some(&event_id), "waiting_retry")
        .unwrap();
    fixture.due_now(key);
    drop(db);

    let db = fixture.open();
    let retry = claim(&db, key);
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT bark_status FROM probe_error_incidents WHERE incident_key=?1",
                [incident_key],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "retrying"
    );
    let outcome = finish(&db, &retry, &accepted());
    assert_eq!(outcome["status"], "sent");
    let (incident_status, incident_event_id): (String, Option<String>) = fixture
        .connection()
        .query_row(
            "SELECT bark_status, event_id FROM probe_error_incidents WHERE incident_key=?1",
            [incident_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(incident_status, "sent");
    assert_eq!(incident_event_id.as_deref(), Some(event_id.as_str()));
    let (count, stored): (u32, String) = fixture
        .connection()
        .query_row(
            "SELECT count(*),payload_json FROM probe_events WHERE id=?1",
            [event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(count, 1);
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored["bark"], outcome);
}

#[test]
fn chunks_resume_at_the_first_unconfirmed_part_with_independent_attempt_budgets() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "chunked-event";
    let mut queued = payload();
    queued["chunks"] = json!(["fixture first", "fixture second", "fixture third"]);
    assert!(db
        .stage_notification_delivery(key, fixture.activated_ms() + 1, &queued)
        .unwrap());
    let first = claim(&db, key);
    assert_eq!(
        (first.chunk_index, first.chunk_count, first.chunk_attempts),
        (0, 3, 1)
    );
    let accepted_first = finish(&db, &first, &accepted());
    assert_eq!(accepted_first["status"], "waiting_retry");
    assert_eq!(accepted_first["confirmed_chunks"], 1);
    assert_eq!(fixture.row(key).chunk_attempts, 0);
    drop(db);

    let db = fixture.open();
    assert_eq!(
        db.due_notification_deliveries(100).unwrap()[0].payload,
        queued
    );
    let second = claim(&db, key);
    assert_eq!(
        (second.chunk_index, second.chunk_attempts, second.attempts),
        (1, 1, 2)
    );
    let rejected = finish(&db, &second, &http_failure(503));
    assert_eq!(rejected["confirmed_chunks"], 1);
    assert_eq!(rejected["request_count"], 2);
    fixture.due_now(key);
    let second_retry = claim(&db, key);
    assert_eq!(
        (
            second_retry.chunk_index,
            second_retry.chunk_attempts,
            second_retry.attempts
        ),
        (1, 2, 3)
    );
    assert_eq!(
        finish(&db, &second_retry, &accepted())["confirmed_chunks"],
        2
    );
    let third = claim(&db, key);
    assert_eq!(
        (third.chunk_index, third.chunk_attempts, third.attempts),
        (2, 1, 4)
    );
    let complete = finish(&db, &third, &accepted());
    assert_eq!(complete["status"], "sent");
    assert_eq!(complete["confirmed_chunks"], 3);
    assert_eq!(complete["request_count"], 4);
    assert_eq!(complete["attempts"], 1);
    let row = fixture.row(key);
    assert_eq!(row.chunk_index, 3);
    assert!(!row.has_ciphertext && !row.has_nonce);
    drop(db);
    assert!(fixture
        .open()
        .due_notification_deliveries(100)
        .unwrap()
        .is_empty());
}

#[test]
fn retry_batches_are_bounded_to_ten_and_instance_identity_survives_reopen() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let instance = db.notification_instance_id().unwrap();
    for index in 0..12 {
        stage(&db, &fixture, &format!("bounded-{index:02}"));
    }
    assert_eq!(db.due_notification_deliveries(100).unwrap().len(), 10);
    assert_eq!(db.due_notification_deliveries(2).unwrap().len(), 2);
    drop(db);
    assert_eq!(fixture.open().notification_instance_id().unwrap(), instance);
    let other = Fixture::new();
    assert_ne!(other.open().notification_instance_id().unwrap(), instance);
}

#[test]
fn secret_and_pending_body_are_encrypted_and_status_never_returns_the_token() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    db.set_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING, FIXTURE_TOKEN.as_bytes())
        .unwrap();
    stage(&db, &fixture, "private-event");
    let secret_setting = db
        .get_setting(PROBE_BARK_DEVICE_KEY_SETTING)
        .unwrap()
        .unwrap();
    assert!(!secret_setting.contains(FIXTURE_TOKEN));
    assert!(serde_json::from_str::<Value>(&secret_setting).unwrap()["ciphertext"].is_string());
    let due = db.due_notification_deliveries(100).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].payload, payload());
    assert!(!due[0].payload.to_string().contains(FIXTURE_TOKEN));
    assert!(!db
        .native_notification_status()
        .unwrap()
        .to_string()
        .contains(FIXTURE_TOKEN));
    for path in [&fixture.path, &fixture.path.with_extension("sqlite-wal")] {
        assert_no_bytes(path, FIXTURE_TOKEN);
        assert_no_bytes(path, FIXTURE_BODY);
    }
    drop(db);
    let db = fixture.open();
    assert_eq!(
        db.get_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING)
            .unwrap()
            .as_deref(),
        Some(FIXTURE_TOKEN.as_bytes())
    );
    assert_eq!(
        db.due_notification_deliveries(100).unwrap()[0].payload,
        payload()
    );
    db.set_setting(PROBE_BARK_DEVICE_KEY_SETTING, "").unwrap();
    assert!(db
        .get_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING)
        .unwrap()
        .is_none());
}

#[test]
fn outcome_updates_related_events_incidents_and_native_rows_only() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    for key in ["native:first", "native:other"] {
        stage(&db, &fixture, key);
    }
    let conn = fixture.connection();
    for (i, key) in ["first", "other"].into_iter().enumerate() {
        conn.execute("INSERT INTO native_probe_deliveries(event_key,provider,event_json,ciphertext,nonce,status,created_at,updated_at) VALUES(?1,'grok','{}',X'01',X'02','pending',1,1)",[key]).unwrap();
        conn.execute("INSERT INTO probe_events(id,kind,source,payload_json,created_at) VALUES(?1,'completion','fixture',?2,1)",params![key,json!({"notification_event_key":format!("native:{key}"),"bark_status":"queued"}).to_string()]).unwrap();
        conn.execute("INSERT INTO probe_error_incidents VALUES(?1,1,0,?2,'fixture','turn','fixture','hash','summary',?1,'pending',1,1)",params![key,i]).unwrap();
    }
    conn.execute("INSERT INTO probe_events(id,kind,source,payload_json,created_at) VALUES('legacy','completion','fixture','malformed legacy payload',1)",[]).unwrap();
    let lease = claim(&db, "native:first");
    finish(&db, &lease, &accepted());
    assert_eq!(
        conn.query_row(
            "SELECT json_extract(payload_json,'$.bark_status') FROM probe_events WHERE id='first'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "sent"
    );
    assert_eq!(
        conn.query_row(
            "SELECT bark_status FROM probe_error_incidents WHERE incident_key='first'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "sent"
    );
    assert!(conn.query_row("SELECT status='sent' AND ciphertext IS NULL FROM native_probe_deliveries WHERE event_key='first'",[],|r|r.get::<_,bool>(0)).unwrap());
    assert_eq!(
        conn.query_row(
            "SELECT json_extract(payload_json,'$.bark_status') FROM probe_events WHERE id='other'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "queued"
    );
    assert!(conn.query_row("SELECT status='pending' AND ciphertext IS NOT NULL AND updated_at=1 FROM native_probe_deliveries WHERE event_key='other'",[],|r|r.get::<_,bool>(0)).unwrap());
    let mut disabled = fixture.config.clone();
    disabled.probe.notifications.enabled = false;
    db.sync_notification_channels_from_config(&|| Ok(disabled.clone()))
        .unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT bark_status FROM probe_error_incidents WHERE incident_key='other'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "skipped"
    );
}

#[test]
fn due_deliveries_cursor_pages_past_same_millisecond_unreadable_rows_without_mutating_ciphertext() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();

    let wrong_db = PanelDb::open_with_secret_box(
        &fixture.path,
        agenthub_core::crypto::SecretBox::from_key_material(&"33".repeat(32)).unwrap(),
    )
    .unwrap();
    let base_ms = fixture.activated_ms() + 1;
    // Stage 15 unreadable rows and 2 valid rows, then force ALL 17 rows onto the exact same created_ms.
    for idx in 0..15 {
        assert!(wrong_db
            .stage_notification_delivery(&format!("bad-{idx:02}"), base_ms, &payload(),)
            .unwrap());
    }
    for key in ["valid-01", "valid-02"] {
        assert!(db
            .stage_notification_delivery(key, base_ms, &payload())
            .unwrap());
    }
    fixture
        .connection()
        .execute(
            "UPDATE probe_notification_deliveries SET created_ms=1000, next_ms=0 WHERE channel='bark'",
            [],
        )
        .unwrap();

    let due = db.due_notification_deliveries(10).unwrap();
    let due_keys: Vec<_> = due.iter().map(|d| d.event_key.as_str()).collect();
    assert_eq!(due_keys, vec!["valid-01", "valid-02"]);
    // All 15 unreadable rows keep their ciphertext and pending status for the right key.
    for idx in 0..15 {
        let row = fixture.row(&format!("bad-{idx:02}"));
        assert_eq!(row.status, "pending");
        assert!(row.has_ciphertext);
        assert!(row.first_attempt_ms.is_none());
    }
    assert_eq!(wrong_db.due_notification_deliveries(10).unwrap().len(), 10);
}

#[test]
fn due_deliveries_wrap_around_cursor_prevents_starvation_past_thousand_unreadable_rows() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();

    let wrong_db = PanelDb::open_with_secret_box(
        &fixture.path,
        agenthub_core::crypto::SecretBox::from_key_material(&"44".repeat(32)).unwrap(),
    )
    .unwrap();
    let base_ms = fixture.activated_ms() + 1;

    for idx in 0..1_000 {
        assert!(wrong_db
            .stage_notification_delivery(&format!("bad-{idx:04}"), base_ms, &payload(),)
            .unwrap());
    }
    assert!(db
        .stage_notification_delivery("valid-after-1000", base_ms + 1, &payload(),)
        .unwrap());
    fixture
        .connection()
        .execute(
            "UPDATE probe_notification_deliveries SET created_ms = 2000, next_ms = 0 WHERE channel = 'bark'",
            [],
        )
        .unwrap();

    // Tick 1 scans the first 1,000 unreadable rows without mutating them and saves cursor at bad-0999.
    assert!(
        db.due_notification_deliveries(10).is_err(),
        "tick 1 must surface decryption error when all 1,000 scanned rows are unreadable"
    );

    // Tick 2 resumes after bad-0999, delivers valid-after-1000, and wraps around cleanly.
    let due = db.due_notification_deliveries(10).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].event_key, "valid-after-1000");
    let lease = claim(&db, "valid-after-1000");
    finish(&db, &lease, &accepted());
    assert_eq!(fixture.row("valid-after-1000").status, "sent");

    // All 1,000 unreadable rows remain untouched and readable under their original key.
    let preserved: i64 = fixture
        .connection()
        .query_row(
            "SELECT count(*) FROM probe_notification_deliveries WHERE channel = 'bark' AND status = 'pending' AND ciphertext IS NOT NULL AND first_attempt_ms IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(preserved, 1_000);
    assert_eq!(wrong_db.due_notification_deliveries(10).unwrap().len(), 10);
}

fn hold(db: &PanelDb, key: &str, event_ms: i64) {
    assert!(db
        .stage_notification_delivery_with_aliases(key, event_ms, &payload(), &[], true)
        .unwrap());
}

const CAP_MS: i64 = agenthub_core::native_probe::BACKGROUND_HOLD_CAP_MS;

#[test]
fn held_deliveries_wait_outside_the_queue_and_start_their_retry_window_on_release() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let now = Timestamp::now().as_millisecond();
    for index in 0..100 {
        hold(&db, &format!("held-{index:03}"), now - 60_000 + index);
    }
    stage(&db, &fixture, "failure");
    let due = db.due_notification_deliveries(10).unwrap();
    assert_eq!(due.len(), 1, "held rows must not take a delivery slot");
    assert_eq!(due[0].event_key, "failure");
    assert!(db
        .claim_notification_delivery("held-000")
        .unwrap()
        .is_none());

    // A restart keeps the hold, its payload, and its claim on the key.
    drop(db);
    let db = fixture.open();
    let held = db.held_notification_deliveries().unwrap();
    assert_eq!(held.len(), 100);
    assert_eq!(held[0].event_key, "held-000");
    assert_eq!(held[0].payload, payload());
    assert!(!db
        .stage_notification_delivery("held-000", now, &payload())
        .unwrap());
    assert!(!db
        .stage_notification_delivery_with_aliases(
            "other",
            now,
            &payload(),
            &["held-000".into()],
            false
        )
        .unwrap());

    let updated = json!({"request":{"title":"updated","body":FIXTURE_BODY}});
    assert!(db
        .release_held_notification("held-000", Some(&updated))
        .unwrap());
    assert!(!db.release_held_notification("held-000", None).unwrap());
    let row = fixture.row("held-000");
    assert_eq!((row.status.as_str(), row.attempts), ("pending", 0));
    assert_eq!(row.first_attempt_ms, None);
    let released = db
        .due_notification_deliveries(10)
        .unwrap()
        .into_iter()
        .find(|job| job.event_key == "held-000")
        .unwrap();
    assert_eq!(released.payload, updated);
    let lease = claim(&db, "held-000");
    assert!(lease.deadline_ms > now + NOTIFICATION_LIFETIME_MS - 1);
    finish(&db, &lease, &accepted());

    assert!(db
        .drop_held_notification("held-001", "superseded_by_new_turn")
        .unwrap());
    let row = fixture.row("held-001");
    assert_eq!(row.status, "skipped");
    assert!(!row.has_ciphertext && !row.has_nonce);
    let outcome = db.notification_delivery_outcome("held-001").unwrap();
    assert_eq!(outcome.unwrap()["reason"], "superseded_by_new_turn");
    assert!(!db
        .stage_notification_delivery("held-001", now, &payload())
        .unwrap());
    assert_eq!(db.held_notification_deliveries().unwrap().len(), 98);
}

#[test]
fn a_hold_ends_with_its_channel_and_is_dropped_long_after_its_cap() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let now = Timestamp::now().as_millisecond();
    hold(&db, "at-cap", now - CAP_MS - 60_000);
    hold(&db, "abandoned", now - CAP_MS - 2 * 3_600_000);
    let held = db.held_notification_deliveries().unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].event_key, "at-cap");
    let row = fixture.row("abandoned");
    assert_eq!(row.status, "skipped");
    assert!(!row.has_ciphertext);

    let mut disabled = fixture.config.clone();
    disabled.probe.notifications.enabled = false;
    db.sync_notification_channels_from_config(&|| Ok(disabled.clone()))
        .unwrap();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    assert_eq!(fixture.row("at-cap").status, "skipped");
    assert!(db.held_notification_deliveries().unwrap().is_empty());
    assert!(db.due_notification_deliveries(10).unwrap().is_empty());
}

#[test]
fn a_pending_source_is_checked_again_soon_without_counting_as_an_attempt() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "pending-source";
    stage(&db, &fixture, key);
    for _ in 0..20 {
        let before = Timestamp::now().as_millisecond();
        let outcome = defer(&db, key);
        let row = fixture.row(key);
        assert_eq!(row.status, "pending");
        assert_eq!((row.attempts, row.chunk_attempts), (0, 0));
        assert_eq!(row.first_attempt_ms, None);
        assert!(row.has_ciphertext && row.has_nonce);
        assert!((before + 1_000..=before + 2_500).contains(&row.next_ms));
        assert_eq!(outcome["status"], "waiting_retry");
        assert_eq!(outcome["reason"], "claude_identity_pending");
        assert_eq!(outcome["request_count"], 0);
        assert!(db.claim_notification_delivery(key).unwrap().is_none());
        fixture.due_now(key);
    }

    // The first real send starts the count and the lifetime.
    let before = Timestamp::now().as_millisecond();
    let lease = claim(&db, key);
    assert_eq!(lease.chunk_attempts, 1);
    assert!(lease.deadline_ms >= before + NOTIFICATION_LIFETIME_MS);
    let failed = finish(&db, &lease, &http_failure(503));
    assert_eq!(
        (&failed["attempts"], &failed["request_count"]),
        (&json!(1), &json!(1))
    );
    let first = fixture.row(key).first_attempt_ms.unwrap();
    assert!(fixture.row(key).next_ms >= before + 12_000);

    // A source that turns unreadable later keeps both.
    fixture.due_now(key);
    defer(&db, key);
    let row = fixture.row(key);
    assert_eq!((row.attempts, row.chunk_attempts), (1, 1));
    assert_eq!(row.first_attempt_ms, Some(first));

    fixture.due_now(key);
    let mut foreign = claim(&db, key);
    foreign.owner = "fixture-other-owner".into();
    assert!(db
        .defer_notification_delivery(&foreign, &source_pending())
        .unwrap()
        .is_none());
    assert_eq!(fixture.row(key).status, "delivering");
}

#[test]
fn a_source_wait_ends_after_ten_minutes_and_starts_over_with_a_release_or_a_send() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let staged_ago = |key: &str, by_ms| age(&fixture, key, "created_ms", by_ms);
    let recheck = |key: &str| {
        defer(&db, key);
        fixture.due_now(key);
        due_keys(&db)
    };

    stage(&db, &fixture, "nearly");
    staged_ago("nearly", NOTIFICATION_SOURCE_WAIT_MS - 10_000);
    assert_eq!(recheck("nearly"), ["nearly"]);
    let lease = claim(&db, "nearly");
    finish(&db, &lease, &accepted());

    stage(&db, &fixture, "over");
    staged_ago("over", NOTIFICATION_SOURCE_WAIT_MS);
    assert!(recheck("over").is_empty());
    let row = fixture.row("over");
    assert_eq!((row.status.as_str(), row.attempts), ("failed", 0));
    assert!(!row.has_ciphertext && !row.has_nonce);
    let outcome = db.notification_delivery_outcome("over").unwrap().unwrap();
    assert_eq!(outcome["status"], "failed");
    assert_eq!(outcome["reason"], "claude_identity_pending");
    assert!(outcome["next_retry_ms"].is_null());

    // Released after two hours, the source still gets its whole wait.
    let now = Timestamp::now().as_millisecond();
    hold(&db, "held", now - 2 * 3_600_000);
    staged_ago("held", 2 * 3_600_000);
    assert!(db.release_held_notification("held", None).unwrap());
    assert_eq!(recheck("held"), ["held"]);
    let outcome = db.notification_delivery_outcome("held").unwrap().unwrap();
    assert!(outcome["source_since_ms"].as_i64().unwrap() >= now);
    drop(claim(&db, "held"));

    // So does one that was ready for a send an outage has delayed since.
    stage(&db, &fixture, "outage");
    staged_ago("outage", 3_600_000);
    let lease = claim(&db, "outage");
    finish(&db, &lease, &http_failure(503));
    age(&fixture, "outage", "first_attempt_ms", 3_600_000);
    fixture.due_now("outage");
    assert_eq!(recheck("outage"), ["outage"]);
}

#[test]
fn an_interrupted_source_check_neither_counts_nor_makes_the_result_uncertain() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "interrupted-check";
    stage(&db, &fixture, key);
    claim(&db, key);
    expire_lease(&fixture, key);
    drop(db);

    let db = fixture.open();
    assert!(due_keys(&db).is_empty());
    let row = fixture.row(key);
    assert_eq!((row.status.as_str(), row.attempts), ("pending", 0));
    assert_eq!(row.first_attempt_ms, None);
    fixture.due_now(key);
    let lease = claim(&db, key);
    assert_eq!((lease.chunk_attempts, lease.uncertain), (1, false));
    let rejected = json!({"sent":false,"retryable":false,"http_status":401});
    assert_eq!(finish(&db, &lease, &rejected)["status"], "failed");
}

#[test]
fn only_the_sender_holding_the_claim_replaces_the_payload() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let key = "proven-later";
    stage(&db, &fixture, key);
    let lease = claim(&db, key);
    let updated = json!({"request":{"title":"updated","body":FIXTURE_BODY}});
    db.update_notification_payload(&lease, &updated).unwrap();
    db.defer_notification_delivery(&lease, &source_pending())
        .unwrap()
        .unwrap();
    db.update_notification_payload(&lease, &payload()).unwrap();
    fixture.due_now(key);
    assert_eq!(
        db.due_notification_deliveries(100).unwrap()[0].payload,
        updated
    );
}

/// The statements with which v2.1.30 claims, recovers, and expires deliveries,
/// so a machine that goes back to it can still work through this queue.
mod v2_1_30 {
    use super::*;

    const LIFETIME_MS: i64 = 600_000;
    const LEASE_MS: i64 = 30_000;

    pub fn claim(conn: &Connection, key: &str, now: i64) -> rusqlite::Result<bool> {
        let changed = conn.execute("UPDATE probe_notification_deliveries SET status='delivering',attempts=attempts+1,chunk_attempts=chunk_attempts+1,
            first_attempt_ms=coalesce(first_attempt_ms,?3),lease_owner=?4,lease_until_ms=?3+?5,updated_ms=?3
            WHERE event_key=?1 AND channel=?2 AND status='pending' AND queue_version=1 AND next_ms<=?3
            AND chunk_attempts<3 AND ciphertext IS NOT NULL AND (first_attempt_ms IS NULL OR first_attempt_ms+?6>?3)",
            params![key,"bark",now,"old-owner",LEASE_MS,LIFETIME_MS])?;
        if changed == 0 {
            return Ok(false);
        }
        conn.query_row("SELECT chunk_index,chunk_count,chunk_attempts,attempts,first_attempt_ms,chunk_uncertain FROM probe_notification_deliveries WHERE event_key=?1 AND channel=?2",
            params![key,"bark"], |r| {
                r.get::<_, usize>(0)?;
                r.get::<_, usize>(1)?;
                r.get::<_, usize>(2)?;
                r.get::<_, usize>(3)?;
                r.get::<_, i64>(4)?;
                r.get::<_, bool>(5)
            })?;
        conn.execute("UPDATE probe_notification_deliveries SET outcome_json=json_set(coalesce(outcome_json,'{}'),
            '$.sent',json('false'),'$.skipped',json('false'),'$.status','retrying',
            '$.attempts',chunk_attempts,'$.request_count',attempts,'$.chunk_count',chunk_count,
            '$.confirmed_chunks',chunk_index,'$.next_retry_ms',NULL)
            WHERE event_key=?1 AND channel=?2",params![key,"bark"])?;
        Ok(true)
    }

    pub fn due(conn: &Connection, now: i64) -> rusqlite::Result<Vec<String>> {
        let interrupted: Vec<(String, String, usize, i64)> = {
            let mut stmt = conn.prepare("SELECT event_key,channel,chunk_attempts,first_attempt_ms FROM probe_notification_deliveries
                WHERE queue_version=1 AND status='delivering' AND lease_until_ms<=?1")?;
            let rows = stmt
                .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (key, channel, attempt, first) in interrupted {
            let next = now + 60_000;
            let retry = attempt < 3 && next < first + LIFETIME_MS;
            conn.execute("UPDATE probe_notification_deliveries SET status=?3,lease_owner=NULL,lease_until_ms=0,next_ms=?4,chunk_uncertain=1,
                outcome_json=json_set(?5,'$.request_count',attempts,'$.chunk_count',chunk_count,'$.confirmed_chunks',chunk_index),
                updated_ms=?7,ciphertext=CASE WHEN ?6 THEN ciphertext ELSE NULL END,nonce=CASE WHEN ?6 THEN nonce ELSE NULL END
                WHERE event_key=?1 AND channel=?2",params![key,channel,if retry {"pending"} else {"unknown"},next,
                json!({"sent":false,"skipped":false,"status":if retry {"waiting_retry"}else{"unknown"},"reason":"delivery_interrupted_outcome_unknown","error_category":"network","attempts":attempt,"next_retry_ms":if retry {Some(next)}else{None}}).to_string(),retry,now])?;
        }
        conn.prepare("UPDATE probe_notification_deliveries SET status=CASE WHEN chunk_uncertain=1 THEN 'unknown' ELSE 'failed' END,ciphertext=NULL,nonce=NULL,lease_owner=NULL,lease_until_ms=0,updated_ms=?1,
            outcome_json=json_set(coalesce(outcome_json,'{}'),'$.sent',json('false'),'$.status',CASE WHEN chunk_uncertain=1 THEN 'unknown' ELSE 'failed' END,'$.reason','retry_deadline_exceeded','$.next_retry_ms',NULL)
            WHERE queue_version=1 AND status='pending' AND first_attempt_ms+?2<=?1 RETURNING event_key")?
            .query_map(params![now,LIFETIME_MS], |row| row.get::<_,String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        conn.prepare("SELECT event_key,ciphertext,nonce FROM probe_notification_deliveries WHERE channel='bark' AND queue_version=1 AND status='pending'
            AND next_ms<=?1 AND chunk_attempts<3 AND ciphertext IS NOT NULL ORDER BY created_ms,event_key LIMIT ?2")?
            .query_map(params![now, 10], |r| {
                r.get::<_, Vec<u8>>(1)?;
                r.get::<_, Vec<u8>>(2)?;
                r.get(0)
            })?
            .collect()
    }
}

#[test]
fn v2_1_30_works_through_every_state_this_version_leaves() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    let now = Timestamp::now().as_millisecond();
    for key in [
        "checking", "sending", "failing", "outage", "over", "queued", "ready", "sent", "skipped",
        "waiting",
    ] {
        stage(&db, &fixture, key);
    }
    hold(&db, "held", now);
    hold(&db, "released", now);
    assert!(db.release_held_notification("released", None).unwrap());
    let fail = |key: &str, times: usize| {
        for _ in 0..times {
            fixture.due_now(key);
            let lease = claim(&db, key);
            finish(&db, &lease, &http_failure(503));
        }
        fixture.due_now(key);
    };
    fail("failing", 1);
    fail("outage", 5);
    fail("over", 1);
    age(&fixture, "over", "first_attempt_ms", 3_600_000);
    defer(&db, "waiting");
    fixture.due_now("waiting");
    // Its source turned unreadable after a real send.
    fail("ready", 1);
    defer(&db, "ready");
    fixture.due_now("ready");
    finish(&db, &claim(&db, "sent"), &accepted());
    finish(
        &db,
        &claim(&db, "skipped"),
        &json!({"sent":false,"skipped":true}),
    );
    claim(&db, "checking");
    let sending = claim(&db, "sending");
    assert!(db.begin_notification_send(&sending).unwrap().is_some());
    drop(db);

    let conn = fixture.connection();
    let claimable = ["failing", "queued", "ready", "released", "waiting"];
    let now = Timestamp::now().as_millisecond();
    let mut due = v2_1_30::due(&conn, now).unwrap();
    due.sort_unstable();
    assert_eq!(due, claimable);
    assert_eq!(fixture.row("over").status, "failed");
    for key in claimable {
        assert!(v2_1_30::claim(&conn, key, now).unwrap(), "{key}");
    }
    for key in ["held", "outage", "over", "sent", "skipped", "sending"] {
        assert!(!v2_1_30::claim(&conn, key, now).unwrap(), "{key}");
    }

    // Every claim of either version expires.
    let later = now + 31_000;
    assert!(v2_1_30::due(&conn, later).unwrap().is_empty());
    for key in claimable.into_iter().chain(["checking", "sending"]) {
        assert_eq!(fixture.row(key).status, "pending", "{key}");
    }
    let end = now + 600_001;
    v2_1_30::due(&conn, end).unwrap();
    assert_eq!(fixture.row("outage").status, "failed");
    assert_eq!(fixture.row("sending").status, "unknown");
    assert_eq!(fixture.row("held").status, "held");
}

fn history(fixture: &Fixture) -> Vec<(String, String, Value)> {
    let conn = fixture.connection();
    let mut stmt = conn
        .prepare("SELECT dedupe_key,message,payload_json FROM probe_events ORDER BY rowid")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?))
        })
        .unwrap();
    rows.map(|row| {
        let (key, message, payload) = row.unwrap();
        (key, message, serde_json::from_str(&payload).unwrap())
    })
    .collect()
}

#[test]
fn reports_of_one_notification_share_one_event_with_the_latest_result_and_fuller_text() {
    let fixture = Fixture::new();
    let db = fixture.open();
    db.sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
        .unwrap();
    stage(&db, &fixture, "one-notification");
    let report = |dedupe: &'static str, message: &'static str, key: Value, bark: Value| {
        db.record_probe_event(NewProbeEvent {
            kind: "completion",
            thread_id: Some("fixture-thread"),
            title: Some("Fixture"),
            message: Some(message),
            dedupe_key: Some(dedupe),
            source: "fixture",
            payload: json!({
                "notification_event_key":key,"body_summary":message,"body_source":dedupe,
                "bark_status":bark["status"],"bark":bark
            }),
        })
        .unwrap()
    };
    let key = json!("one-notification");
    let hook = report("hook", "short", key.clone(), json!({"status":"queued"}));
    let lease = claim(&db, "one-notification");
    finish(&db, &lease, &accepted());
    let skipped = json!({"status":"skipped","reason":"dedupe_key"});
    let monitor = report("monitor", "a fuller body", key.clone(), skipped.clone());
    assert_eq!(monitor.id, hook.id);
    report("again", "brief", key, skipped);

    let rows = history(&fixture);
    assert_eq!(rows.len(), 1);
    let (dedupe, message, payload) = &rows[0];
    assert_eq!(
        (dedupe.as_str(), message.as_str()),
        ("hook", "a fuller body")
    );
    assert_eq!(payload["body_summary"], "a fuller body");
    assert_eq!(payload["body_source"], "monitor");
    assert_eq!(payload["bark_status"], "sent");
    assert_eq!(payload["bark"]["status"], "sent");

    // Events that name no notification stay separate.
    for key in [Value::Null, json!("")] {
        report("plain", "first", key.clone(), json!({"status":"skipped"}));
        report("plain", "second", key, json!({"status":"skipped"}));
    }
    assert_eq!(history(&fixture).len(), 5);
}
