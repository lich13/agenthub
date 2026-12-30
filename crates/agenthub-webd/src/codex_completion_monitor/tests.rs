use super::*;
use crate::{question_monitor, record_probe_event_with_bark};
use agenthub_core::services::settings::{apply_probe_settings_save_plan, ProbeSettingsSavePlan};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex as StdMutex},
};

const THREAD: &str = "11111111-1111-4111-8111-111111111111";

struct Fixture {
    root: PathBuf,
    config: Config,
    db: PanelDb,
    pushed: Arc<StdMutex<Vec<String>>>,
}

impl Fixture {
    /// Notifications have been on for a minute.
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agenthub-completion-monitor-{}",
            uuid::Uuid::new_v4()
        ));
        let home = root.join(".codex");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
        let conn = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
        conn.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, updated_at INTEGER, archived_at INTEGER, archived INTEGER, rollout_path TEXT, cwd TEXT, model TEXT, source TEXT, thread_source TEXT, has_user_event INTEGER, first_user_message TEXT);").unwrap();
        conn.execute(
            "INSERT INTO threads VALUES (?1,'Fixture',1,NULL,0,?2,'/workspace','fixture','cli','user',1,'fixture')",
            [THREAD, home.join("sessions/rollout.jsonl").to_str().unwrap()],
        )
        .unwrap();
        let (server_url, pushed) = bark();
        let mut config = Config::current_defaults().unwrap();
        config.codex.home = home;
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.notify_codex = true;
        config.probe.notifications.notify_completion = true;
        config.probe.notifications.server_url = server_url;
        let fixture = Self {
            db: open(&root),
            root,
            config,
            pushed,
        };
        fixture
            .db
            .set_secret_setting_bytes("probe_bark_device_key", b"fixture-device-key")
            .unwrap();
        fixture
            .db
            .sync_notification_channels_from_config(&|| Ok(fixture.config.clone()))
            .unwrap();
        fixture
            .db
            .set_setting(
                CODEX_COMPLETION_BASELINE,
                &json!({"enabled":true,"since_ms":now_ms() - 60_000}).to_string(),
            )
            .unwrap();
        rusqlite::Connection::open(fixture.db.path())
            .unwrap()
            .execute("UPDATE probe_notification_channels SET activated_ms=0", [])
            .unwrap();
        fixture
    }

    fn rollout(&self) -> PathBuf {
        self.config.codex.home.join("sessions/rollout.jsonl")
    }

    fn write(&self, rows: &[Value]) {
        let meta = json!({"type":"session_meta","payload":{"id":THREAD,"timestamp":"2026-01-01T00:00:00Z"}});
        let text: String = std::iter::once(&meta)
            .chain(rows)
            .map(|row| format!("{row}\n"))
            .collect();
        fs::write(self.rollout(), text).unwrap();
    }

    fn append(&self, row: Value) {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(self.rollout())
            .unwrap();
        writeln!(file, "{row}").unwrap();
    }

    async fn run(&self) -> Option<i64> {
        self.run_with(&self.config, &self.db).await
    }

    /// A round, and what the delivery loop then sends.
    async fn run_with(&self, config: &Config, db: &PanelDb) -> Option<i64> {
        let threads = question_monitor::load_threads(config).await.unwrap();
        let load = || Ok(config.clone());
        let again_ms = run_with_threads(&load, &load, db, &threads).await.unwrap();
        crate::notification_delivery::retry_pending_with_config(db, &load)
            .await
            .unwrap();
        again_ms
    }

    /// What the Stop hook reports for `turn`.
    async fn hook(&self, turn: &str, body: &str) {
        let event = build_probe_event(
            &self.config,
            ProbeEventInput::hook_stop_with_context(
                Some(THREAD),
                Some(turn),
                Some(THREAD),
                self.rollout().to_str(),
                Some(body),
                "hook-stop",
            ),
        );
        record_probe_event_with_bark(&|| Ok(self.config.clone()), &self.db, event)
            .await
            .unwrap();
    }

    fn pushed(&self) -> Vec<String> {
        self.pushed.lock().unwrap().clone()
    }

    fn claims(&self) -> i64 {
        rusqlite::Connection::open(self.db.path())
            .unwrap()
            .query_row(
                "SELECT count(*) FROM settings WHERE key LIKE 'probe_completion_delivery:%'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open(root: &Path) -> PanelDb {
    PanelDb::open_with_secret_box(
        root.join("panel.sqlite"),
        agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap()
}

/// Accepts every push and keeps its body.
fn bark() -> (String, Arc<StdMutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let pushed = Arc::new(StdMutex::new(Vec::new()));
    let bodies = pushed.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut text = String::new();
            let mut buffer = [0; 4096];
            while let Ok(read @ 1..) = stream.read(&mut buffer) {
                text.push_str(&String::from_utf8_lossy(&buffer[..read]));
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
                    .unwrap_or(0);
                if body.len() >= length {
                    bodies.lock().unwrap().push(body.to_owned());
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"code\":200}");
                    break;
                }
            }
        }
    });
    (url, pushed)
}

