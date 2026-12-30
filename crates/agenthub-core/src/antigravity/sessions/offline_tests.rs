use super::*;
use crate::native_probe::{self, BackgroundWork, NativeTurnEvent};
use crate::services::sessions::SessionOperation;
use serde_json::json;

const PARENT: &str = "a0000000-0000-4000-8000-000000000001";
const OTHER: &str = "a0000000-0000-4000-8000-000000000002";
const CHILD: &str = "a0000000-0000-4000-8000-000000000003";

struct Store {
    paths: AntigravityPaths,
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.paths.home);
    }
}

impl Store {
    fn new() -> Self {
        let home =
            std::env::temp_dir().join(format!("agenthub-ag-offline-{}", uuid::Uuid::new_v4()));
        for dir in ["conversations", "brain", "presence", "annotations"] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        Self {
            paths: AntigravityPaths::offline(home),
        }
    }

    fn pb(&self, id: &str) {
        fs::write(
            self.paths.conversations_dir().join(format!("{id}.pb")),
            b"pb",
        )
        .unwrap();
    }

    /// A conversation database whose metadata names `parent` and `root`.
    fn db(&self, id: &str, parent: Option<&str>, root: &str) -> Connection {
        let conn =
            Connection::open(self.paths.conversations_dir().join(format!("{id}.db"))).unwrap();
        conn.execute_batch(
            "CREATE TABLE trajectory_meta (trajectory_id TEXT, cascade_id TEXT);
             CREATE TABLE trajectory_metadata_blob (id TEXT DEFAULT 'main', data BLOB);
             CREATE TABLE executor_metadata (idx INTEGER PRIMARY KEY, data BLOB);
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, step_payload BLOB, metadata BLOB, task_details BLOB);",
        )
        .unwrap();
        let mut blob = Vec::new();
        for (field, value) in [(5u8, parent), (6, Some(root))] {
            if let Some(value) = value {
                blob.extend([field << 3 | 2, value.len() as u8]);
                blob.extend(value.as_bytes());
            }
        }
        conn.execute(
            "INSERT INTO trajectory_metadata_blob (data) VALUES (?1)",
            [blob],
        )
        .unwrap();
        conn
    }

    fn transcript(&self, id: &str, rows: &[Value]) {
        let logs = self
            .paths
            .brain_dir()
            .join(id)
            .join(".system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        let path = logs.join("transcript_full.jsonl");
        fs::write(&path, text).unwrap();
        // A freshly written child still counts as handing over to its parent.
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
    }

    fn archive(&self, id: &str) {
        fs::write(
            self.paths.annotations_dir().join(format!("{id}.pbtxt")),
            "archived:true\n",
        )
        .unwrap();
    }

    fn listed(&self) -> BTreeSet<String> {
        list_sessions(&self.paths, &ProviderListRequest::default())
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect()
    }

    fn stored(&self, id: &str) -> bool {
        has_primary_session_storage(&self.paths, id)
    }
}

/// Native rows: calls carry no ID, and results follow in call order.
fn call(name: &str) -> Value {
    json!({"name": name, "args": {}})
}

fn planner(calls: Vec<Value>) -> Value {
    json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","created_at":"2026-01-01T00:00:01Z","tool_calls":calls})
}

fn result(content: String) -> Value {
    json!({"type":"GENERIC","source":"MODEL","status":"DONE","created_at":"2026-01-01T00:00:02Z","content":content})
}

fn mentions(id: &str) -> String {
    format!("Created At: 2026-01-01T00:00:02Z\n{{\"conversationId\":\"{id}\"}}")
}

fn spawned(id: &str) -> String {
    format!("Created At: 2026-01-01T00:00:02Z\nCreated the following subagent:\n{{\"conversationId\":\"{id}\"}}")
}

