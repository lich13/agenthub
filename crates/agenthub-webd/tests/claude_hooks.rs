use agenthub_core::{
    claude::{
        self,
        hooks::{self, ClaudeHooksAction, ClaudeHooksRequest},
        ClaudePaths,
    },
    config::Config,
    db::PanelDb,
    native_probe::{NativeProvider, NativeScan},
    platform::PlatformKind,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU16, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    root: PathBuf,
    paths: ClaudePaths,
    transcript: PathBuf,
    config_path: PathBuf,
    config: Config,
    db: PanelDb,
    binary: PathBuf,
    requests: Arc<Mutex<Vec<Value>>>,
    reply_code: Arc<AtomicU16>,
    stop: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}

/// A process registered as the owner of the fixture session, as Claude Code
/// registers itself.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct Owner {
    process: Child,
    registration: PathBuf,
    registered: Value,
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Owner {
    fn new(f: &Fixture) -> Self {
        let cwd = f.root.canonicalize().unwrap();
        let executable = cwd.join("owner/claude");
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::copy("/bin/sleep", &executable).unwrap();
        // macOS kills a relocated copy of a platform binary on launch; an
        // ad-hoc signature turns the copy into an ordinary executable.
        #[cfg(target_os = "macos")]
        assert!(Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&executable)
            .output()
            .unwrap()
            .status
            .success());
        let process = Command::new(&executable)
            .arg("60")
            .current_dir(&cwd)
            .spawn()
            .unwrap();
        let started = Command::new("/bin/ps")
            .args(["-p", &process.id().to_string(), "-o", "lstart="])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .unwrap();
        let domain = if cfg!(target_os = "macos") {
            "darwin".to_owned()
        } else {
            format!(
                "linux:{}:{}",
                fs::read_to_string("/etc/machine-id").unwrap().trim(),
                fs::read_link("/proc/self/ns/pid").unwrap().display()
            )
        };
        let registration = f
            .paths
            .config
            .join(format!("sessions/{}.json", process.id()));
        fs::create_dir_all(registration.parent().unwrap()).unwrap();
        // The session works in the directory its owner was started in.
        f.append(json!({"type":"custom-title","customTitle":"Fixture","sessionId":"session-fixture","cwd":cwd}));
        Self {
            registered: json!({"pid":process.id(),"sessionId":"session-fixture","cwd":cwd,"procStart":String::from_utf8(started.stdout).unwrap().trim(),"startedAt":now_ms(),"pidDomain":domain}),
            process,
            registration,
        }
    }
    fn report(&mut self, status: &str, at_ms: i64) {
        self.registered["status"] = status.into();
        self.registered["statusUpdatedAt"] = at_ms.into();
        let written = self.registration.with_extension("new");
        fs::write(&written, self.registered.to_string()).unwrap();
        fs::rename(written, &self.registration).unwrap();
    }
}
fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