/// Finished long enough ago that its Stop hook is no longer waited for.
fn finished() -> i64 {
    now_ms() / 1_000 - 10
}

fn turn(id: &str, reply: &str, completed_at: i64) -> [Value; 3] {
    [
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":reply}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":reply,"completed_at":completed_at}}),
    ]
}

#[tokio::test]
async fn a_turn_whose_hook_never_ran_is_reported_once() {
    let fixture = Fixture::new();
    fixture.write(&turn("turn", "Fixture finished", finished()));
    assert_eq!(fixture.run().await, None);
    let pushed = fixture.pushed();
    assert_eq!(pushed.len(), 1);
    assert!(pushed[0].contains("Fixture finished"));
    let events = fixture.db.list_probe_events(10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "completion");
    assert_eq!(events[0].payload["scan_source"], "completion-monitor");

    // Neither another round, a changed rollout, a restart, nor a late hook
    // that reads another body reports the turn again.
    fixture.run().await;
    fixture.append(json!({"type":"event_msg","payload":{"type":"token_count"}}));
    fixture
        .run_with(&fixture.config, &open(&fixture.root))
        .await;
    fixture.hook("turn", "Fixture finished differently").await;
    assert_eq!(fixture.pushed().len(), 1);
    assert_eq!(fixture.db.list_probe_events(10).unwrap().len(), 1);
}

/// The delivery loop may be waiting for the push server meanwhile.
#[tokio::test]
async fn a_round_only_queues_what_it_reports() {
    let fixture = Fixture::new();
    fixture.write(&turn("turn", "Fixture finished", finished()));
    let threads = question_monitor::load_threads(&fixture.config)
        .await
        .unwrap();
    let load = || Ok(fixture.config.clone());
    run_with_threads(&load, &load, &fixture.db, &threads)
        .await
        .unwrap();
    let status = || {
        let events = fixture.db.list_probe_events(10).unwrap();
        assert_eq!(events.len(), 1);
        events[0].payload["bark_status"].clone()
    };
    assert_eq!(status(), "queued");
    assert!(fixture.pushed().is_empty());
    crate::notification_delivery::retry_pending_with_config(&fixture.db, &load)
        .await
        .unwrap();
    assert_eq!(status(), "sent");
    assert_eq!(fixture.pushed().len(), 1);
}