fn parent_rows() -> Vec<Value> {
    vec![
        json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","created_at":"2026-01-01T00:00:00Z","content":"<USER_REQUEST>\nfixture\n</USER_REQUEST>"}),
        planner(vec![call("read_file"), call("invoke_subagent")]),
        result(mentions(OTHER)),
        result(spawned(CHILD)),
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","created_at":"2026-01-01T00:00:03Z","content":"done"}),
    ]
}

#[test]
fn a_conversation_only_mentioned_by_a_tool_is_never_listed_or_deleted_as_a_child() {
    // The list and the confirmed deletion.
    let store = Store::new();
    for id in [PARENT, OTHER, CHILD] {
        store.pb(id);
    }
    store.transcript(PARENT, &parent_rows());
    assert_eq!(
        store.listed(),
        BTreeSet::from([PARENT.into(), OTHER.into()])
    );
    let preview = preview_batch_item(&store.paths, PARENT, SessionOperation::Delete, true).unwrap();
    assert!(preview.allowed, "{:?}", preview.reason);
    assert_eq!(preview.descendants, [CHILD]);
    assert!(execute_batch_item(
        &store.paths,
        PARENT,
        SessionOperation::Delete,
        &[OTHER.into()],
        true
    )
    .is_err());
    let deleted = execute_batch_item(
        &store.paths,
        PARENT,
        SessionOperation::Delete,
        &preview.descendants,
        true,
    )
    .unwrap();
    assert_eq!(deleted.status, "succeeded");
    assert_eq!(deleted.deleted_ids, [CHILD, PARENT]);
    assert!(store.stored(OTHER));
    assert!(!store.stored(CHILD) && !store.stored(PARENT));

    // The unified cleanup of the archived parent.
    let store = Store::new();
    for id in [PARENT, OTHER, CHILD] {
        store.pb(id);
    }
    store.transcript(PARENT, &parent_rows());
    store.archive(PARENT);
    let candidates = preview_unified_cleanup_candidates(&store.paths).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, PARENT);
    execute_unified_cleanup_targets(
        &store.paths,
        &[(PARENT.into(), candidates[0].fingerprint.clone())],
    )
    .unwrap();
    assert!(store.stored(OTHER));
    assert!(!store.stored(CHILD) && !store.stored(PARENT));
}

#[test]
fn a_transcript_child_whose_own_records_name_another_origin_is_left_out() {
    const ELSEWHERE: &str = "a0000000-0000-4000-8000-000000000004";
    let store = Store::new();
    store.pb(PARENT);
    store.db(OTHER, None, OTHER);
    store.db(ELSEWHERE, Some(OTHER), OTHER);
    store.db(CHILD, Some(PARENT), PARENT);
    let rows = |ids: &[&str]| {
        let mut rows = vec![planner(
            ids.iter().map(|_| call("invoke_subagent")).collect(),
        )];
        rows.extend(ids.iter().map(|id| result(spawned(id))));
        rows
    };
    store.transcript(PARENT, &rows(&[OTHER, ELSEWHERE, CHILD]));
    assert_eq!(
        extract_transcript_spawned_subagents(&store.paths, PARENT),
        [CHILD]
    );
    let descendants = |id: &str| {
        preview_batch_item(&store.paths, id, SessionOperation::Delete, true)
            .unwrap()
            .descendants
    };
    assert_eq!(descendants(PARENT), [CHILD]);
    assert_eq!(descendants(OTHER), [ELSEWHERE]);
}

#[test]
fn a_result_without_its_call_counts_only_in_the_tools_own_wording() {
    let store = Store::new();
    store.pb(PARENT);
    store.transcript(PARENT, &[result(mentions(OTHER)), result(spawned(CHILD))]);
    assert_eq!(
        extract_transcript_spawned_subagents(&store.paths, PARENT),
        [CHILD]
    );
}

const GRANDCHILD: &str = "a0000000-0000-4000-8000-000000000005";

