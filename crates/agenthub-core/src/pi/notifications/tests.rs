use super::*;
use crate::{
    config::Config,
    db::PanelDb,
    pi::activity::{test_processes, PiProcess},
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime},
};

const CWD: &str = "/Users/example/project";
const PROJECT: &str = "--Users-example-project--";
const SESSION_ID: &str = "fixture-session";
const PID: u32 = 4242;

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).unwrap().to_string()
}

fn row(kind: &str, id: &str, parent: Option<&str>, ms: i64, fields: Value) -> Value {
    let mut row = json!({"type": kind, "id": id, "parentId": parent, "timestamp": iso(ms)});
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    row
}

fn user(id: &str, parent: Option<&str>, ms: i64) -> Value {
    row(
        "message",
        id,
        parent,
        ms,
        json!({"message": {"role": "user", "content": [{"type": "text", "text": "Fixture request"}], "timestamp": ms}}),
    )
}

fn assistant(id: &str, parent: &str, ms: i64, stop: &str, text: &str) -> Value {
    let mut content = vec![json!({"type": "text", "text": text})];
    if stop == "toolUse" {
        content.push(json!({"type": "toolCall", "id": format!("call-{id}"), "name": "bash", "arguments": {}}));
    }
    row(
        "message",
        id,
        Some(parent),
        ms,
        json!({"message": {"role": "assistant", "content": content, "stopReason": stop, "timestamp": ms}}),
    )
}

fn tool_result(id: &str, parent: &str, ms: i64) -> Value {
    row(
        "message",
        id,
        Some(parent),
        ms,
        json!({"message": {"role": "toolResult", "toolCallId": format!("call-{parent}"), "toolName": "bash",
               "content": [{"type": "text", "text": "ok"}], "isError": false, "timestamp": ms}}),
    )
}

fn retract(id: &str, parent: &str, ms: i64, target: &str) -> Value {
    row(
        "context_edit",
        id,
        Some(parent),
        ms,
        json!({"targetId": target, "replacement": null}),
    )
}

struct Fixture {
    agent: PathBuf,
    paths: PiPaths,
    key: String,
    /// Start of the fixture's Pi process.
    started_ms: i64,
    lines: Vec<Value>,
}

impl Fixture {
    fn new() -> Self {
        let agent =
            std::env::temp_dir().join(format!("agenthub-pi-notify-{}", uuid::Uuid::new_v4()));
        let paths = PiPaths::at(&agent);
        fs::create_dir_all(paths.sessions.join(PROJECT)).unwrap();
        test_processes(Some(Vec::new()));
        Self {
            agent,
            paths,
            key: format!("{PROJECT}/2026-01-01T00-00-00-000Z_{SESSION_ID}.jsonl"),
            started_ms: now_ms() - 600_000,
            lines: Vec::new(),
        }
    }

    fn path(&self) -> PathBuf {
        self.paths.sessions.join(&self.key)
    }

    /// Appends entries; the file is rewritten in place, as appending would.
    fn push(&mut self, lines: impl IntoIterator<Item = Value>) {
        self.lines.extend(lines);
        let mut body = format!(
            "{}\n",
            json!({"type": "session", "version": 3, "id": SESSION_ID, "timestamp": iso(self.started_ms), "cwd": CWD})
        );
        for line in &self.lines {
            body.push_str(&format!("{line}\n"));
        }
        fs::write(self.path(), body).unwrap();
    }

    fn age(&self, seconds: u64) {
        fs::File::options()
            .write(true)
            .open(self.path())
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    }

    /// An unregistered Pi process in the session's directory.
    fn unregistered_process(&self) {
        test_processes(Some(vec![self.process()]));
    }

    fn process(&self) -> PiProcess {
        PiProcess {
            pid: PID,
            started_ms: Some(self.started_ms),
            cwd: Some(PathBuf::from(CWD)),
            named: true,
        }
    }

