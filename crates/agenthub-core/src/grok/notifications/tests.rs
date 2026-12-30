use super::{
    super::{list_grok_sessions, probe_sessions, tests::fixture, GrokPaths, HISTORY_READS},
    *,
};
use crate::config::Config;
use serde_json::json;
use std::{fs, path::PathBuf};

fn records(rows: &[Value], id: &str) -> Vec<Record> {
    (1..)
        .zip(rows)
        .filter_map(|(position, row)| {
            record(row, id).map(|(at, kind)| Record { position, at, kind })
        })
        .collect()
}

fn grok_events(id: &str, events: &[Value], updates: &[Value]) -> (Vec<NativeTurnEvent>, u64) {
    let updates = records(updates, id);
    let ledger = Ledger::replay(&updates);
    finished_turns(events.len() as u64, &records(events, id), &updates, &ledger)
}

fn grok_fixture(outcome: &str, stop: &str, relationship: &str) -> (Vec<Value>, Vec<Value>) {
    let id = "session";
    let ts = 1_767_225_600_000i64;
    let events = vec![
        json!({"type":"turn_started","ts":ts,"session_id":id,"session_relationship":relationship,"turn_number":2}),
        json!({"type":"turn_ended","ts":ts+500,"outcome":outcome}),
    ];
    let updates = vec![
        json!({"timestamp":ts+10,"params":{"sessionId":id,"update":{"sessionUpdate":"retry_state","type":"retrying"}}}),
        json!({"timestamp":ts+20,"params":{"sessionId":id,"_meta":{"promptId":"p","chunkId":"c"},"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"final answer"}}}}),
        json!({"timestamp":ts+500,"params":{"sessionId":id,"update":{"sessionUpdate":"turn_completed","prompt_id":"p","stop_reason":stop}}}),
    ];
    (events, updates)
}

#[test]
fn grok_requires_main_terminal_prompt_and_excludes_cancel_background_or_tool_errors() {
    for (outcome, stop, rel, expected) in [
        ("completed", "end_turn", "primary", 1),
        ("completed", "end_turn", "child", 0),
        ("cancelled", "cancelled", "primary", 0),
        ("failed", "cancelled", "primary", 0),
        ("error", "error", "primary", 1),
        ("completed", "tool_error", "primary", 0),
    ] {
        let (events, updates) = grok_fixture(outcome, stop, rel);
        let (turns, _) = grok_events("session", &events, &updates);
        assert_eq!(turns.len(), expected, "{outcome}/{stop}/{rel}");
        assert!(grok_events("different", &events, &updates).0.is_empty());
    }
    let (events, mut updates) = grok_fixture("completed", "end_turn", "primary");
    updates.pop();
    let (turns, cursor) = grok_events("session", &events, &updates);
    assert!(turns.is_empty());
    assert_eq!(cursor, 1, "unsettled cross-file record must be retried");
}

#[test]
fn grok_time_index_keeps_native_order_and_prompt_ambiguity() {
    let (events, mut updates) = grok_fixture("completed", "end_turn", "primary");
    let mut earlier = updates[1].clone();
    earlier["params"]["_meta"]["chunkId"] = json!("earlier");
    earlier["timestamp"] = json!(updates[1]["timestamp"].as_i64().unwrap() - 1);
    earlier["params"]["update"]["content"]["text"] = json!(" appended");
    updates.insert(2, earlier);
    assert_eq!(
        grok_events("session", &events, &updates).0[0].body,
        "final answer appended"
    );
    let mut ambiguous = updates.last().unwrap().clone();
    ambiguous["params"]["update"]["prompt_id"] = json!("other");
    updates.push(ambiguous);
    assert!(grok_events("session", &events, &updates).0.is_empty());
}

#[test]
fn grok_adjacent_turns_and_retry_keep_only_the_matching_final_answer() {
    let (mut events, mut updates) = grok_fixture("completed", "end_turn", "primary");
    let ts = events[0]["ts"].as_i64().unwrap();
    updates.insert(0, json!({"timestamp":ts+1,"params":{"sessionId":"session","_meta":{"promptId":"p","chunkId":"discard"},"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"discarded retry"}}}}));
    events.extend([
        json!({"type":"turn_started","ts":ts+600,"session_id":"session","session_relationship":"primary","turn_number":3}),
        json!({"type":"turn_ended","ts":ts+800,"outcome":"completed"}),
    ]);
    updates.extend([
        json!({"timestamp":ts/1000,"params":{"sessionId":"session","_meta":{"agentTimestampMs":ts+700,"promptId":"next","chunkId":"next-c"},"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"next answer"}}}}),
        json!({"timestamp":ts/1000,"params":{"sessionId":"session","_meta":{"agentTimestampMs":ts+800},"update":{"sessionUpdate":"turn_completed","prompt_id":"next","stop_reason":"end_turn"}}}),
    ]);
    let (turns, cursor) = grok_events("session", &events, &updates);
    assert_eq!(cursor, 4);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].body, "final answer");
    assert_eq!(turns[1].body, "next answer");
    assert_ne!(turns[0].turn_id, turns[1].turn_id);

    updates.insert(3, json!({"timestamp":ts+499,"params":{"sessionId":"session","update":{"sessionUpdate":"turn_completed","prompt_id":"ambiguous","stop_reason":"end_turn"}}}));
    let (turns, cursor) = grok_events("session", &events, &updates);
    assert_eq!(cursor, 1);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].body, "next answer");
}

#[test]
fn grok_detects_reply_needed_questions_and_honors_grok_reply_needed_switch() {
    let (events, mut updates) = grok_fixture("completed", "end_turn", "primary");
    updates[1]["params"]["update"]["content"]["text"] =
        json!("构建准备就绪。请问是否现在继续执行数据库迁移？");
    let (turns, cursor) = grok_events("session", &events, &updates);
    assert_eq!(cursor, 2);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].kind, "reply_needed");

    // Rhetorical tail with earlier keywords stays completion instead of false-positive reply_needed.
    updates[1]["params"]["update"]["content"]["text"] =
        json!("已检查是否还有遗留项。为什么不值得庆贺呢？");
    let (turns_rhetorical, _) = grok_events("session", &events, &updates);
    assert_eq!(turns_rhetorical[0].kind, "completion");

    let mut cfg = Config::current_defaults().unwrap();
    assert!(NativeProvider::Grok.event_enabled(&cfg, "reply_needed"));
    cfg.probe.notifications.notify_grok_reply_needed = false;
    assert!(!NativeProvider::Grok.event_enabled(&cfg, "reply_needed"));
}

fn journal_file(content: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("native-probe-{}.jsonl", uuid::Uuid::new_v4()));
    fs::write(&path, content).unwrap();
    path
}

#[test]
fn journal_append_keeps_the_old_snapshot_and_a_half_written_row_waits() {
    use std::io::Write;
    let ended = r#"{"type":"turn_ended","ts":1000}"#;
    let path = journal_file(&format!("{ended}\n{{\"type\":"));
    let (count, first) = read_journal(&path, "session").unwrap();
    assert_eq!((count, first.len()), (1, 1));
    assert!(Arc::ptr_eq(
        &first,
        &read_journal(&path, "session").unwrap().1
    ));
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "\"tool_started\"}}\n{ended}").unwrap();
    let (count, second) = read_journal(&path, "session").unwrap();
    // Rows without a use here keep their place in the count.
    assert_eq!((count, second.len(), second[1].position), (3, 2, 3));
    assert_eq!(first.len(), 1);
    fs::write(&path, format!("{ended}\nbroken\n")).unwrap();
    assert!(read_journal(&path, "session").is_err());
    fs::remove_file(path).unwrap();
}

#[test]
fn notification_snapshots_and_list_sessions_avoid_detail_cache_thrashing_and_rereads() {
    let (paths, id, path) = fixture();
    let events_path = path.join("events.jsonl");
    let updates_path = path.join("updates.jsonl");
    fs::write(
        &events_path,
        format!(
            "{{\"type\":\"turn_started\",\"session_id\":\"{id}\",\"session_relationship\":\"primary\",\"ts\":\"2026-10-30T01:00:00Z\"}}\n{{\"type\":\"turn_ended\",\"outcome\":\"completed\",\"ts\":\"2026-10-30T01:00:02Z\"}}\n"
        ),
    )
    .unwrap();
    fs::write(
        &updates_path,
        format!(
            "{{\"timestamp\":\"2026-10-30T01:00:01Z\",\"params\":{{\"sessionId\":\"{id}\",\"_meta\":{{\"promptId\":\"p1\"}},\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"Completed without detail cache.\"}}}}}}}}\n{{\"timestamp\":\"2026-10-30T01:00:02Z\",\"params\":{{\"sessionId\":\"{id}\",\"update\":{{\"sessionUpdate\":\"turn_completed\",\"prompt_id\":\"p1\",\"stop_reason\":\"end_turn\"}}}}}}\n"
        ),
    )
    .unwrap();

    // 1. list_grok_sessions extracts conversation updated_at WITHOUT populating GROK_DETAIL_CACHE (`HISTORY_READS` stays 0).
    HISTORY_READS.with(|c| c.set(0));
    let listed = list_grok_sessions(&paths, 10, None).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].updated_at.as_deref(),
        Some("2026-10-30T01:00:01Z")
    );
    assert_eq!(HISTORY_READS.with(|c| c.get()), 0);

    // 2. notification_snapshots reads JSONL once on first scan and 0 times on unchanged repeat scan.
    PROBE_READS.with(|c| c.set(0));
    let s1 = notification_snapshots(&paths).unwrap();
    assert_eq!(s1.errors, 0);
    assert_eq!(s1.streams.len(), 1);
    assert_eq!(s1.streams[0].events.len(), 1);
    assert_eq!(PROBE_READS.with(|c| c.get()), 1);

    let s2 = notification_snapshots(&paths).unwrap();
    assert_eq!(PROBE_READS.with(|c| c.get()), 1);
    assert_eq!(s2.streams[0].events, s1.streams[0].events);

    let (probe_items, candidate_scan) = probe_sessions(&paths, 1, |_| true).unwrap();
    assert!(probe_items[0].storage_size.is_none());
    assert_eq!(candidate_scan.streams[0].events, s1.streams[0].events);
    assert_eq!(
        notification_for_event(&paths, &id, &s1.streams[0].events[0])
            .unwrap()
            .streams
            .len(),
        1
    );

    // 3. Modifying events.jsonl invalidates GROK_PROBE_CACHE and picks up the new in-progress turn.
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(&events_path)
            .unwrap(),
        "{{\"type\":\"turn_started\",\"session_id\":\"{id}\",\"session_relationship\":\"primary\",\"ts\":\"2026-10-30T01:01:00Z\"}}"
    )
    .unwrap();
    assert!(
        notification_for_event(&paths, &id, &s1.streams[0].events[0])
            .unwrap()
            .streams
            .is_empty()
    );
    let s3 = notification_snapshots(&paths).unwrap();
    assert_eq!(PROBE_READS.with(|c| c.get()), 2);
    assert_eq!(s3.streams[0].record_count, 3);
    assert_eq!(s3.streams[0].settled_count, 3);

    fs::remove_dir_all(paths.home).unwrap();
}