#[tokio::test]
async fn a_reported_turn_is_not_reported_again() {
    let fixture = Fixture::new();
    fixture.write(&turn("turn", "Fixture finished", finished()));
    fixture.hook("turn", "Fixture finishing").await;
    // Another hook kept the turn going, so its own hook ran twice.
    fixture.hook("turn", "Fixture finished early").await;
    assert_eq!(fixture.pushed().len(), 2);
    fixture.run().await;
    assert_eq!(fixture.pushed().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hook_and_the_monitor_never_both_report_a_turn() {
    let fixture = Arc::new(Fixture::new());
    for index in 0..12 {
        let id = format!("turn-{index}");
        fixture.write(&turn(&id, &format!("Monitor body {index}"), finished()));
        let (hook, monitor) = (fixture.clone(), fixture.clone());
        let hook = tokio::spawn(async move { hook.hook(&id, &format!("Hook body {index}")).await });
        // Its own connection, like the hook's process and the service.
        let monitor = tokio::spawn(async move {
            let db = open(&monitor.root);
            monitor.run_with(&monitor.config, &db).await
        });
        hook.await.unwrap();
        monitor.await.unwrap();
        assert_eq!(fixture.pushed().len(), index + 1);
    }
}

#[tokio::test]
async fn a_just_finished_turn_is_left_to_its_hook() {
    let fixture = Fixture::new();
    fixture.write(&turn("turn", "Fixture finished", now_ms() / 1_000));
    let again_ms = fixture
        .run()
        .await
        .expect("another round has to look again");
    assert!((1..=HOOK_GRACE_MS).contains(&again_ms), "{again_ms}");
    assert!(fixture.pushed().is_empty());
    assert_eq!(fixture.claims(), 0);
}

#[tokio::test]
async fn turns_that_ended_before_the_switch_was_turned_on_stay_unreported() {
    // The first start after an upgrade or of a new installation.
    let fixture = Fixture::new();
    fixture.write(&turn("turn", "Fixture finished", finished()));
    let forget = "DELETE FROM settings WHERE key='probe_completion_baseline'";
    rusqlite::Connection::open(fixture.db.path())
        .unwrap()
        .execute(forget, [])
        .unwrap();
    fixture.run().await;
    assert!(fixture.pushed().is_empty());

    // Off and on again, seen by a round or only by the settings.
    for seen_by_round in [true, false] {
        let fixture = Fixture::new();
        let path = fixture.root.join("config.toml");
        fs::write(&path, toml::to_string(&fixture.config).unwrap()).unwrap();
        fixture.write(&turn("turn", "Fixture finished", finished()));
        for enabled in [false, true] {
            let config = if seen_by_round {
                let mut config = fixture.config.clone();
                config.probe.notifications.notify_completion = enabled;
                config
            } else {
                let patch = json!({"probe":{"notifications":{"notify_completion":enabled}}});
                apply_probe_settings_save_plan(
                    &path,
                    &fixture.db,
                    ProbeSettingsSavePlan {
                        config_patch: serde_json::from_value(patch).unwrap(),
                        secret_write: None,
                    },
                )
                .unwrap()
            };
            if seen_by_round || enabled {
                fixture.run_with(&config, &fixture.db).await;
            }
        }
        assert!(fixture.pushed().is_empty(), "{seen_by_round}");
        assert_eq!(fixture.claims(), 0);
    }
}

#[tokio::test]
async fn only_a_completed_turn_of_the_main_thread_is_reported() {
    let ended = |change: fn(&mut Value)| {
        let mut rows = turn("turn", "Fixture finished", finished()).to_vec();
        change(&mut rows[2]["payload"]);
        rows
    };
    let question = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"call","arguments":"{\"questions\":[{\"id\":\"mode\",\"question\":\"Choose a mode?\",\"options\":[{\"label\":\"Safe\"}]}]}"}});
    let mut asked = turn("turn", "Fixture finished", finished()).to_vec();
    asked.insert(1, question);
    for rows in [
        ended(|end| end["error"] = json!({"message":"fixture"})),
        ended(|end| end["status"] = json!("interrupted")),
        // Copied by a fork created after the turn.
        ended(|end| end["completed_at"] = json!(1_767_225_000)),
        asked,
        turn("turn", "请确认测试结果。", finished()).to_vec(),
        turn(
            "turn",
            "<proposed_plan>\nFixture plan\n</proposed_plan>",
            finished(),
        )
        .to_vec(),
    ] {
        let fixture = Fixture::new();
        fixture.write(&rows);
        fixture.run().await;
        assert!(fixture.pushed().is_empty(), "{rows:?}");
        assert_eq!(fixture.claims(), 0, "{rows:?}");
    }

    let fixture = Fixture::new();
    fixture.write(&turn("turn", "Fixture finished", finished()));
    rusqlite::Connection::open(fixture.config.codex.home.join("state_5.sqlite"))
        .unwrap()
        .execute("UPDATE threads SET thread_source='subagent'", [])
        .unwrap();
    fixture.run().await;
    assert!(fixture.pushed().is_empty());
}

#[tokio::test]
async fn a_completion_waiting_for_its_commands_stays_one_delivery() {
    for hook_first in [true, false] {
        let fixture = Fixture::new();
        let lock = fs::File::create(
            fixture
                .config
                .codex
                .home
                .join(format!("thread-writer-locks/{THREAD}.lock")),
        )
        .unwrap();
        lock.try_lock().unwrap();
        let timestamp = jiff::Timestamp::now().to_string();
        let mut rows = turn("turn", "Fixture finished", finished()).to_vec();
        rows[2]["timestamp"] = json!(timestamp);
        rows.insert(1, json!({"timestamp":timestamp,"type":"world_state","payload":{"state":{"command_sessions":{"sessions":{"7":{"session_id":7,"status":"Running"}}}}}}));
        fixture.write(&rows);
        if hook_first {
            fixture.hook("turn", "Fixture finished early").await;
        }
        fixture.run().await;
        fixture.append(json!({"type":"event_msg","payload":{"type":"token_count"}}));
        fixture.run().await;
        assert!(fixture.pushed().is_empty());
        let held: Vec<String> = rusqlite::Connection::open(fixture.db.path())
            .unwrap()
            .prepare("SELECT status FROM probe_notification_deliveries")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(held, ["held"], "{hook_first}");
    }
}