    /// A live, registered Pi process holding the session, with `state`
    /// merged over an idle registration.
    fn register(&self, state: Value) {
        test_processes(Some(vec![self.process()]));
        fs::create_dir_all(&self.paths.status_dir).unwrap();
        let mut record = json!({
            "v": 1, "pid": PID, "startedAtMs": self.started_ms, "sessionId": SESSION_ID,
            "sessionFile": self.path(), "cwd": CWD, "state": "idle", "settled": null,
            "prompt": null, "updatedAtMs": now_ms(),
        });
        record
            .as_object_mut()
            .unwrap()
            .extend(state.as_object().unwrap().clone());
        fs::write(
            self.paths.status_dir.join(format!("{PID}.json")),
            record.to_string(),
        )
        .unwrap();
    }

    fn unregister(&self) {
        let _ = fs::remove_file(self.paths.status_dir.join(format!("{PID}.json")));
        test_processes(Some(Vec::new()));
    }

    fn scan(&self) -> NativeScan {
        let scan = scan(&self.paths).unwrap();
        assert_eq!(scan.errors, 0);
        scan
    }

    fn stream(&self) -> NativeStreamSnapshot {
        let mut scan = self.scan();
        assert_eq!(scan.streams.len(), 1);
        scan.streams.remove(0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.agent);
    }
}

fn settled(leaf: Option<&str>, aborted: bool) -> Value {
    json!({"settled": {"atMs": now_ms(), "leafId": leaf, "aborted": aborted}})
}

fn summary(stream: &NativeStreamSnapshot) -> Vec<(u64, String, String)> {
    stream
        .events
        .iter()
        .map(|event| (event.position, event.turn_id.clone(), event.kind.clone()))
        .collect()
}

#[test]
fn registered_reply_waits_for_the_settle_that_covers_it() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "Done with the fixture."),
    ]);

    f.register(json!({"state": "running"}));
    let stream = f.stream();
    assert!(stream.events.is_empty());
    assert_eq!((stream.record_count, stream.settled_count), (2, 1));

    f.register(settled(Some("a1"), false));
    let stream = f.stream();
    assert_eq!(
        summary(&stream),
        [(2, "turn:a1".to_owned(), "completion".to_owned())]
    );
    assert_eq!(stream.events[0].body, "Done with the fixture.");
    assert_eq!(stream.events[0].timestamp_ms, t + 1);
    assert_eq!(stream.settled_count, 2);
    assert_eq!(stream.id, SESSION_ID);
    assert_eq!(stream.title, "Fixture request");

    // A settle reported before the reply was written belongs to an older run.
    f.register(settled(Some("u1"), false));
    let stream = f.stream();
    assert!(stream.events.is_empty());
    assert_eq!(stream.settled_count, 1);

    // Without a leaf id the settle time decides.
    f.register(json!({"settled": {"atMs": t, "leafId": null, "aborted": false}}));
    assert!(f.stream().events.is_empty());
    f.register(json!({"settled": {"atMs": t + 1, "leafId": null, "aborted": false}}));
    assert_eq!(f.stream().events.len(), 1);

    for state in [settled(Some("a1"), true), json!({"settled": null})] {
        f.register(state);
        let stream = f.stream();
        assert!(stream.events.is_empty());
        assert_eq!(stream.settled_count, 2);
    }
}

#[test]
fn registered_failure_is_reported_after_the_settle() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "error", "partial"),
    ]);
    f.register(json!({"state": "running"}));
    assert!(f.stream().events.is_empty());
    f.register(settled(Some("a1"), false));
    let stream = f.stream();
    assert_eq!(
        summary(&stream),
        [(2, "turn:a1".to_owned(), "failure".to_owned())]
    );
    assert_eq!(
        stream.events[0].body,
        "Pi 回合未能完成，请打开 Pi 查看详情。"
    );
}