impl Store {
    /// Holds the conversation's presence lock, as its running owner does.
    fn lock(&self, id: &str) -> fs::File {
        use std::os::fd::AsRawFd;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.paths.presence_dir().join(format!("{id}.lock")))
            .unwrap();
        // SAFETY: the descriptor belongs to `file`, which outlives the call.
        assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
        file
    }

    fn status(&self, id: &str) -> String {
        session_summary(&self.paths, id).unwrap().status
    }
}

/// A finished turn that spawned `children`, none of which reported back.
fn delegating_rows(children: &[&str]) -> Vec<Value> {
    let mut rows = vec![
        json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","created_at":"2026-01-01T00:00:00Z","content":"<USER_REQUEST>\nfixture\n</USER_REQUEST>"}),
    ];
    if !children.is_empty() {
        rows.push(planner(
            children.iter().map(|_| call("invoke_subagent")).collect(),
        ));
        rows.extend(children.iter().map(|id| result(spawned(id))));
    }
    rows.push(json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","created_at":"2026-01-01T00:00:03Z","content":"done"}));
    rows
}

#[test]
fn descendants_that_spawned_each_other_do_not_recurse_forever() {
    let store = Store::new();
    for id in [PARENT, OTHER, CHILD] {
        store.pb(id);
    }
    store.transcript(PARENT, &delegating_rows(&[OTHER]));
    store.transcript(OTHER, &delegating_rows(&[CHILD]));
    store.transcript(CHILD, &delegating_rows(&[OTHER]));
    let _lock = store.lock(PARENT);
    assert_eq!(store.status(PARENT), "idle");
}

#[test]
fn a_descendant_shared_by_two_branches_still_reports_its_running_state() {
    let store = Store::new();
    for id in [PARENT, OTHER, CHILD, GRANDCHILD] {
        store.pb(id);
    }
    store.transcript(PARENT, &delegating_rows(&[OTHER, CHILD]));
    for id in [OTHER, CHILD] {
        store.transcript(id, &delegating_rows(&[GRANDCHILD]));
    }
    store.transcript(GRANDCHILD, &delegating_rows(&[]));
    let _lock = store.lock(PARENT);
    assert_eq!(store.status(PARENT), "idle");
    let mut running = delegating_rows(&[]);
    running.push(json!({"type":"GENERIC","source":"MODEL","status":"RUNNING","created_at":"2026-01-01T00:00:04Z","content":"working"}));
    store.transcript(GRANDCHILD, &running);
    assert_eq!(store.status(PARENT), "running");
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

/// Protobuf length-delimited field.
fn field(number: u64, payload: &[u8]) -> Vec<u8> {
    [
        varint(number << 3 | 2),
        varint(payload.len() as u64),
        payload.to_vec(),
    ]
    .concat()
}

fn number(number: u64, value: u64) -> Vec<u8> {
    [varint(number << 3), varint(value)].concat()
}

fn time(field_number: u64, at: jiff::Timestamp) -> Vec<u8> {
    let secs = number(1, at.as_second() as u64);
    let nanos = number(2, at.subsec_nanosecond() as u64);
    field(field_number, &[secs, nanos].concat())
}

#[test]
fn a_locked_database_fails_the_read_instead_of_leaving_an_empty_history_behind() {
    let store = Store::new();
    let conn = store.db(PARENT, None, PARENT);
    for (idx, step_type, payload) in [
        (0, 14, Some(field(19, &field(2, b"question")))),
        (1, 15, Some(field(20, &field(1, b"answer")))),
        (2, 101, None),
    ] {
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?1, ?2, 3, ?3)",
            params![idx, step_type, payload],
        )
        .unwrap();
    }
    let db = store.paths.conversations_dir().join(format!("{PARENT}.db"));
    let stamp = FileStamp::sqlite_read_pair(&db);
    conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(load_all_events(&store.paths, PARENT).is_err());
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(FileStamp::sqlite_read_pair(&db), stamp);
    let events = load_all_events(&store.paths, PARENT).unwrap();
    let texts: Vec<_> = events.iter().filter_map(|ev| ev.text.as_deref()).collect();
    assert_eq!(texts, ["question", "answer"]);
}