fn write_turn(path: &Path, id: &str, ended: bool, completed: bool) {
    let mut events = format!(
        "{{\"type\":\"turn_started\",\"session_id\":\"{id}\",\"session_relationship\":\"primary\",\"ts\":\"2026-10-30T01:00:00Z\"}}\n"
    );
    if ended {
        events.push_str(
            "{\"type\":\"turn_ended\",\"outcome\":\"completed\",\"ts\":\"2026-10-30T01:00:02Z\"}\n",
        );
    }
    let mut updates = format!(
        "{{\"timestamp\":\"2026-10-30T01:00:01Z\",\"params\":{{\"sessionId\":\"{id}\",\"_meta\":{{\"promptId\":\"p1\"}},\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"Fixture answer.\"}}}}}}}}\n"
    );
    if completed {
        updates.push_str(&format!(
            "{{\"timestamp\":\"2026-10-30T01:00:02Z\",\"params\":{{\"sessionId\":\"{id}\",\"update\":{{\"sessionUpdate\":\"turn_completed\",\"prompt_id\":\"p1\",\"stop_reason\":\"end_turn\"}}}}}}\n"
        ));
    }
    fs::write(path.join("events.jsonl"), events).unwrap();
    fs::write(path.join("updates.jsonl"), updates).unwrap();
}