#[test]
fn unregistered_reply_is_final_once_unheld_or_quiet() {
    for (stop, kind, quiet) in [
        ("stop", "completion", STOP_QUIET_MS),
        ("error", "failure", FAILURE_QUIET_MS),
        ("length", "failure", FAILURE_QUIET_MS),
    ] {
        let mut f = Fixture::new();
        let t = now_ms() - 5_000;
        f.push([
            user("u1", None, t),
            assistant("a1", "u1", t + 1, stop, "text"),
        ]);

        // No Pi process can hold the session.
        assert_eq!(f.stream().events[0].kind, kind, "{stop}");

        // A Pi process in the same directory may still retry or follow up.
        f.unregistered_process();
        let stream = f.stream();
        assert!(stream.events.is_empty(), "{stop}");
        assert_eq!(stream.settled_count, 1);

        f.age((quiet / 1000 - 5) as u64);
        assert!(f.stream().events.is_empty(), "{stop}");
        f.age((quiet / 1000 + 5) as u64);
        let stream = f.stream();
        assert_eq!(
            summary(&stream),
            [(2, "turn:a1".to_owned(), kind.to_owned())],
            "{stop}"
        );
        assert_eq!(stream.settled_count, 2);
    }
}

#[test]
fn unreadable_sources_are_scan_errors_rather_than_vanished_sessions() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "text"),
    ]);
    // Read only in part, the last reply on record may not be the last one:
    // no events, and an error keeps the cursor and makes a recheck wait.
    let file = fs::File::options().write(true).open(f.path()).unwrap();
    file.set_len(513 * 1024 * 1024).unwrap();
    let partial = scan(&f.paths).unwrap();
    assert_eq!((partial.errors, partial.streams.len()), (1, 0));
    drop(file);
    fs::remove_file(f.path()).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let hidden = f.paths.sessions.join("--Users-example-hidden--");
            fs::create_dir_all(&hidden).unwrap();
            fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
            let blocked = scan(&f.paths);
            fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(blocked.unwrap().errors, 1);
        }
    }
}

#[test]
fn retried_aborted_and_unfinished_replies_are_not_reported() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    // Pi retracts the failed attempt before it waits to retry.
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "error", ""),
        retract("e1", "a1", t + 2, "a1"),
    ]);
    let stream = f.stream();
    assert!(stream.events.is_empty());
    assert_eq!(stream.settled_count, 3);
    f.register(json!({"state": "running"}));
    assert_eq!(f.stream().settled_count, 3);

    f.push([assistant("a2", "e1", t + 3, "stop", "Recovered.")]);
    f.unregister();
    let stream = f.stream();
    assert_eq!(
        summary(&stream),
        [(4, "turn:a2".to_owned(), "completion".to_owned())]
    );

    let mut f = Fixture::new();
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "aborted", "half"),
    ]);
    assert!(f.stream().events.is_empty());

    // A tool round or a newer user message leaves no finished reply.
    let mut f = Fixture::new();
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "toolUse", ""),
    ]);
    assert!(f.stream().events.is_empty());
    f.push([
        tool_result("r1", "a1", t + 2),
        assistant("a2", "r1", t + 3, "stop", "Done."),
        user("u2", Some("a2"), t + 4),
    ]);
    let stream = f.stream();
    assert!(stream.events.is_empty());
    assert_eq!(stream.settled_count, 5);
}

#[test]
fn empty_reply_text_uses_a_fixed_completion_body() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "  "),
    ]);
    assert_eq!(
        f.stream().events[0].body,
        "Pi 已完成本轮任务，请打开 Pi 查看结果。"
    );
}