/// A turn that left `sleep 600` running, as the agent writes it: arguments are
/// JSON text, the result row stays open for good, and the reply ends the turn.
struct Commanded {
    store: Store,
    conn: Connection,
    /// The command's start; the turn ended ten seconds later unless `aged`.
    started: jiff::Timestamp,
    rows: Vec<Value>,
}

const EXECUTION: &str = "b0000000-0000-4000-8000-000000000001";

impl Commanded {
    fn new(command: Value) -> Self {
        Self::aged(command, 60, 10)
    }

    /// The command started `age` seconds ago, and `reply` seconds before the
    /// turn ended.
    fn aged(command: Value, age: i64, reply: i64) -> Self {
        let store = Store::new();
        let conn = store.db(PARENT, None, PARENT);
        let started = jiff::Timestamp::from_millisecond(
            jiff::Timestamp::now().as_millisecond() - age * 1_000,
        )
        .unwrap();
        let mut fixture = Self {
            store,
            conn,
            started,
            rows: Vec::new(),
        };
        let task = format!("{PARENT}/task-2");
        fixture.rows = vec![
            json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":fixture.stamp(-2),"content":"<USER_REQUEST>\nfixture\n</USER_REQUEST>"}),
            json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":fixture.stamp(-1),"tool_calls":[command]}),
            json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"RUNNING","created_at":fixture.stamp(0),"content":format!("Created At: {}\nTool is running as a background task with task id: {task}\nTask Description: sleep 600\nTask logs are available at: file:///fixture/task-2.log", fixture.at(0))}),
            json!({"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":fixture.stamp(reply),"content":"started"}),
        ];
        fixture.write();
        for (idx, step_type) in [(0, 14), (1, 15), (2, 132), (3, 15)] {
            fixture.step(
                idx,
                step_type,
                if idx == 2 { 2 } else { 3 },
                EXECUTION,
                None,
            );
        }
        fixture
            .conn
            .execute(
                "UPDATE steps SET task_details = ?1 WHERE idx = 2",
                [[
                    field(1, task.as_bytes()),
                    field(4, b"sleep 600"),
                    time(8, fixture.started),
                ]
                .concat()],
            )
            .unwrap();
        fixture.execution(0, EXECUTION, 3);
        fixture
            .conn
            .execute(
                "INSERT INTO trajectory_meta VALUES ('fixture-trajectory', ?1)",
                [PARENT],
            )
            .unwrap();
        fixture
            .conn
            .execute(
                "UPDATE trajectory_metadata_blob SET data = CAST(data || ?1 AS BLOB)",
                [time(2, "2026-01-01T00:00:00.385103Z".parse().unwrap())],
            )
            .unwrap();
        fixture
    }

    fn running() -> Self {
        Self::new(Self::sleep())
    }

    fn sleep() -> Value {
        json!({"name":"run_command","args":{"CommandLine":"\"sleep 600\"","IsDaemon":"false","WaitMsBeforeAsync":"500"}})
    }

    fn at(&self, secs: i64) -> jiff::Timestamp {
        self.started + jiff::SignedDuration::from_secs(secs)
    }

    fn stamp(&self, secs: i64) -> String {
        self.at(secs).to_string()
    }

    fn write(&self) {
        self.store.transcript(PARENT, &self.rows);
    }

    fn step(
        &self,
        idx: u64,
        step_type: i64,
        status: i64,
        execution: &str,
        ended: Option<jiff::Timestamp>,
    ) {
        let mut metadata = [time(1, self.started), field(12, execution.as_bytes())].concat();
        if step_type == 132 {
            let args = br#"{"CommandLine":"sleep 600","IsDaemon":false}"#;
            metadata.extend(field(
                4,
                &[field(2, b"run_command"), field(3, args)].concat(),
            ));
        }
        if let Some(ended) = ended.or((step_type == 15).then(|| self.at(10))) {
            metadata.extend(time(8, ended));
        }
        let payload = match step_type {
            14 => field(19, &field(2, b"fixture")),
            15 => field(20, &field(1, b"started")),
            _ => Vec::new(),
        };
        self.conn
            .execute(
                "INSERT INTO steps (idx, step_type, status, metadata, step_payload)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (idx) DO UPDATE SET status = excluded.status, metadata = excluded.metadata",
                params![idx, step_type, status, metadata, payload],
            )
            .unwrap();
    }

    fn execution(&self, idx: u64, execution: &str, last_step: u64) {
        let data = [
            number(1, 4),
            number(3, last_step),
            field(9, execution.as_bytes()),
        ]
        .concat();
        self.conn
            .execute(
                "INSERT INTO executor_metadata VALUES (?1, ?2)",
                params![idx, data],
            )
            .unwrap();
    }

    fn events(&self) -> Vec<NativeTurnEvent> {
        let scan = scan_offline_store(&self.store.paths, None).unwrap();
        assert_eq!(scan.errors, 0);
        scan.streams[0].events.to_vec()
    }

    fn completion(&self) -> NativeTurnEvent {
        let events = self.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "completion");
        events[0].clone()
    }

    fn work(&self, held: &NativeTurnEvent) -> BackgroundWork {
        offline_background_work(&self.store.paths, PARENT, held).unwrap()
    }

    fn wake_up(&self) -> Value {
        json!({"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":self.stamp(45),"content":format!("The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp={} sender={PARENT}/task-2 priority=MESSAGE_PRIORITY_HIGH content=Task id \"{PARENT}/task-2\" finished with result:\nDuration: 45s\nCommand exited with code 0.\n</SYSTEM_MESSAGE>", self.at(45))})
    }
}

