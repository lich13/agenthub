use super::*;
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
            "CREATE TABLE trajectory_metadata_blob (id TEXT DEFAULT 'main', data BLOB);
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

/// Protobuf length-delimited field.
fn field(number: u32, payload: &[u8]) -> Vec<u8> {
    let varint = |mut value: usize, out: &mut Vec<u8>| loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        out.push(if value == 0 { byte } else { byte | 0x80 });
        if value == 0 {
            break;
        }
    };
    let mut out = Vec::new();
    varint((number << 3 | 2) as usize, &mut out);
    varint(payload.len(), &mut out);
    out.extend(payload);
    out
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