#[test]
fn dialogs_come_from_the_registration_and_keep_their_position() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "toolUse", ""),
    ]);
    let prompt = |id: &str, kind: &str, title: Value, leaf: Value| json!({"state": "running", "prompt": {"id": id, "kind": kind, "title": title, "startedAtMs": t + 10, "leafId": leaf}});
    f.register(prompt("p1", "confirm", json!("Allow rm?"), json!("a1")));
    let stream = f.stream();
    assert_eq!(
        summary(&stream),
        [(3, "prompt:p1".to_owned(), "authorization".to_owned())]
    );
    assert_eq!(stream.events[0].body, "Allow rm?");
    assert_eq!(stream.events[0].timestamp_ms, t + 10);
    assert_eq!(stream.settled_count, 2);

    // A sibling tool result written while the dialog is open moves nothing,
    // and the settled count stays below the dialog.
    f.push([tool_result("r0", "a1", t + 20)]);
    let stream = f.stream();
    assert_eq!(summary(&stream)[0].0, 3);
    assert_eq!((stream.record_count, stream.settled_count), (3, 2));

    // Without a recorded leaf the dialog follows the last entry written
    // before it opened.
    f.register(prompt("p2", "select", Value::Null, Value::Null));
    let stream = f.stream();
    assert_eq!(
        summary(&stream),
        [(3, "prompt:p2".to_owned(), "reply_needed".to_owned())]
    );
    assert_eq!(
        stream.events[0].body,
        "Pi 正在等待你的回复，请打开 Pi 处理。"
    );

    // Malformed ids are ignored; a closed dialog leaves nothing.
    f.register(prompt("", "confirm", Value::Null, json!("a1")));
    assert!(f.stream().events.is_empty());
    f.register(json!({"state": "running"}));
    let stream = f.stream();
    assert!(stream.events.is_empty());
    assert_eq!(stream.settled_count, 3);
}

#[test]
fn recheck_by_session_id_reproduces_the_staged_event() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "Done."),
    ]);
    f.register(settled(Some("a1"), false));
    let staged = f.stream();
    let event = staged.events[0].clone();

    // Pi renames the session after the reply; the registration then goes
    // away with the process.
    f.push([row(
        "session_info",
        "i1",
        Some("a1"),
        t + 2,
        json!({"name": "Renamed"}),
    )]);
    for registered in [true, false] {
        if !registered {
            f.unregister();
        }
        let recheck = scan_selected(&f.paths, Some(SESSION_ID)).unwrap();
        assert_eq!(recheck.errors, 0);
        let stream = &recheck.streams[0];
        assert_eq!(stream.event_key(&event), staged.event_key(&event));
        assert!(stream
            .events
            .iter()
            .any(|current| native_probe::same_event(current, &event)));
    }
    assert!(scan_selected(&f.paths, Some("other"))
        .unwrap()
        .streams
        .is_empty());
}

#[test]
fn delivery_recheck_reads_only_the_queued_session_file() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "Done."),
    ]);
    f.register(settled(Some("a1"), false));
    let staged = f.stream();
    let event = staged.events[0].clone();
    let current = |scan: &NativeScan| {
        assert_eq!(scan.errors, 0);
        scan.streams.iter().any(|stream| {
            stream.session_key == staged.session_key
                && stream.event_key(&event) == staged.event_key(&event)
                && stream
                    .events
                    .iter()
                    .any(|current| native_probe::same_event(current, &event))
        })
    };
    // A neighbour that a catalog read would open, changed before every
    // recheck so that no cached read of it could hide one.
    let neighbour = f
        .paths
        .sessions
        .join(PROJECT)
        .join("2026-01-01T00-00-00-000Z_neighbour.jsonl");
    let mut neighbour_body = format!(
        "{}\n",
        json!({"type": "session", "version": 3, "id": "neighbour", "timestamp": iso(t), "cwd": CWD})
    );
    let mut recheck = |f: &Fixture| {
        neighbour_body.push_str(&format!("{}\n", user("n1", None, t)));
        fs::write(&neighbour, &neighbour_body).unwrap();
        crate::pi::sessions::LOADED.with(|loaded| loaded.borrow_mut().clear());
        let scan = scan_key(&f.paths, &f.key, SESSION_ID);
        let loaded = crate::pi::sessions::LOADED.with(|loaded| loaded.take());
        assert!(
            loaded.iter().all(|path| path.ends_with(&f.key)),
            "{loaded:?}"
        );
        scan
    };

    // Pi renames the session after the reply; the registration then goes
    // away with the process.
    f.push([row(
        "session_info",
        "i1",
        Some("a1"),
        t + 2,
        json!({"name": "Renamed"}),
    )]);
    assert!(current(&recheck(&f)));
    f.unregister();
    assert!(current(&recheck(&f)));

    // Occupancy is judged now: a Pi process in the session's directory may
    // still follow up the reply it just wrote.
    f.unregistered_process();
    assert!(!current(&recheck(&f)));
    f.unregister();
    assert!(current(&recheck(&f)));

    // Another file under the same key is another source.
    #[cfg(unix)]
    {
        let copy = f.path().with_extension("copy");
        fs::copy(f.path(), &copy).unwrap();
        fs::rename(&copy, f.path()).unwrap();
        assert!(!current(&recheck(&f)));
    }

    // So is a file that holds another session, and a file that is gone.
    assert!(scan_key(&f.paths, &f.key, "other").streams.is_empty());
    fs::remove_file(f.path()).unwrap();
    let gone = scan_key(&f.paths, &f.key, SESSION_ID);
    assert_eq!((gone.errors, gone.streams.len()), (0, 0));

    // A file that cannot be read keeps the event pending.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            f.push([user("u2", Some("i1"), t + 3)]);
            let project = f.paths.sessions.join(PROJECT);
            fs::set_permissions(&project, fs::Permissions::from_mode(0o000)).unwrap();
            let blocked = scan_key(&f.paths, &f.key, SESSION_ID);
            fs::set_permissions(&project, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!((blocked.errors, blocked.streams.len()), (1, 0));
        }
    }
}