#[test]
fn an_offline_completion_waits_for_its_command_and_yields_to_the_wake_up() {
    let mut turn = Commanded::running();
    let _lock = turn.store.lock(PARENT);
    let held = turn.completion();
    assert_eq!((held.position, held.background), (4, true));
    assert_eq!(turn.work(&held), BackgroundWork::Running);

    // A cancelled command wakes nobody; only the database says it ended.
    turn.step(2, 132, 6, EXECUTION, Some(turn.at(30)));
    assert_eq!(
        turn.work(&held),
        BackgroundWork::Finished {
            at_ms: turn.at(30).as_millisecond()
        }
    );
    let released = turn.completion();
    assert!(!released.background);
    assert!(native_probe::same_event(&released, &held));

    // The reply to a wake-up can take longer than the quiet period, so its
    // message alone already belongs to the next turn.
    let ended = turn.rows.clone();
    turn.rows.push(turn.wake_up());
    turn.write();
    assert_eq!(turn.work(&held), BackgroundWork::Superseded);
    turn.rows.push(json!({"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":turn.stamp(46),"content":"finished"}));
    turn.write();
    let next = turn.completion();
    assert_eq!((next.position, next.background), (6, false));
    assert_eq!(turn.work(&held), BackgroundWork::Superseded);

    turn.rows = ended;
    turn.rows.push(json!({"step_index":4,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":turn.stamp(20),"content":"<USER_REQUEST>\nnext\n</USER_REQUEST>"}));
    turn.write();
    assert_eq!(turn.work(&held), BackgroundWork::Superseded);
}

#[test]
fn a_held_completion_waits_from_the_end_of_its_turn_not_the_start_of_its_command() {
    const HOUR: i64 = 60 * 60;
    let turn = Commanded::aged(Commanded::sleep(), 5 * HOUR, 3 * HOUR);
    let _lock = turn.store.lock(PARENT);
    assert_eq!(turn.work(&turn.completion()), BackgroundWork::Running);
    // A step that was already that old when the turn ended was never closed.
    let turn = Commanded::aged(Commanded::sleep(), 6 * HOUR, 5 * HOUR);
    let _lock = turn.store.lock(PARENT);
    assert!(matches!(
        turn.work(&turn.completion()),
        BackgroundWork::Finished { .. }
    ));
}

#[test]
fn quitting_the_agent_releases_a_completion_although_the_lock_file_stays() {
    let turn = Commanded::running();
    let lock = turn.store.lock(PARENT);
    let held = turn.completion();
    drop(lock);
    assert_eq!(turn.work(&held), BackgroundWork::Exited);
    let released = turn.completion();
    assert!(!released.background);
    assert!(native_probe::same_event(&released, &held));

    // Without the file nobody can tell that the agent is gone.
    let lock_path = turn
        .store
        .paths
        .presence_dir()
        .join(format!("{PARENT}.lock"));
    fs::remove_file(&lock_path).unwrap();
    assert_eq!(turn.work(&held), BackgroundWork::Running);

    // Nor from an unreadable one, nor while the new database state is locked.
    fs::create_dir(&lock_path).unwrap();
    assert!(offline_background_work(&turn.store.paths, PARENT, &held).is_err());
    fs::remove_dir(&lock_path).unwrap();
    turn.step(2, 132, 3, EXECUTION, Some(turn.at(30)));
    turn.conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(offline_background_work(&turn.store.paths, PARENT, &held).is_err());
    turn.conn.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn commands_count_across_wake_ups_until_they_are_reported_stopped_or_killed() {
    let mut turn = Commanded::running();
    let _lock = turn.store.lock(PARENT);
    // Leaves the transcript as the only witness.
    fs::rename(
        turn.store
            .paths
            .conversations_dir()
            .join(format!("{PARENT}.db")),
        turn.store.paths.home.join("aside.db"),
    )
    .unwrap();
    turn.store.pb(PARENT);
    turn.rows.extend([
        json!({"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":turn.stamp(20),"content":"[Message] sender=system content=Reminder"}),
        json!({"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":turn.stamp(21),"content":"second reply"}),
    ]);
    turn.write();
    assert!(turn.completion().background);
    let two_turns = turn.rows.clone();

    let message = |text: String| {
        let mut row = turn.wake_up();
        row["content"] = json!(format!("[Message] sender=system content={text}"));
        row
    };
    let killed = [
        json!({"step_index":6,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":turn.stamp(22),"tool_calls":[{"name":"manage_task","args":{"Action":"\"kill\"","TaskId":"\"task-2\""}}]}),
        json!({"step_index":7,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":turn.stamp(23),"content":"killed"}),
    ];
    let still_running = message(format!(
        "Background command is still running after 60s: {PARENT}/task-2"
    ));
    let stopped = message(
        "[Notice] All your subagents and background tasks have been stopped due to restart.".into(),
    );
    for (rows, background) in [
        (vec![still_running], true),
        (vec![stopped], false),
        (vec![turn.wake_up()], false),
        (killed.to_vec(), false),
    ] {
        turn.rows = two_turns.clone();
        turn.rows.extend(rows);
        turn.rows.push(json!({"step_index":8,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":turn.stamp(24),"content":"last reply"}));
        turn.write();
        assert_eq!(turn.completion().background, background);
    }
}

#[test]
fn an_offline_completion_waits_only_for_commands_started_since_the_user_last_spoke() {
    let mut turn = Commanded::running();
    let _lock = turn.store.lock(PARENT);
    let next = "b0000000-0000-4000-8000-000000000002";
    let user = json!({"step_index":4,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":turn.stamp(20),"content":"<USER_REQUEST>\nnext\n</USER_REQUEST>"});
    let reply = json!({"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":turn.stamp(21),"content":"second reply"});
    turn.rows.extend([user, reply.clone()]);
    turn.write();
    turn.step(4, 14, 3, next, None);
    turn.step(5, 15, 3, next, None);
    turn.execution(1, next, 5);
    let transcript = turn.store.paths.brain_dir().join(PARENT);
    let aside = turn.store.paths.home.join("aside");
    let without_transcript = |read: &dyn Fn()| {
        fs::rename(&transcript, &aside).unwrap();
        read();
        fs::rename(&aside, &transcript).unwrap();
    };
    let released = || {
        let event = turn.completion();
        assert_eq!((event.position, event.background), (6, false));
    };
    released();
    without_transcript(&released);

    // One of this turn holds it, and only that one releases it.
    turn.rows.truncate(5);
    let mut started = turn.rows[2].clone();
    started["content"] = json!(started["content"]
        .as_str()
        .unwrap()
        .replace("/task-2", "/task-6"));
    turn.rows
        .extend([turn.rows[1].clone(), started, reply.clone()]);
    turn.write();
    turn.step(5, 15, 3, next, None);
    turn.step(6, 132, 2, next, None);
    turn.conn
        .execute(
            "UPDATE steps SET task_details = ?1 WHERE idx = 6",
            [[
                field(1, format!("{PARENT}/task-6").as_bytes()),
                time(8, turn.started),
            ]
            .concat()],
        )
        .unwrap();
    turn.step(7, 15, 3, next, None);
    turn.execution(2, next, 7);
    let held = turn.completion();
    assert_eq!((held.position, held.background), (8, true));
    without_transcript(&|| assert!(turn.completion().background));
    assert_eq!(turn.work(&held), BackgroundWork::Running);
    turn.step(6, 132, 3, next, Some(turn.at(30)));
    let finished = BackgroundWork::Finished {
        at_ms: turn.at(30).as_millisecond(),
    };
    assert_eq!(turn.work(&held), finished);
    turn.step(2, 132, 3, EXECUTION, Some(turn.at(50)));
    assert_eq!(turn.work(&held), finished);
    without_transcript(&|| assert!(!turn.completion().background));
}

#[test]
fn daemons_questions_and_failures_are_never_held_offline() {
    let daemon = Commanded::new(
        json!({"name":"run_command","args":{"CommandLine":"\"pnpm dev\"","IsDaemon":"true"}}),
    );
    let _daemon_lock = daemon.store.lock(PARENT);
    assert!(!daemon.completion().background);

    let mut turn = Commanded::running();
    let _lock = turn.store.lock(PARENT);
    turn.rows[3]["content"] = json!("已在后台启动。你希望完成后直接部署吗？");
    turn.write();
    let events = turn.events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].kind.as_str(), events[0].background),
        ("reply_needed", false)
    );
    turn.rows[3] = json!({"step_index":3,"source":"MODEL","type":"ERROR_MESSAGE","status":"ERROR","created_at":turn.stamp(10),"content":"fixture error"});
    turn.write();
    let events = turn.events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].kind.as_str(), events[0].background),
        ("failure", false)
    );
}

#[test]
fn a_conversation_without_a_transcript_reads_its_commands_from_the_database() {
    let turn = Commanded::running();
    let _lock = turn.store.lock(PARENT);
    fs::remove_dir_all(turn.store.paths.brain_dir().join(PARENT)).unwrap();
    let held = turn.completion();
    assert_eq!((held.position, held.background), (4, true));
    assert_eq!(held.timestamp_ms, turn.at(10).as_millisecond());
    assert_eq!(turn.work(&held), BackgroundWork::Running);

    turn.step(2, 132, 3, EXECUTION, Some(turn.at(30)));
    let released = turn.completion();
    assert!(!released.background);
    assert!(native_probe::same_event(&released, &held));
    // The wake-up starts another turn here as well.
    turn.step(4, 101, 3, "b0000000-0000-4000-8000-000000000002", None);
    assert_eq!(turn.work(&held), BackgroundWork::Superseded);
}

#[test]
fn the_app_database_proves_a_held_completion_after_the_app_quit() {
    let turn = Commanded::running();
    let summary = json!({"trajectoryId":"fixture-trajectory","createdTime":"2026-01-01T00:00:00.385103Z","trajectoryMetadata":{"rootConversationId":PARENT}});
    let held = NativeTurnEvent {
        position: 4,
        turn_id: EXECUTION.into(),
        kind: "completion".into(),
        body: "started".into(),
        timestamp_ms: turn.at(10).as_millisecond(),
        prompt_id: None,
        background: true,
    };
    let read = |held: &NativeTurnEvent| {
        offline_app_stream(&turn.store.paths, PARENT, held)
            .unwrap()
            .unwrap()
    };
    let stream = read(&held);
    assert_eq!(
        stream.identity,
        crate::antigravity::identity(PARENT, &summary).unwrap()
    );
    assert!(native_probe::same_event(&stream.events[0], &held));
    assert_eq!(
        running_command_steps(&turn.store.paths, PARENT)
            .unwrap()
            .len(),
        1
    );

    // Another execution, or merely the message that starts one, replaces it.
    let elsewhere = NativeTurnEvent {
        turn_id: "b0000000-0000-4000-8000-000000000009".into(),
        ..held.clone()
    };
    assert!(read(&elsewhere).events.is_empty());
    let next = "b0000000-0000-4000-8000-000000000002";
    turn.step(4, 101, 3, next, None);
    assert!(read(&held).events.is_empty());
    turn.step(5, 15, 3, next, None);
    turn.execution(1, next, 5);
    assert!(read(&held).events.is_empty());

    turn.conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(offline_app_stream(&turn.store.paths, PARENT, &held).is_err());
    turn.conn.execute_batch("ROLLBACK").unwrap();
    assert!(offline_app_stream(&turn.store.paths, OTHER, &held)
        .unwrap()
        .is_none());
}

/// Native transcripts store each argument value as JSON text of its own.
fn native_call(name: &str, args: Value) -> Value {
    let args: serde_json::Map<String, Value> = args
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), Value::String(value.to_string())))
        .collect();
    json!({"name": name, "args": args})
}