struct Monitor(Child);
impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("agenthub-claude-hook-{}", uuid::Uuid::new_v4()));
        let paths = ClaudePaths {
            config: root.join("claude"),
            projects: root.join("claude/projects"),
        };
        let transcript = paths.projects.join("fixture/session.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("codex/sessions")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reply_code = Arc::new(AtomicU16::new(200));
        let response_code = reply_code.clone();
        let (captured, stopped) = (requests.clone(), stop.clone());
        let server = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                // macOS can inherit the listener's nonblocking flag. Wait for
                // the request instead of dropping a just-accepted connection.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                while let Ok(n) = stream.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..n]);
                    if let Some(offset) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&bytes[..offset]);
                        let length = header
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= offset + 4 + length {
                            let payload: Value =
                                serde_json::from_slice(&bytes[offset + 4..offset + 4 + length])
                                    .unwrap();
                            captured.lock().unwrap().push(payload);
                            let code = response_code.load(Ordering::Relaxed);
                            let response = format!("HTTP/1.1 {code} Response\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{{\"code\":{code}}}");
                            let _ = stream.write_all(response.as_bytes());
                            break;
                        }
                    }
                }
            }
        });
        let mut config = Config::for_platform_kind_with_home(PlatformKind::Macos, "/fixture/home");
        config.codex.home = root.join("codex");
        config.paths.data_dir = root.join("data");
        config.paths.db_path = root.join("data/panel.sqlite");
        config.paths.log_dir = root.join("logs");
        config.security.secret_key = "7q9DCmCPyxnTrH3FhrV1sUJol1yqPgscQsBnR-mXA2E".into();
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = url;
        config.probe.notifications.notify_grok = false;
        config.probe.notifications.sound = Some("bell".into());
        config.probe.notifications.url = Some("https://example.invalid/thread".into());
        let config_path = root.join("config.toml");
        fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
        let db = PanelDb::open_with_secret_box(&config.paths.db_path, config.secret_box().unwrap())
            .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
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
        let binary = PathBuf::from(env!("CARGO_BIN_EXE_agenthub-webd"))
            .canonicalize()
            .unwrap();
        // Cargo places test executables in the profile's `deps` directory or,
        // with the per-package layout, deeper below the same profile directory.
        let test_binary = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(
            binary
                .parent()
                .is_some_and(|profile| test_binary.starts_with(profile)),
            "must launch this build's CLI"
        );
        hooks::manage_file(
            &paths.config.join("settings.json"),
            hooks::HookProvider::Claude.handler(),
            hooks::HookProvider::Claude.label(),
            &binary,
            &config_path,
            ClaudeHooksRequest {
                action: ClaudeHooksAction::Install,
                confirmed: true,
            },
        )
        .unwrap();
        Self {
            root,
            paths,
            transcript,
            config_path,
            config,
            db,
            binary,
            requests,
            reply_code,
            stop,
            server: Some(server),
        }
    }
    fn append(&self, value: Value) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.transcript)
            .unwrap();
        writeln!(file, "{value}").unwrap();
    }
    fn user(&self, uuid: &str, parent: Option<&str>, prompt: &str) {
        self.append(json!({"type":"user","uuid":uuid,"parentUuid":parent,"promptId":prompt,"sessionId":"session-fixture","version":"2.1.284","cwd":"/fixture/project","timestamp":jiff::Timestamp::now().to_string(),"message":{"role":"user","content":"Synthetic prompt"}}));
    }
    fn complete(&self) {
        self.append(json!({"type":"assistant","uuid":"answer-one","parentUuid":"message-one","sessionId":"session-fixture","timestamp":jiff::Timestamp::now().to_string(),"message":{"role":"assistant","content":"**完成**\n- 已核对 🙂","stop_reason":"end_turn"}}));
    }
    fn input(&self, event: &str, subtype: &str, prompt: &str) -> Value {
        json!({"session_id":"session-fixture","prompt_id":prompt,"transcript_path":self.transcript,"hook_event_name":event,"notification_type":subtype,"message":"**请确认**\n选择蓝色或绿色。","last_assistant_message":"**完成**\n- 已核对 🙂","error":"rate_limit","error_details":"private fixture error details"})
    }
    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .args(["--config", self.config_path.to_str().unwrap()])
            // Every provider root the CLI may read stays inside the fixture.
            .env("HOME", self.root.join("home"))
            .env("CLAUDE_CONFIG_DIR", &self.paths.config)
            .env("GROK_HOME", self.root.join("grok"))
            .env("PI_CODING_AGENT_DIR", self.root.join("pi-agent"))
            .env(
                "PI_CODING_AGENT_SESSION_DIR",
                self.root.join("pi-agent/sessions"),
            )
            .env("ANTIGRAVITY_HOME", self.root.join("antigravity"))
            .env("ANTIGRAVITY_CLI_HOME", self.root.join("antigravity-cli"))
            .env("DSH_HOME", self.root.join("dsh"));
        command
    }
    fn hook(&self, value: &Value) {
        let mut child = self
            .command()
            .arg("claude-hook")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(value.to_string().as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("private fixture"));
    }
    fn monitor(&self) -> Monitor {
        Monitor(
            self.command()
                .args(["probe", "monitor-errors"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
    fn wait_count(&self, count: usize) {
        let start = Instant::now();
        while self.requests.lock().unwrap().len() < count
            && start.elapsed() < Duration::from_secs(10)
        {
            thread::sleep(Duration::from_millis(20));
        }
        let reasons = Connection::open(&self.config.paths.db_path).unwrap()
            .prepare("SELECT status, json_extract(outcome_json, '$.reason') FROM probe_notification_deliveries").unwrap()
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(
            self.requests.lock().unwrap().len(),
            count,
            "delivery states: {reasons:?}"
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(server) = self.server.take() {
            server.join().unwrap();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn real_cli_hooks_and_polling_share_one_claim_per_prompt_category() {
    let f = Fixture::new();
    f.user("message-one", None, "prompt-one");
    f.complete();
    let context = claude::notification_context(&f.paths, &f.transcript).unwrap();
    f.db.stage_native_notifications_from_config(
        NativeProvider::Claude,
        &NativeScan {
            streams: vec![context.stream],
            errors: 0,
            needs_followup: false,
        },
        &|| Ok(f.config.clone()),
        true,
        true,
    )
    .unwrap();
    let monitor = f.monitor();
    let completion = f.input("Stop", "", "prompt-one");
    thread::scope(|scope| {
        scope.spawn(|| f.hook(&completion));
        scope.spawn(|| f.hook(&completion));
    });
    f.user("message-two", Some("answer-one"), "prompt-two");
    for event in [
        f.input("Notification", "permission_prompt", "prompt-one"),
        f.input("Notification", "elicitation_dialog", "prompt-one"),
        f.input("StopFailure", "", "prompt-two"),
    ] {
        f.hook(&event);
        f.hook(&event);
    }
    f.hook(&f.input("Notification", "idle_prompt", "prompt-one"));
    let context = claude::notification_context(&f.paths, &f.transcript).unwrap();
    f.db.stage_native_notifications_from_config(
        NativeProvider::Claude,
        &NativeScan {
            streams: vec![context.stream],
            errors: 0,
            needs_followup: false,
        },
        &|| Ok(f.config.clone()),
        true,
        true,
    )
    .unwrap();
    f.wait_count(4);
    thread::sleep(Duration::from_millis(250));
    drop(monitor);
    let requests = f.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let statuses: Vec<_> = requests
        .iter()
        .map(|v| v["title"].as_str().unwrap().split('｜').nth(1).unwrap())
        .collect();
    assert_eq!(statuses, vec!["完成", "需要授权", "需要回复", "失败"]);
    for request in requests.iter() {
        assert_eq!(request["group"], "AgentHub｜Claude Code");
        assert_eq!(request["sound"], "bell");
        assert_eq!(request["url"], "https://example.invalid/thread");
        let body = request["body"].as_str().unwrap();
        assert!(!body.contains("fixture") && !body.contains('*'));
        assert!(body.chars().count() <= 300);
    }
    assert_eq!(requests[1]["level"], "timeSensitive");
    assert_eq!(requests[2]["level"], "timeSensitive");
    assert_eq!(requests[0]["level"], "active");
}

#[test]
fn unflushed_prompt_is_encrypted_then_correlated_after_a_new_turn_without_uuid_guessing() {
    let f = Fixture::new();
    f.user("message-old", None, "prompt-old");
    f.hook(&f.input("Stop", "", "prompt-late"));
    assert!(f.requests.lock().unwrap().is_empty());
    let connection = Connection::open(f.db.path()).unwrap();
    let (status, encrypted): (String,bool) = connection.query_row("SELECT status,ciphertext IS NOT NULL FROM probe_notification_deliveries WHERE event_key LIKE 'claude-hook:%'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(status, "pending");
    assert!(encrypted);
    f.user("message-one", Some("message-old"), "prompt-late");
    f.complete();
    f.user("message-two", Some("answer-one"), "prompt-next");
    connection
        .execute("UPDATE probe_notification_deliveries SET next_ms=0", [])
        .unwrap();
    let monitor = f.monitor();
    f.wait_count(1);
    drop(monitor);
    f.hook(&f.input("Stop", "", "message-two"));
    assert_eq!(
        f.requests.lock().unwrap().len(),
        1,
        "message uuid must never become prompt identity"
    );
}

#[test]
fn hook_stdin_stall_is_bounded_and_disabling_notifications_prevents_delivery() {
    let f = Fixture::new();
    let start = Instant::now();
    let mut child = f
        .command()
        .arg("claude-hook")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _held_stdin = child.stdin.take().unwrap();
    assert!(child.wait_with_output().unwrap().stdout.is_empty());
    assert!(start.elapsed() < Duration::from_secs(8));
    let mut config = f.config.clone();
    config.probe.notifications.enabled = false;
    fs::write(&f.config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
    f.user("message-one", None, "prompt-one");
    f.complete();
    f.hook(&f.input("Stop", "", "prompt-one"));
    assert!(f.requests.lock().unwrap().is_empty());
}

#[test]
fn idle_never_replays_a_baselined_terminal_record() {
    let f = Fixture::new();
    f.user("message-one", None, "prompt-one");
    f.complete();
    let context = claude::notification_context(&f.paths, &f.transcript).unwrap();
    let scan = NativeScan {
        streams: vec![context.stream],
        errors: 0,
        needs_followup: false,
    };
    let mut disabled = f.config.clone();
    disabled.probe.notifications.notify_claude = false;
    f.db.stage_native_notifications_from_config(
        NativeProvider::Claude,
        &scan,
        &|| Ok(disabled.clone()),
        false,
        true,
    )
    .unwrap();
    f.db.stage_native_notifications_from_config(
        NativeProvider::Claude,
        &scan,
        &|| Ok(f.config.clone()),
        false,
        true,
    )
    .unwrap();
    f.hook(&f.input("Notification", "idle_prompt", "prompt-one"));
    assert!(f.requests.lock().unwrap().is_empty());
}

#[test]
fn installing_hooks_preserves_an_existing_successful_native_delivery() {
    let f = Fixture::new();
    f.user("message-one", None, "prompt-one");
    f.complete();
    let context = claude::notification_context(&f.paths, &f.transcript).unwrap();
    f.db.stage_native_notifications_from_config(
        NativeProvider::Claude,
        &NativeScan {
            streams: vec![context.stream],
            errors: 0,
            needs_followup: false,
        },
        &|| Ok(f.config.clone()),
        false,
        true,
    )
    .unwrap();
    let delivery =
        f.db.pending_native_deliveries_with_retired(10, None)
            .unwrap()
            .0
            .remove(0);
    assert!(f.db.claim_native_delivery(&delivery.event_key).unwrap());
    f.db.finish_native_delivery(
        &delivery,
        json!({"sent":true,"skipped":false,"status":"sent"}),
    )
    .unwrap();
    f.hook(&f.input("Stop", "", "prompt-one"));
    f.hook(&f.input("Notification", "idle_prompt", "prompt-one"));
    assert!(f.requests.lock().unwrap().is_empty());
}

#[test]
fn an_unreadable_transcript_waits_unclaimed_without_blocking_other_deliveries() {
    let f = Fixture::new();
    f.user("message-one", None, "prompt-one");
    f.complete();
    let readable = fs::read_to_string(&f.transcript).unwrap();
    let other = |name: &str, age: jiff::SignedDuration| {
        let rows: String = readable
            .lines()
            .map(|line| {
                let mut row: Value = serde_json::from_str(line).unwrap();
                row["sessionId"] = format!("session-{name}").into();
                row["timestamp"] = (jiff::Timestamp::now() - age).to_string().into();
                format!("{row}\n")
            })
            .collect();
        let path = f.transcript.with_file_name(format!("{name}.jsonl"));
        fs::write(&path, &rows).unwrap();
        (path, rows)
    };
    let (broken, rows) = other("broken", jiff::SignedDuration::ZERO);
    let (old, old_rows) = other("old", jiff::SignedDuration::from_hours(2));
    Connection::open(&f.config.paths.db_path)
        .unwrap()
        .execute("UPDATE native_probe_providers SET activated_ms=0", [])
        .unwrap();
    let streams: Vec<_> = [&f.transcript, &broken, &old]
        .map(|path| claude::notification_context(&f.paths, path).unwrap().stream)
        .into();
    f.db.stage_native_notifications_from_config(
        NativeProvider::Claude,
        &NativeScan {
            streams,
            errors: 0,
            needs_followup: false,
        },
        &|| Ok(f.config.clone()),
        true,
        true,
    )
    .unwrap();
    fs::write(&broken, format!("{rows}broken\n")).unwrap();
    fs::write(&old, format!("{old_rows}broken\n")).unwrap();

    let monitor = f.monitor();
    f.wait_count(1);
    thread::sleep(Duration::from_millis(250));
    drop(monitor);
    let waiting =
        f.db.pending_native_deliveries_with_retired(10, None)
            .unwrap()
            .0;
    // An event this old is given up instead of being tried forever.
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].thread_id, "session-broken");

    fs::write(&broken, &rows).unwrap();
    let monitor = f.monitor();
    f.wait_count(2);
    drop(monitor);
}

#[test]
fn stale_failures_and_stops_without_terminal_evidence_do_not_send() {
    let f = Fixture::new();
    f.user("message-one", None, "prompt-one");
    f.user("message-two", Some("message-one"), "prompt-two");
    f.hook(&f.input("StopFailure", "", "prompt-one"));
    f.hook(&f.input("Stop", "", "prompt-two"));
    assert!(f.requests.lock().unwrap().is_empty());
    let conn = Connection::open(&f.config.paths.db_path).unwrap();
    let pending: i64 = conn.query_row("SELECT count(*) FROM probe_notification_deliveries WHERE status='pending' AND ciphertext IS NOT NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(
        pending, 1,
        "unwritten terminal evidence stays in the bounded queue"
    );
}

#[test]
fn failure_retry_is_discarded_after_recovery_and_clears_queued_body() {
    let f = Fixture::new();
    f.user("message-one", None, "prompt-one");
    f.reply_code.store(503, Ordering::Relaxed);
    f.hook(&f.input("StopFailure", "", "prompt-one"));
    f.wait_count(1);
    f.append(json!({"type":"assistant","uuid":"resumed","parentUuid":"message-one","sessionId":"session-fixture","timestamp":jiff::Timestamp::now().to_string(),"message":{"role":"assistant","content":"Working again","stop_reason":null}}));
    f.reply_code.store(200, Ordering::Relaxed);
    let conn = Connection::open(&f.config.paths.db_path).unwrap();
    conn.execute(
        "UPDATE probe_notification_deliveries SET next_ms=0 WHERE status='pending'",
        [],
    )
    .unwrap();
    let monitor = f.monitor();
    let start = Instant::now();
    loop {
        let remaining: i64 = conn
            .query_row(
                "SELECT count(*) FROM probe_notification_deliveries WHERE ciphertext IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if remaining == 0 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "stale retry must reach a terminal outcome"
        );
        thread::sleep(Duration::from_millis(20));
    }
    drop(monitor);
    assert_eq!(
        f.requests.lock().unwrap().len(),
        1,
        "a recovered failure must not be retried"
    );
}

#[test]
fn same_turn_recovery_completion_and_cancellation_reject_late_failure_hooks() {
    for recovery in ["resume", "complete", "cancel"] {
        let f = Fixture::new();
        f.user("message-one", None, "prompt-one");
        f.append(json!({"type":"assistant","uuid":"error-one","parentUuid":"message-one","sessionId":"session-fixture","isApiErrorMessage":true,"timestamp":jiff::Timestamp::now().to_string(),"message":{"role":"assistant","content":"API error fixture","stop_reason":"end_turn"}}));
        match recovery {
            "resume" => f.append(json!({"type":"assistant","uuid":"resumed","parentUuid":"error-one","sessionId":"session-fixture","timestamp":jiff::Timestamp::now().to_string(),"message":{"role":"assistant","content":"Working again","stop_reason":null}})),
            "complete" => f.append(json!({"type":"assistant","uuid":"done","parentUuid":"error-one","sessionId":"session-fixture","timestamp":jiff::Timestamp::now().to_string(),"message":{"role":"assistant","content":"Done","stop_reason":"end_turn"}})),
            _ => f.append(json!({"type":"system","subtype":"cancelled"})),
        }
        f.hook(&f.input("StopFailure", "", "prompt-one"));
        assert!(f.requests.lock().unwrap().is_empty(), "{recovery}");
        let conn = Connection::open(&f.config.paths.db_path).unwrap();
        let pending: i64 = conn
            .query_row(
                "SELECT count(*) FROM probe_notification_deliveries WHERE ciphertext IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pending, 0, "{recovery}");
    }
}

#[test]
fn polling_rechecks_failed_turns_but_delivers_valid_historical_completion() {
    for kind in ["failure", "completion"] {
        let f = Fixture::new();
        f.user("message-one", None, "prompt-one");
        if kind == "completion" {
            f.complete();
        } else {
            f.append(json!({"type":"result","subtype":"error_during_execution","is_error":true,"errors":["fixture failure"],"timestamp":jiff::Timestamp::now().to_string()}));
        }
        let context = claude::notification_context(&f.paths, &f.transcript).unwrap();
        f.db.stage_native_notifications_from_config(
            NativeProvider::Claude,
            &NativeScan {
                streams: vec![context.stream],
                errors: 0,
                needs_followup: false,
            },
            &|| Ok(f.config.clone()),
            false,
            true,
        )
        .unwrap();
        f.user(
            "message-two",
            Some(if kind == "completion" {
                "answer-one"
            } else {
                "message-one"
            }),
            "prompt-two",
        );
        let monitor = f.monitor();
        let start = Instant::now();
        loop {
            if !f.db.list_probe_events(10).unwrap().is_empty() {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "native delivery did not settle"
            );
            thread::sleep(Duration::from_millis(20));
        }
        drop(monitor);
        let events = f.db.list_probe_events(10).unwrap();
        assert_eq!(
            events[0].payload["bark_status"],
            if kind == "completion" {
                "sent"
            } else {
                "skipped"
            }
        );
        assert_eq!(
            f.requests.lock().unwrap().len(),
            usize::from(kind == "completion")
        );
    }
}

/// Status, attempts, and reason of every queued notification.
fn deliveries(f: &Fixture) -> Vec<(String, i64, Option<String>)> {
    Connection::open(&f.config.paths.db_path)
        .unwrap()
        .prepare("SELECT status,attempts,json_extract(outcome_json,'$.reason') FROM probe_notification_deliveries ORDER BY rowid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_stop_waits_for_the_transcript_and_its_owner_and_sends_by_itself() {
    let f = Fixture::new();
    let mut owner = Owner::new(&f);
    f.user("message-one", None, "prompt-one");
    owner.report("busy", now_ms());
    let started = Instant::now();
    thread::scope(|scope| {
        let hook = scope.spawn(|| f.hook(&f.input("Stop", "", "prompt-one")));
        thread::sleep(Duration::from_millis(300));
        f.complete();
        thread::sleep(Duration::from_millis(300));
        assert!(f.requests.lock().unwrap().is_empty());
        owner.report("idle", now_ms());
        hook.join().unwrap();
    });
    assert!(started.elapsed() < Duration::from_secs(5));
    // No monitor runs: the hook sent it, with one attempt.
    assert_eq!(f.requests.lock().unwrap().len(), 1);
    let sent: Vec<_> = deliveries(&f)
        .into_iter()
        .filter(|(status, ..)| status == "sent")
        .collect();
    assert_eq!(sent, [("sent".into(), 1, None)]);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_stop_never_reports_a_turn_its_owner_is_still_busy_with() {
    for continued in [false, true] {
        let f = Fixture::new();
        let mut owner = Owner::new(&f);
        owner.report("busy", now_ms());
        f.user("message-one", None, "prompt-one");
        f.complete();
        let mut stop = f.input("Stop", "", "prompt-one");
        stop["background_tasks"] = json!([]);
        f.hook(&stop);
        assert!(f.requests.lock().unwrap().is_empty());
        assert_eq!(
            deliveries(&f),
            [("pending".into(), 0, Some("claude_terminal_pending".into()))]
        );
        if continued {
            // Another Stop hook sent Claude back to work.
            f.append(json!({"type":"assistant","uuid":"more","parentUuid":"answer-one","sessionId":"session-fixture","timestamp":jiff::Timestamp::now().to_string(),"message":{"role":"assistant","content":[{"type":"tool_use","id":"call","name":"Bash","input":{"command":"true"}}],"stop_reason":"tool_use"}}));
        } else {
            owner.report("idle", now_ms());
        }
        Connection::open(f.db.path())
            .unwrap()
            .execute("UPDATE probe_notification_deliveries SET next_ms=0", [])
            .unwrap();
        let monitor = f.monitor();
        let settled = Instant::now();
        while deliveries(&f)[0].0 != "skipped" && settled.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(20));
        }
        f.wait_count(usize::from(!continued));
        drop(monitor);
        assert_eq!(deliveries(&f)[0].0, "skipped", "continued: {continued}");
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_stop_waits_for_commands_of_its_own_prompt_only() {
    let f = Fixture::new();
    let mut owner = Owner::new(&f);
    // Long enough ago for the quiet period after a command to be over.
    let ended_ms = now_ms() - 60_000;
    let record = |mut row: Value| {
        row["sessionId"] = "session-fixture".into();
        row["timestamp"] = jiff::Timestamp::from_millisecond(ended_ms)
            .unwrap()
            .to_string()
            .into();
        f.append(row);
    };
    let turn = |number: usize, parent: Option<&str>, starts: Option<&str>| {
        let id = |name: &str| format!("{name}-{number}");
        record(
            json!({"type":"user","uuid":id("ask"),"parentUuid":parent,"promptId":id("prompt"),"origin":{"kind":"human"},"message":{"role":"user","content":"Fixture request"}}),
        );
        let mut last = id("ask");
        if let Some(task) = starts {
            record(
                json!({"type":"assistant","uuid":id("call"),"parentUuid":last,"message":{"role":"assistant","content":[{"type":"tool_use","id":id("bash"),"name":"Bash","input":{"command":"sleep 600"}}],"stop_reason":"tool_use"}}),
            );
            record(
                json!({"type":"user","uuid":id("result"),"parentUuid":id("call"),"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id("bash"),"content":"Started"}]},"toolUseResult":{"stdout":"","stderr":"","backgroundTaskId":task}}),
            );
            last = id("result");
        }
        record(
            json!({"type":"assistant","uuid":id("answer"),"parentUuid":last,"message":{"role":"assistant","content":"Fixture ready","stop_reason":"end_turn"}}),
        );
    };
    let stop = |number: usize, tasks: &[&str]| {
        let mut stop = f.input("Stop", "", &format!("prompt-{number}"));
        stop["background_tasks"] = tasks
            .iter()
            .map(|id| json!({"id":id,"type":"shell","status":"running","description":"Fixture"}))
            .collect();
        f.hook(&stop);
    };
    owner.report("shell", ended_ms);
    // A server started for an earlier prompt runs on.
    turn(1, None, Some("server"));
    turn(2, Some("answer-1"), None);
    stop(2, &["server"]);
    assert_eq!(f.requests.lock().unwrap().len(), 1);
    // The build of this prompt runs next to it.
    turn(3, Some("answer-2"), Some("build"));
    stop(3, &["server", "build"]);
    assert_eq!(f.requests.lock().unwrap().len(), 1);
    assert_eq!(deliveries(&f).last().unwrap().0, "held");
    record(
        json!({"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>build</task-id>\n<status>completed</status>\n<summary>Fixture</summary>\n</task-notification>"}),
    );
    let monitor = f.monitor();
    f.wait_count(2);
    drop(monitor);
}