#[test]
fn old_unregistered_sessions_are_listed_without_events() {
    let mut f = Fixture::new();
    let t = now_ms() - 3 * RECENT_MS;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "Old."),
    ]);
    f.age((2 * RECENT_MS / 1000) as u64);
    let stream = f.stream();
    assert!(stream.events.is_empty());
    assert_eq!((stream.record_count, stream.settled_count), (2, 2));
    assert_eq!(
        stream.identity,
        native_probe::file_identity(&f.path()).unwrap()
    );
}

fn config() -> Config {
    let mut config = Config::current_defaults().unwrap();
    config.probe.enabled = true;
    config.probe.notifications.enabled = true;
    let n = &mut config.probe.notifications;
    n.notify_pi = true;
    n.notify_pi_completion = true;
    n.notify_pi_failure = true;
    n.notify_pi_reply_needed = true;
    n.notify_pi_authorization = true;
    config
}

fn stage(db: &PanelDb, scan: &NativeScan) -> usize {
    let config = config();
    db.stage_native_notifications_from_config(
        NativeProvider::Pi,
        scan,
        &|| Ok(config.clone()),
        false,
        true,
    )
    .unwrap()
}

/// Pending deliveries, sorted by turn id.
fn pending(db: &PanelDb) -> Vec<(String, String)> {
    let mut pending: Vec<_> = db
        .pending_native_deliveries_with_retired(100, Some(NativeProvider::Pi))
        .unwrap()
        .0
        .into_iter()
        .map(|delivery| (delivery.event.turn_id, delivery.event.kind))
        .collect();
    pending.sort();
    pending
}

#[test]
fn a_dialog_the_user_opens_while_pi_is_idle_is_not_reported() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "Done."),
    ]);
    let dialog = |opened: i64, settled: Value| json!({"wake": true, "settled": settled, "prompt": {"id": "p1", "kind": "select", "title": "Pick one", "startedAtMs": opened, "leafId": "a1"}});
    let settled = json!({"atMs": t + 10, "leafId": "a1", "aborted": false});
    let turn = (2, "turn:a1".to_owned(), "completion".to_owned());
    // The menu of an extension command, after a run and before the first one.
    f.register(dialog(t + 11, settled.clone()));
    let stream = f.stream();
    assert_eq!(summary(&stream), std::slice::from_ref(&turn));
    assert_eq!(stream.settled_count, 2);
    f.register(dialog(t + 11, Value::Null));
    assert!(f.stream().events.is_empty());
    assert!(scan_registered(&f.paths, SESSION_ID).unwrap().1);

    // One a run opened still waits for the user after that run settled.
    f.register(dialog(t + 9, settled));
    assert_eq!(
        summary(&f.stream()),
        [turn, (3, "prompt:p1".to_owned(), "reply_needed".to_owned())]
    );
}

