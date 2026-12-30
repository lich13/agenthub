//! Hooks answer their host at once; a helper of the same build delivers.
use agenthub_core::{
    config::Config,
    db::{PanelDb, CODEX_COMPLETION_BASELINE},
    native_probe::{NativeProvider, NativeScan},
    platform::PlatformKind,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

const THREAD: &str = "11111111-1111-4111-8111-111111111111";
const GROK: &str = "00000000-0000-4000-8000-000000000021";

/// A loopback push server that answers nothing until [`Fixture::answer`].
struct Fixture {
    root: PathBuf,
    config: Config,
    db: PanelDb,
    requests: mpsc::Receiver<Value>,
    answering: Arc<AtomicBool>,
}

impl Fixture {
    fn new(select: impl FnOnce(&mut Config)) -> Self {
        let root =
            std::env::temp_dir().join(format!("agenthub-detached-hook-{}", uuid::Uuid::new_v4()));
        for directory in ["home", "codex/sessions", "grok/sessions", "data"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config =
            Config::for_platform_kind_with_home(PlatformKind::Macos, root.join("home"));
        config.codex.home = root.join("codex");
        config.paths.data_dir = root.join("data");
        config.paths.db_path = root.join("data/panel.sqlite");
        config.paths.log_dir = root.join("logs");
        config.security.secret_key = "7q9DCmCPyxnTrH3FhrV1sUJol1yqPgscQsBnR-mXA2E".into();
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url =
            format!("http://{}", listener.local_addr().unwrap());
        config.probe.notifications.notify_codex = false;
        config.probe.notifications.notify_claude = false;
        config.probe.notifications.notify_grok = false;
        select(&mut config);
        fs::write(root.join("config.toml"), toml::to_string(&config).unwrap()).unwrap();
        let db = PanelDb::open_with_secret_box(&config.paths.db_path, config.secret_box().unwrap())
            .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        db.sync_notification_channels_from_config(&|| Ok(config.clone()))
            .unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Grok,
            &NativeScan::default(),
            &|| Ok(config.clone()),
            false,
            true,
        )
        .unwrap();
        let answering = Arc::new(AtomicBool::new(false));
        let (sender, requests) = mpsc::channel();
        let answer = answering.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let Some(payload) = read_request(&mut stream) else {
                    continue;
                };
                if sender.send(payload).is_err() {
                    return;
                }
                wait_until(|| answer.load(Ordering::Relaxed));
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"code\":200}",
                );
            }
        });
        Self {
            root,
            config,
            db,
            requests,
            answering,
        }
    }

    /// Runs the hook as the leader of its own process group and, once it
    /// returned, takes that group down as a closing host would.
    fn hook(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(args)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let group = format!("-{}", child.id());
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let _ = Command::new("kill")
            .args(["-KILL", "--", &group])
            .stderr(Stdio::null())
            .status();
        output
    }

    /// One main thread whose rollout holds `rows`; returns its Stop hook input.
    fn codex_thread(&self, rows: &[Value]) -> Value {
        let rollout = self.root.join("codex/sessions/rollout-fixture.jsonl");
        let mut all = vec![
            json!({"type":"session_meta","payload":{"id":THREAD,"timestamp":"2026-01-01T00:00:00Z","cwd":"/fixture"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-fixture"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Fixture finished"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-fixture"}}}),
        ];
        all.extend_from_slice(rows);
        fs::write(&rollout, lines(&all)).unwrap();
        let state = Connection::open(self.config.codex.home.join("state_5.sqlite")).unwrap();
        state
            .execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT, source TEXT, thread_source TEXT, updated_at INTEGER, rollout_path TEXT);")
            .unwrap();
        state
            .execute(
                "INSERT INTO threads VALUES (?1, 'Fixture', 'Fixture', 'cli', 'user', 0, ?2)",
                params![THREAD, rollout.to_str().unwrap()],
            )
            .unwrap();
        json!({
            "hook_event_name": "Stop",
            "session_id": THREAD,
            "turn_id": "turn-fixture",
            "transcript_path": rollout,
            "last_assistant_message": "Fixture finished",
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agenthub-webd"));
        command
            .arg("--config")
            .arg(self.root.join("config.toml"))
            .args(args)
            .env_remove("GROK_SESSION_ID");
        // Every provider root the CLI may read stays inside the fixture.
        for (name, directory) in [
            ("HOME", "home"),
            ("GROK_HOME", "grok"),
            ("CLAUDE_CONFIG_DIR", "claude"),
            ("DSH_HOME", "dsh"),
            ("PI_CODING_AGENT_DIR", "pi-agent"),
            ("PI_CODING_AGENT_SESSION_DIR", "pi-agent/sessions"),
            ("ANTIGRAVITY_HOME", "antigravity"),
            ("ANTIGRAVITY_CLI_HOME", "antigravity-cli"),
        ] {
            command.env(name, self.root.join(directory));
        }
        command
    }

    fn pushed(&self) -> Value {
        self.requests.recv_timeout(Duration::from_secs(8)).unwrap()
    }

    fn answer(&self) {
        self.answering.store(true, Ordering::Relaxed);
    }

    /// Every helper names this fixture's configuration on its command line.
    fn finish(self) {
        self.answer();
        let config = self.root.join("config.toml");
        wait_until(|| {
            !Command::new("pgrep")
                .arg("-f")
                .arg(&config)
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success()
        });
        assert!(self.requests.try_recv().is_err(), "one push per turn");
        drop(self.db);
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn wait_until(ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(12), "timed out");
        thread::sleep(Duration::from_millis(20));
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Value> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let read = stream.read(&mut buffer).ok().filter(|read| *read > 0)?;
        bytes.extend_from_slice(&buffer[..read]);
        let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let length = String::from_utf8_lossy(&bytes[..end])
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|value| value.trim().parse::<usize>().ok())
            })?;
        if bytes.len() >= end + 4 + length {
            return serde_json::from_slice(&bytes[end + 4..end + 4 + length]).ok();
        }
    }
}