#[test]
fn native_argument_text_carries_questions_and_feedback_requests() {
    let store = Store::new();
    store.pb(PARENT);
    let _lock = store.lock(PARENT);
    let now = jiff::Timestamp::now().to_string();
    let planner = |calls: Value, content: &str| json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","created_at":now,"tool_calls":calls,"content":content});
    let user = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","created_at":now,"content":"<USER_REQUEST>\nfixture\n</USER_REQUEST>"});
    let event = || {
        let scan = scan_offline_store(&store.paths, Some(PARENT)).unwrap();
        let events = &scan.streams[0].events;
        assert_eq!(events.len(), 1);
        (events[0].kind.clone(), events[0].body.clone())
    };

    let question = native_call(
        "ask_question",
        json!({"questions": [{"question": "部署到哪个环境？"}]}),
    );
    store.transcript(PARENT, &[user.clone(), planner(json!([question]), "")]);
    assert_eq!(
        event(),
        ("reply_needed".to_owned(), "部署到哪个环境？".to_owned())
    );

    let artifact = native_call(
        "write_to_file",
        json!({"ArtifactMetadata": {"RequestFeedback": true, "Summary": "方案摘要"}}),
    );
    store.transcript(
        PARENT,
        &[
            user,
            planner(json!([artifact]), ""),
            result("saved".into()),
            planner(json!([]), "写好了。"),
        ],
    );
    assert_eq!(event(), ("reply_needed".to_owned(), "写好了。".to_owned()));
    assert_eq!(store.status(PARENT), "reply_needed");
}