#[test]
fn staging_keeps_baseline_and_holds_pending_turns_and_dialogs() {
    let db = PanelDb::open_with_secret_box(
        ":memory:",
        crate::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
    )
    .unwrap();
    let mut f = Fixture::new();
    let old = now_ms() - 600_000;
    f.push([
        user("u0", None, old),
        assistant("a0", "u0", old + 1, "stop", "Old answer."),
    ]);
    // Enabling Pi notifications does not replay the finished turn.
    assert_eq!(stage(&db, &f.scan()), 0);
    assert!(pending(&db).is_empty());

    // The reply is written while the run is still going: the cursor stays
    // before it.
    let t = now_ms() + 1_000;
    f.push([
        user("u1", Some("a0"), t),
        assistant("a1", "u1", t + 1, "stop", "New answer."),
    ]);
    f.register(json!({"state": "running"}));
    assert_eq!(stage(&db, &f.scan()), 0);
    f.register(settled(Some("a1"), false));
    assert_eq!(stage(&db, &f.scan()), 1);
    assert_eq!(stage(&db, &f.scan()), 0, "restaging is deduplicated");
    assert_eq!(
        pending(&db),
        [("turn:a1".to_owned(), "completion".to_owned())]
    );

    // Two dialogs in a row at the same position are two notifications.
    for (id, kind) in [("p1", "confirm"), ("p2", "select")] {
        f.register(json!({"state": "running", "prompt": {"id": id, "kind": kind, "title": "Question", "startedAtMs": t + 10, "leafId": "a1"}}));
        assert_eq!(stage(&db, &f.scan()), 1, "{id}");
        f.register(settled(Some("a1"), false));
        assert_eq!(stage(&db, &f.scan()), 0);
    }

    // A dialog opened on an earlier leaf counts even when a sibling result
    // was written before the scan saw it.
    f.push([
        user("u2", Some("a1"), t + 20),
        assistant("a2", "u2", t + 21, "toolUse", ""),
    ]);
    f.register(json!({"state": "running"}));
    assert_eq!(stage(&db, &f.scan()), 0);
    f.push([tool_result("r2", "a2", t + 30)]);
    f.register(json!({"state": "running", "prompt": {"id": "p3", "kind": "confirm", "title": "Allow?", "startedAtMs": t + 25, "leafId": "a2"}}));
    assert_eq!(stage(&db, &f.scan()), 1);

    // A restart with the same sources stages nothing new.
    assert_eq!(stage(&db, &f.scan()), 0);
    assert_eq!(
        pending(&db),
        [
            ("prompt:p1".to_owned(), "authorization".to_owned()),
            ("prompt:p2".to_owned(), "reply_needed".to_owned()),
            ("prompt:p3".to_owned(), "authorization".to_owned()),
            ("turn:a1".to_owned(), "completion".to_owned()),
        ]
    );
}

#[test]
fn grace_boundaries_follow_the_quiet_time() {
    let entries = vec![
        BranchEntry {
            seq: 1,
            id: "u1".into(),
            role: Some(Role::User),
            stop_reason: None,
            timestamp_ms: Some(1_000),
            retracted: false,
        },
        BranchEntry {
            seq: 2,
            id: "a1".into(),
            role: Some(Role::Assistant),
            stop_reason: Some(StopReason::Error),
            timestamp_ms: Some(2_000),
            retracted: false,
        },
    ];
    let branch = BranchState {
        identity: "fixture".into(),
        session_id: SESSION_ID.into(),
        record_count: 2,
        entries,
        last_assistant_text: None,
        read_error: None,
    };
    let held = SessionActivity {
        occupancy: Occupancy::Unknown,
        reason: None,
        registration: None,
    };
    let modified = 10_000;
    let (events, settled) = evaluate(
        &branch,
        &held,
        Some(modified),
        modified + FAILURE_QUIET_MS - 1,
    );
    assert!(events.is_empty());
    assert_eq!(settled, 1);
    let (events, settled) = evaluate(&branch, &held, Some(modified), modified + FAILURE_QUIET_MS);
    assert_eq!(events.len(), 1);
    assert_eq!(settled, 2);
    // An unknown write time never counts as quiet.
    assert!(evaluate(&branch, &held, None, i64::MAX).0.is_empty());
}