#[test]
fn hook_session_read_skips_other_sessions_and_waits_for_terminal_records() {
    let (paths, id, path) = fixture();
    let other_id = uuid::Uuid::new_v4().to_string();
    let other = path.parent().unwrap().join(&other_id);
    fs::create_dir_all(&other).unwrap();
    fs::write(
        other.join("summary.json"),
        serde_json::json!({"info": {"id": other_id, "cwd": "/work"}, "generated_title": "Other"})
            .to_string(),
    )
    .unwrap();
    write_turn(&other, &other_id, true, true);

    // Running, then ended without its terminal update: read again.
    for (ended, completed) in [(false, false), (true, false), (false, true)] {
        write_turn(&path, &id, ended, completed);
        PROBE_READS.with(|c| c.set(0));
        let (scan, settled) = notification_for_session(&paths, &id).unwrap();
        assert!(!settled, "ended={ended} completed={completed}");
        assert_eq!(scan.errors, 0);
        assert_eq!(scan.streams.len(), 1);
        assert!(scan.streams[0].events.is_empty());
        assert_eq!(PROBE_READS.with(|c| c.get()), 1, "only the named session");
    }
    write_turn(&path, &id, true, true);
    let (scan, settled) = notification_for_session(&paths, &id).unwrap();
    assert!(settled);
    assert_eq!(scan.streams.len(), 1);
    assert_eq!(scan.streams[0].id, id);
    assert_eq!(scan.streams[0].events.len(), 1);

    // A session not written yet is read again too; a bad id is refused.
    let missing = uuid::Uuid::new_v4().to_string();
    let (scan, settled) = notification_for_session(&paths, &missing).unwrap();
    assert!(!settled && scan.streams.is_empty() && scan.errors == 0);
    assert!(notification_for_session(&paths, "../work").is_err());
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn an_ending_of_the_same_size_and_time_as_the_running_turn_is_noticed() {
    let (paths, id, path) = fixture();
    write_turn(&path, &id, true, true);
    let events_path = path.join("events.jsonl");
    let ended = fs::read_to_string(&events_path).unwrap();
    let (started, ending) = ended.split_at(ended.find('\n').unwrap() + 1);
    let filler = ending.len() - "{\"type\":\"pad\",\"x\":\"\"}\n".len();
    fs::write(
        &events_path,
        format!(
            "{started}{{\"type\":\"pad\",\"x\":\"{}\"}}\n",
            "x".repeat(filler)
        ),
    )
    .unwrap();
    let (scan, settled) = notification_for_session(&paths, &id).unwrap();
    assert!(!settled);
    assert!(scan.streams[0].events.is_empty());

    let before = fs::metadata(&events_path).unwrap();
    fs::write(&events_path, &ended).unwrap();
    fs::File::options()
        .write(true)
        .open(&events_path)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    assert_eq!(fs::metadata(&events_path).unwrap().len(), before.len());
    let (scan, settled) = notification_for_session(&paths, &id).unwrap();
    assert!(settled);
    assert_eq!(scan.streams[0].events[0].kind, "completion");
    assert_eq!(scan.streams[0].events[0].position, 2);
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn unsettled_ending_asks_for_a_follow_up_scan_but_a_running_turn_does_not() {
    let (paths, id, path) = fixture();
    write_turn(&path, &id, false, false);
    assert!(!notification_snapshots(&paths).unwrap().needs_followup);
    write_turn(&path, &id, true, false);
    assert!(notification_snapshots(&paths).unwrap().needs_followup);
    // An ending whose records never arrive stops asking once it went quiet.
    let quiet = std::time::SystemTime::now() - UNSETTLED_FOLLOWUP;
    for name in ["events.jsonl", "updates.jsonl"] {
        fs::File::options()
            .write(true)
            .open(path.join(name))
            .unwrap()
            .set_modified(quiet)
            .unwrap();
    }
    assert!(!notification_snapshots(&paths).unwrap().needs_followup);
    write_turn(&path, &id, true, true);
    let scan = notification_snapshots(&paths).unwrap();
    assert!(!scan.needs_followup);
    assert_eq!(scan.streams[0].events.len(), 1);
    fs::remove_dir_all(paths.home).unwrap();
}

/// A session whose journals are written turn by turn. Times are milliseconds
/// after `BASE`.
struct Session {
    paths: GrokPaths,
    id: String,
    dir: PathBuf,
}
const BASE: i64 = 1_790_000_000_000;

impl Session {
    fn new() -> Self {
        let (paths, id, dir) = fixture();
        fs::write(dir.join("events.jsonl"), "").unwrap();
        activity::test_owner(Some(&id), "/work");
        Self { paths, id, dir }
    }
    fn append(&self, name: &str, row: Value) {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(self.dir.join(name))
            .unwrap();
        writeln!(file, "{row}").unwrap();
    }
    fn update(&self, at: i64, prompt: Option<&str>, update: Value) {
        let mut row = json!({
            "timestamp": (BASE + at) / 1000,
            "method": "_x.ai/session/update",
            "params": {
                "sessionId": self.id,
                "update": update,
                "_meta": {"agentTimestampMs": BASE + at},
            },
        });
        if let Some(prompt) = prompt {
            row["params"]["_meta"]["promptId"] = json!(prompt);
        }
        self.append("updates.jsonl", row);
    }
    fn start(&self, at: i64, ask: &str) {
        self.append(
            "events.jsonl",
            json!({"type":"turn_started","ts":BASE + at,"session_id":self.id,"session_relationship":"primary","schema_version":"1.0","turn_number":at}),
        );
        self.update(
            at,
            None,
            json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":ask}}),
        );
    }
    fn end(&self, at: i64, prompt: &str, answer: &str) {
        if !answer.is_empty() {
            self.update(
                at,
                Some(prompt),
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":answer}}),
            );
        }
        self.finish(at, prompt, "completed", "end_turn");
    }
    fn finish(&self, at: i64, prompt: &str, outcome: &str, stop: &str) {
        self.update(
            at,
            None,
            json!({"sessionUpdate":"turn_completed","prompt_id":prompt,"stop_reason":stop}),
        );
        self.append(
            "events.jsonl",
            json!({"type":"turn_ended","ts":BASE + at,"outcome":outcome}),
        );
    }
    fn background(&self, at: i64, task: &str) {
        self.update(
            at,
            None,
            json!({"sessionUpdate":"task_backgrounded","tool_call_id":"call","task_id":task,"command":"fixture","cwd":"/work","output_file":"/work/out"}),
        );
    }
    fn complete(&self, at: i64, task: &str, wakes: bool) {
        self.update(
            at,
            None,
            json!({"sessionUpdate":"task_completed","task_snapshot":{"task_id":task,"completed":true,"kind":"bash"},"will_wake":wakes}),
        );
    }
    fn list(&self, at: i64, tasks: &[(&str, &str)], truncated: bool) {
        let tasks: Vec<_> = tasks
            .iter()
            .map(|(id, status)| json!({"task_id":id,"command":"fixture","cwd":"/work","kind":"monitor","status":status,"started_at":"2026-09-21T14:13:20Z"}))
            .collect();
        let mut update = json!({"sessionUpdate":"background_tasks","tasks":tasks});
        if truncated {
            update["truncated"] = json!(true);
        }
        self.update(at, None, update);
    }
    fn events(&self) -> Arc<Vec<NativeTurnEvent>> {
        let scan = notification_snapshots(&self.paths).unwrap();
        assert_eq!(scan.errors, 0);
        scan.streams[0].events.clone()
    }
    fn last(&self) -> NativeTurnEvent {
        self.events().last().unwrap().clone()
    }
    fn work(&self, event: &NativeTurnEvent) -> BackgroundWork {
        background_work(&self.paths, &self.id, event).unwrap()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        activity::test_owner(None, "");
        let _ = fs::remove_dir_all(&self.paths.home);
    }
}

#[test]
fn a_completion_waits_for_the_tasks_its_turn_left_running() {
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.list(11, &[("shell", "running"), ("watch", "running")], false);
    session.end(1_000, "p1", "Builds in the background.");
    let event = session.last();
    assert!(event.background && event.kind == "completion");
    assert_eq!(event.body, "Builds in the background.");
    assert_eq!(session.work(&event), BackgroundWork::Running);

    session.complete(60_000, "shell", false);
    assert_eq!(session.work(&event), BackgroundWork::Running, "the monitor");
    session.list(
        90_000,
        &[("shell", "completed"), ("watch", "failed")],
        false,
    );
    assert_eq!(
        session.work(&event),
        BackgroundWork::Finished {
            at_ms: BASE + 90_000
        }
    );
    // The send rechecks the same event against the longer journal.
    let current = notification_for_event(&session.paths, &session.id, &event).unwrap();
    assert_eq!(
        current.streams[0].events.as_slice(),
        std::slice::from_ref(&event)
    );
    assert_eq!(current.streams[0].settled_count, 2, "never held back");
    assert!(!current.needs_followup);

    session.start(120_000, "Next");
    assert_eq!(session.work(&event), BackgroundWork::Superseded);
    session.end(121_000, "p2", "Done.");
    assert!(!session.last().background);
}

#[test]
fn a_completion_waits_only_for_tasks_started_since_the_user_last_spoke() {
    let session = Session::new();
    session.start(0, "Serve it");
    session.background(10, "server");
    session.list(11, &[("server", "running"), ("logs", "running")], false);
    session.end(1_000, "p1", "Serving.");
    assert!(session.last().background);

    session.start(2_000, "Fix the title");
    session.end(3_000, "p2", "Fixed.");
    let event = session.last();
    assert!(!event.background, "left over from the first turn");
    assert_eq!(
        session.work(&event),
        BackgroundWork::Finished {
            at_ms: BASE + 3_000
        }
    );

    // Reloading the task list starts nothing.
    session.list(3_500, &[], false);
    session.start(4_000, "Test it");
    session.list(4_010, &[("server", "running"), ("logs", "running")], false);
    session.background(4_020, "tests");
    session.end(5_000, "p3", "Testing.");
    let event = session.last();
    assert!(event.background);
    session.complete(6_000, "server", false);
    assert_eq!(session.work(&event), BackgroundWork::Running);
    session.complete(7_000, "tests", false);
    let finished = BackgroundWork::Finished {
        at_ms: BASE + 7_000,
    };
    assert_eq!(session.work(&event), finished);
    session.list(60_000, &[("logs", "completed")], false);
    assert_eq!(
        session.work(&event),
        finished,
        "not delayed by the first turn"
    );
}

#[test]
fn a_turn_grok_starts_by_itself_keeps_waiting_for_what_the_user_started() {
    for prompt in [
        "task-completed-tests",
        "notifications-1",
        "subagent-completed-child",
        "scheduler-fired-1",
    ] {
        let session = Session::new();
        session.start(0, "Serve it");
        session.background(10, "server");
        session.end(1_000, "p1", "Serving.");
        session.start(2_000, "Test it");
        session.background(2_010, "tests");
        session.background(2_020, "lint");
        session.end(3_000, "p2", "Testing.");
        session.complete(4_000, "tests", true);
        session.start(4_100, "Background task \"tests\" completed (exit code: 0).");
        session.end(5_000, prompt, "Tests pass.");
        let event = session.last();
        assert!(event.background, "{prompt}");
        session.complete(6_000, "lint", false);
        assert_eq!(
            session.work(&event),
            BackgroundWork::Finished {
                at_ms: BASE + 6_000
            },
            "{prompt}"
        );
    }
}

#[test]
fn a_message_typed_into_a_running_turn_counts_as_the_users_last() {
    let session = Session::new();
    session.start(0, "Serve it");
    session.background(10, "server");
    session.update(
        500,
        None,
        json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Also fix the title"},"_meta":{"interjection":true}}),
    );
    session.end(1_000, "p1", "Done.");
    assert!(!session.last().background);
}

#[test]
fn only_a_plain_completion_of_the_session_itself_waits_for_its_tasks() {
    let session = Session::new();
    session.start(0, "Delegate it");
    for update in ["subagent_spawned", "scheduled_task_created"] {
        session.update(
            10,
            None,
            json!({"sessionUpdate":update,"task_id":"other","subagent_id":"other"}),
        );
    }
    session.end(1_000, "p1", "Delegated.");
    assert!(!session.last().background, "subagents and schedules");

    session.start(2_000, "Build it");
    session.background(2_010, "shell");
    session.end(
        3_000,
        "p2",
        "构建准备就绪。请问是否现在继续执行数据库迁移？",
    );
    assert_eq!(session.last().kind, "reply_needed");
    assert!(!session.last().background);

    session.start(4_000, "Yes");
    session.finish(5_000, "p3", "error", "error");
    assert_eq!(session.last().kind, "failure");
    assert!(!session.last().background);
}

#[test]
fn a_message_after_the_turn_supersedes_its_held_completion() {
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.end(1_000, "p1", "Builds in the background.");
    let event = session.last();
    session.update(
        2_000,
        None,
        json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Stop"}}),
    );
    assert_eq!(session.work(&event), BackgroundWork::Superseded);
}

#[test]
fn the_task_list_is_authoritative_unless_truncated() {
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.list(20, &[("watch", "running")], true);
    session.end(1_000, "p1", "Builds in the background.");
    let event = session.last();
    session.list(2_000, &[("watch", "completed")], true);
    assert_eq!(session.work(&event), BackgroundWork::Running);
    // Loading a session after a crash lists what is really there.
    session.list(3_000, &[], false);
    assert_eq!(
        session.work(&event),
        BackgroundWork::Finished {
            at_ms: BASE + 3_000
        }
    );
}

#[test]
fn a_task_that_ends_during_the_turn_waits_for_its_wake_up() {
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.complete(500, "shell", true);
    session.end(9_000, "p1", "Still looking.");
    let event = session.last();
    assert!(event.background);
    // The wake-up starts within the quiet time counted from the turn's end.
    assert_eq!(
        session.work(&event),
        BackgroundWork::Finished {
            at_ms: BASE + 9_000
        }
    );
    session.start(9_100, "Background task \"shell\" completed (exit code: 0).");
    session.end(10_000, "task-completed-shell", "Built.");
    assert!(!session.last().background);

    // A wake-up that never came does not hold later turns of the user.
    session.complete(11_000, "other", true);
    session.start(12_000, "Next");
    session.end(13_000, "p2", "Done.");
    assert!(!session.last().background);
}

#[test]
fn a_silent_wake_up_speaks_for_the_completion_it_replaces() {
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.background(11, "watch");
    session.end(1_000, "p1", "Builds in the background.");
    let first = session.last();

    session.complete(60_000, "shell", true);
    session.start(
        60_100,
        "Background task \"shell\" completed (exit code: 0).",
    );
    assert_eq!(session.work(&first), BackgroundWork::Superseded);
    session.end(61_000, "task-completed-shell", "");
    let second = session.last();
    assert_eq!(second.body, first.body);
    assert_eq!(second.timestamp_ms, BASE + 61_000);
    assert_ne!(second.turn_id, first.turn_id);
    assert_eq!(second.position, 4);
    assert!(second.background, "the monitor still runs");

    session.complete(90_000, "watch", true);
    session.start(
        90_100,
        "Background task \"other\" completed.\n\nMonitor \"watch\" ended: [monitor ended: exited (code 0)].",
    );
    session.end(91_000, "notifications-1", "");
    let third = session.last();
    assert_eq!((third.position, &third.body), (6, &first.body));
    assert!(!third.background);
    let scan = notification_for_event(&session.paths, &session.id, &third).unwrap();
    assert_eq!(scan.streams[0].events.last(), Some(&third));
    assert_eq!(scan.streams[0].settled_count, 6);
}

#[test]
fn a_silent_wake_up_may_end_after_the_cap_it_started_before() {
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.end(1_000, "p1", "Builds in the background.");
    let first = session.last();
    session.complete(BACKGROUND_HOLD_CAP_MS, "shell", true);
    session.start(BACKGROUND_HOLD_CAP_MS + 500, "woken");
    session.end(BACKGROUND_HOLD_CAP_MS + 60_000, "task-completed-shell", "");
    assert_eq!(session.events().len(), 2);
    assert_eq!(session.last().body, first.body);
}

#[test]
fn a_silent_turn_never_borrows_an_answer_without_proof() {
    // Each case: the silent turn's start, prompt text and prompt id.
    for (at, ask, prompt) in [
        (60_000, "Background task \"shell\" completed.", "p2"),
        (60_000, "woken", "task-completed-other"),
        (60_000, "Monitor \"other\" ended.", "notifications-1"),
        (60_000, "nothing named", "notifications-1"),
        (60_000, "woken", "subagent-completed-shell"),
        (
            BACKGROUND_HOLD_CAP_MS + 1_000,
            "woken",
            "task-completed-shell",
        ),
    ] {
        let session = Session::new();
        session.start(0, "Build it");
        session.background(10, "shell");
        session.end(1_000, "p1", "Builds in the background.");
        session.complete(at - 10, "shell", true);
        session.start(at, ask);
        session.end(at + 100, prompt, "");
        assert_eq!(session.events().len(), 1, "{prompt}: {ask}");
    }
    // A turn of the user's own in between ends the claim.
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.end(1_000, "p1", "Builds in the background.");
    session.start(2_000, "Wait");
    session.finish(3_000, "p2", "cancelled", "cancelled");
    session.complete(60_000, "shell", true);
    session.start(60_100, "woken");
    session.end(61_000, "task-completed-shell", "");
    assert_eq!(session.events().len(), 1);
}

#[cfg(unix)]
#[test]
fn tasks_are_gone_only_with_the_session_process_and_any_leader() {
    use std::process::{Command, Stdio};
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.end(1_000, "p1", "Builds in the background.");
    let event = session.last();
    assert_eq!(session.work(&event), BackgroundWork::Running);

    // The journals stay as they were, so the answer cannot come from a cache.
    activity::test_owner(None, "");
    let reads = PROBE_READS.with(|c| c.get());
    assert_eq!(session.work(&event), BackgroundWork::Exited);
    assert_eq!(PROBE_READS.with(|c| c.get()), reads);

    // The TUI left, its leader keeps the session.
    fs::create_dir_all(session.paths.home.join("bin")).unwrap();
    let grok = session.paths.home.join("bin/grok");
    crate::write_executable_fixture(&grok, "#!/bin/sh\nread -r _\n");
    let mut leader = Command::new(&grok).stdin(Stdio::piped()).spawn().unwrap();
    let lock = session.paths.home.join("leader.lock");
    fs::write(&lock, leader.id().to_string()).unwrap();
    assert_eq!(session.work(&event), BackgroundWork::Running);
    drop(leader.stdin.take());
    leader.wait().unwrap();
    assert_eq!(session.work(&event), BackgroundWork::Exited);
    fs::write(&lock, "").unwrap();
    assert_eq!(session.work(&event), BackgroundWork::Unknown);
}

#[test]
fn unreadable_or_missing_records_never_read_as_an_exit() {
    let session = Session::new();
    session.start(0, "Build it");
    session.background(10, "shell");
    session.end(1_000, "p1", "Builds in the background.");
    let event = session.last();
    fs::write(session.paths.home.join("active_sessions.json"), "broken").unwrap();
    activity::test_owner(None, "");
    assert_eq!(session.work(&event), BackgroundWork::Unknown);
    let beyond = NativeTurnEvent {
        position: 9,
        ..event.clone()
    };
    assert_eq!(session.work(&beyond), BackgroundWork::Unknown);
    let missing = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        background_work(&session.paths, &missing, &event).unwrap(),
        BackgroundWork::Unknown
    );
    fs::write(session.dir.join("updates.jsonl"), "broken\n").unwrap();
    assert!(background_work(&session.paths, &session.id, &event).is_err());
}

#[test]
fn a_change_reads_only_the_sessions_it_names() {
    let (paths, id, dir) = fixture();
    let other = dir.with_file_name(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&other).unwrap();
    fs::write(dir.join("events.jsonl"), "").unwrap();
    for name in ["summary.json", "events.jsonl", "updates.jsonl"] {
        fs::copy(dir.join(name), other.join(name)).unwrap();
    }
    let registry = paths.home.join("active_sessions.json");
    let root = paths.sessions().canonicalize().unwrap().join("%2Fwork");
    let files = |dir: &std::path::Path| {
        ["summary.json", "events.jsonl", "updates.jsonl"].map(|name| dir.join(name))
    };
    let main = files(&root.join(&id));
    let mut expected = vec![registry.clone()];
    expected.extend(main.clone());
    expected.extend(files(&root.join(other.file_name().unwrap())));
    assert_eq!(
        notification_watch(&paths).files(),
        expected.into_iter().collect()
    );

    let ids = |changed: &[PathBuf]| -> Vec<String> {
        let scan = notification_changes(&paths, changed).unwrap();
        assert_eq!(scan.errors, 0);
        scan.streams.into_iter().map(|stream| stream.id).collect()
    };
    assert_eq!(ids(&main[1..]), [id]);
    assert!(ids(&[registry]).is_empty());
    fs::remove_dir_all(&dir).unwrap();
    assert!(ids(&main).is_empty());
    fs::remove_dir_all(paths.home).unwrap();
}