fn lines(rows: &[Value]) -> String {
    rows.iter().map(|row| format!("{row}\n")).collect()
}

#[test]
fn grok_hook_leaves_the_unfinished_turn_to_its_helper() {
    let fixture = Fixture::new(|config| {
        config.probe.notifications.notify_grok = true;
        config.probe.notifications.notify_grok_completion = true;
        config.probe.notifications.notify_grokbot = false;
    });
    let now = jiff::Timestamp::now().as_millisecond() + 1_000;
    let session = fixture.root.join("grok/sessions/workspace").join(GROK);
    fs::create_dir_all(&session).unwrap();
    fs::write(
        session.join("summary.json"),
        json!({"info":{"id":GROK,"cwd":"/workspace/fixture"},"generated_title":"Fixture","num_messages":2}).to_string(),
    )
    .unwrap();
    let events = [
        json!({"type":"turn_started","session_id":GROK,"session_relationship":"primary","ts":now-500}),
        json!({"type":"turn_ended","outcome":"completed","ts":now}),
    ];
    fs::write(session.join("events.jsonl"), lines(&events[..1])).unwrap();
    fs::write(session.join("updates.jsonl"), "").unwrap();

    // Grok closes the turn only after its Stop hook returned.
    let output = fixture.hook(&["grok-hook"], &json!({"sessionId":GROK}).to_string());
    assert!(output.status.success());
    assert!(output.stdout.is_empty() && output.stderr.is_empty());

    fs::write(
        session.join("updates.jsonl"),
        lines(&[
            json!({"timestamp":now-250,"params":{"sessionId":GROK,"_meta":{"promptId":"fixture-prompt"},"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Fixture reply"}}}}),
            json!({"timestamp":now,"params":{"sessionId":GROK,"update":{"sessionUpdate":"turn_completed","prompt_id":"fixture-prompt","stop_reason":"end_turn"}}}),
        ]),
    )
    .unwrap();
    fs::write(session.join("events.jsonl"), lines(&events)).unwrap();
    assert!(fixture.pushed().to_string().contains("Fixture reply"));
    fixture.answer();
    let sent = || {
        Connection::open(fixture.db.path())
            .unwrap()
            .query_row(
                "SELECT count(*) FROM native_probe_deliveries WHERE provider='grok' AND status='sent'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    wait_until(|| sent() == 1);
    fixture.finish();
}

#[test]
fn codex_stop_hook_answers_before_the_push_server_does() {
    let fixture = Fixture::new(|config| {
        config.probe.notifications.notify_codex = true;
        config.probe.notifications.notify_completion = true;
    });
    let payload = fixture.codex_thread(&[]);

    let output = fixture.hook(&["probe", "hook-stop"], &payload.to_string());
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "{\"continue\":true,\"suppressOutput\":false}\n"
    );
    assert!(output.stderr.is_empty());

    assert!(fixture.pushed().to_string().contains("Fixture finished"));
    // The host already has its answer while the push still waits for one.
    assert!(fixture.db.list_probe_events(10).unwrap().is_empty());
    fixture.answer();
    wait_until(|| !fixture.db.list_probe_events(10).unwrap().is_empty());
    let events = fixture.db.list_probe_events(10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["bark"]["sent"], true);
    fixture.finish();
}

#[test]
fn codex_stop_hook_answers_when_it_cannot_deliver() {
    let fixture = Fixture::new(|_| ());
    let broken_input = fixture.hook(&["probe", "hook-stop"], "{");
    fs::write(fixture.root.join("config.toml"), "[probe").unwrap();
    let broken_config = fixture.hook(&["probe", "hook-stop"], "{}");
    for output in [broken_input, broken_config] {
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "{\"continue\":true,\"suppressOutput\":false}\n"
        );
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains(r#"{"error":"probe_hook_stop_failed","ok":false}"#));
    }
    fixture.finish();
}

#[test]
fn the_monitor_reports_a_codex_turn_whose_hook_never_ran() {
    let fixture = Fixture::new(|config| {
        config.probe.notifications.notify_codex = true;
        config.probe.notifications.notify_completion = true;
    });
    let now = jiff::Timestamp::now().as_millisecond();
    let payload = fixture.codex_thread(&[json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-fixture","last_agent_message":"Fixture finished","completed_at":now / 1_000 - 10}})]);
    // Notifications were on before the turn ended.
    fixture
        .db
        .set_setting(
            CODEX_COMPLETION_BASELINE,
            &json!({"enabled":true,"since_ms":now - 60_000}).to_string(),
        )
        .unwrap();
    Connection::open(fixture.db.path())
        .unwrap()
        .execute("UPDATE probe_notification_channels SET activated_ms=0", [])
        .unwrap();
    fixture.answer();
    let mut monitor = fixture
        .command(&["probe", "monitor-errors"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pushed = fixture.requests.recv_timeout(Duration::from_secs(12));
    // A hook that comes late finds the turn already reported.
    let late = fixture.hook(&["probe", "hook-stop"], &payload.to_string());
    monitor.kill().unwrap();
    monitor.wait().unwrap();
    assert!(pushed.unwrap().to_string().contains("Fixture finished"));
    assert!(late.status.success());
    fixture.finish();
}