#[test]
fn wake_up_reads_only_the_registered_session() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    // A neighbour in the same directory, which a catalog read would open.
    fs::write(
        f.paths
            .sessions
            .join(PROJECT)
            .join("2026-01-01T00-00-00-000Z_neighbour.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"type": "session", "version": 3, "id": "neighbour", "timestamp": iso(t), "cwd": CWD}),
            user("n1", None, t)
        ),
    )
    .unwrap();
    f.push([
        user("u1", None, t),
        assistant("a1", "u1", t + 1, "stop", "Done."),
    ]);
    let wake = |leaf: &str| json!({"wake": true, "settled": {"atMs": now_ms(), "leafId": leaf, "aborted": false}});
    f.register(wake("a1"));
    crate::pi::sessions::LOADED.with(|loaded| loaded.borrow_mut().clear());
    let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
    assert!(settled);
    assert_eq!(scan.errors, 0);
    assert_eq!(
        summary(&scan.streams[0]),
        [(2, "turn:a1".to_owned(), "completion".to_owned())]
    );
    let loaded = crate::pi::sessions::LOADED.with(|loaded| loaded.take());
    assert!(!loaded.is_empty());
    assert!(
        loaded.iter().all(|path| path.ends_with(&f.key)),
        "{loaded:?}"
    );

    // The wake-up beat its reply to the file: the hook reads again.
    f.register(wake("a2"));
    let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
    assert!(!settled);
    assert!(scan.streams[0].events.is_empty());
    // A running turn or an open dialog is what the wake-up reported.
    f.register(json!({"wake": true, "state": "running"}));
    assert!(scan_registered(&f.paths, SESSION_ID).unwrap().1);

    // Another session id, or no live registration, falls back to the catalog.
    assert!(scan_registered(&f.paths, "neighbour").unwrap().0.streams[0]
        .events
        .is_empty());
    f.unregister();
    let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
    assert!(settled);
    assert_eq!(scan.streams.len(), 1);
    assert_eq!(scan.streams[0].id, SESSION_ID);
}

#[test]
fn settle_ahead_of_its_reply_on_a_user_line_is_read_again() {
    let mut f = Fixture::new();
    let t = now_ms() - 5_000;
    let wake = |leaf: Value, aborted: bool| json!({"wake": true, "settled": {"atMs": now_ms(), "leafId": leaf, "aborted": aborted}});
    // The file still ends with the user message that started the run.
    f.push([user("u1", None, t)]);
    f.register(wake(json!("a1"), false));
    let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
    assert!(!settled, "the hook reads the session again");
    assert!(scan.needs_followup);
    assert!(scan.streams[0].events.is_empty());
    assert!(f.scan().needs_followup, "the monitor scans again next tick");

    // The reply arrives.
    f.push([assistant("a1", "u1", t + 1, "stop", "Done.")]);
    let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
    assert!(settled);
    assert!(!scan.needs_followup);
    assert_eq!(
        summary(&scan.streams[0]),
        [(2, "turn:a1".to_owned(), "completion".to_owned())]
    );
    assert!(!f.scan().needs_followup);

    // The next run settles while only its user message is on file.
    f.push([user("u2", Some("a1"), t + 2)]);
    f.register(wake(json!("a2"), false));
    let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
    assert!(!settled);
    assert!(scan.streams[0].events.is_empty());
    assert!(f.scan().needs_followup);
    f.push([assistant("a2", "u2", t + 3, "stop", "Done again.")]);
    let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
    assert!(settled);
    assert_eq!(
        summary(&scan.streams[0]),
        [(4, "turn:a2".to_owned(), "completion".to_owned())]
    );

    // Nothing to wait for: an aborted run, a settle without a leaf id, or a
    // leaf off a branch that has entries newer than the settle.
    f.push([user("u3", Some("a2"), t + 4)]);
    for registration in [
        wake(json!("a3"), true),
        wake(Value::Null, false),
        json!({"wake": true, "settled": {"atMs": t + 3, "leafId": "elsewhere", "aborted": false}}),
    ] {
        f.register(registration.clone());
        let (scan, settled) = scan_registered(&f.paths, SESSION_ID).unwrap();
        assert!(settled, "{registration}");
        assert!(!scan.needs_followup, "{registration}");
        assert!(!f.scan().needs_followup, "{registration}");
    }
}

#[test]
fn pi_runs_that_cannot_wake_the_monitor_ask_for_follow_up_scans() {
    let mut f = Fixture::new();
    f.push([user("u1", None, now_ms() - 5_000)]);
    assert!(!f.scan().needs_followup, "no Pi process runs");
    // A registration written by an extension without a wake-up command.
    f.register(json!({}));
    assert!(f.scan().needs_followup);
    f.register(json!({"wake": true}));
    assert!(!f.scan().needs_followup);
    // A second pi process the extension does not cover.
    test_processes(Some(vec![
        f.process(),
        PiProcess {
            pid: PID + 1,
            ..f.process()
        },
    ]));
    assert!(f.scan().needs_followup);
    f.unregister();
    f.unregistered_process();
    assert!(f.scan().needs_followup);
    test_processes(None);
    assert!(f.scan().needs_followup, "the process list is unavailable");
}

#[test]
fn a_changed_session_is_parsed_once_for_the_list_and_its_notifications() {
    let mut f = Fixture::new();
    let t = now_ms() - 60_000;
    for (id, parent) in [("u1", None), ("u2", Some("u1"))] {
        f.push([user(id, parent, t)]);
        crate::pi::sessions::LOADED.with(|loaded| loaded.borrow_mut().clear());
        assert_eq!(f.scan().streams.len(), 1);
        let loaded = crate::pi::sessions::LOADED.with(|loaded| loaded.take());
        assert_eq!(loaded.len(), 1, "{loaded:?}");
    }
}

#[test]
fn monitor_checks_wake_gaps_without_reading_any_session() {
    let mut f = Fixture::new();
    f.push([user("u1", None, now_ms() - 5_000)]);
    crate::pi::sessions::LOADED.with(|loaded| loaded.borrow_mut().clear());
    assert!(!wake_gaps(&f.paths), "no Pi process runs");
    // A pi process started after the last scan, without the extension.
    f.unregistered_process();
    assert!(wake_gaps(&f.paths));
    // A registration written by an extension without a wake-up command.
    f.register(json!({}));
    assert!(wake_gaps(&f.paths));
    f.register(json!({"wake": true}));
    assert!(!wake_gaps(&f.paths));
    test_processes(None);
    assert!(wake_gaps(&f.paths), "the process list is unavailable");
    assert!(crate::pi::sessions::LOADED
        .with(|loaded| loaded.take())
        .is_empty());
}

#[test]
fn missing_session_root_still_reports_pi_runs_that_cannot_wake_the_monitor() {
    let f = Fixture::new();
    fs::remove_dir_all(&f.paths.sessions).unwrap();
    assert!(!f.scan().needs_followup, "no Pi process runs");
    // The process creates the root with its first session.
    f.unregistered_process();
    let scan = f.scan();
    assert!(scan.streams.is_empty());
    assert!(scan.needs_followup);
    f.register(json!({}));
    assert!(f.scan().needs_followup);
    f.register(json!({"wake": true}));
    assert!(!f.scan().needs_followup);
}
