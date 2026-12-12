use super::*;
use crate::pi::activity::{test_processes, OccupancyReason, PiProcess};

/// Occupancy and registration state of every session, by session key.
fn session_activities(paths: &PiPaths, fresh: bool) -> Result<HashMap<String, SessionActivity>> {
    Ok(Catalog::read(paths, fresh)?
        .map(|catalog| {
            catalog
                .sessions
                .into_iter()
                .map(|session| session.key)
                .zip(catalog.activities)
                .collect()
        })
        .unwrap_or_default())
}

const CWD: &str = "/Users/example/project";
const PROJECT: &str = "--Users-example-project--";
/// 2026-01-01T00:00:00Z.
const EPOCH_MS: i64 = 1_767_225_600_000;

struct Fixture {
    agent: PathBuf,
    paths: PiPaths,
}

impl Fixture {
    fn new() -> Self {
        let agent = std::env::temp_dir().join(format!("agenthub-pi-{}", uuid::Uuid::new_v4()));
        let paths = PiPaths::at(&agent);
        fs::create_dir_all(paths.sessions.join(PROJECT)).unwrap();
        Self { agent, paths }
    }

    /// Writes one session into the project directory and returns its key.
    fn session(&self, name: &str, lines: &[Value]) -> String {
        let key = format!("{PROJECT}/{name}.jsonl");
        let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(self.path(&key), body).unwrap();
        key
    }

    fn path(&self, key: &str) -> PathBuf {
        self.paths.sessions.join(key)
    }

    fn append(&self, key: &str, text: &str) {
        let mut file = OpenOptions::new()
            .append(true)
            .open(self.path(key))
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn events(&self, key: &str) -> Vec<ProviderHistoryEvent> {
        load_all_events(&self.paths, key).unwrap().to_vec()
    }

    fn summary(&self, key: &str) -> ProviderSessionSummary {
        session_summary(&self.paths, key).unwrap()
    }

    fn list(&self) -> Vec<ProviderSessionSummary> {
        list_sessions(&self.paths, &ProviderListRequest::default()).unwrap()
    }

    fn lines(&self, key: &str) -> Vec<Value> {
        fs::read_to_string(self.path(key))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.agent);
    }
}

fn header(id: &str) -> Value {
    json!({"type": "session", "version": 3, "id": id, "timestamp": "2026-01-01T00:00:00.000Z", "cwd": CWD})
}

fn entry(kind: &str, id: &str, parent: Option<&str>, fields: Value) -> Value {
    let mut row = json!({"type": kind, "id": id, "parentId": parent, "timestamp": "2026-01-01T00:00:05.000Z"});
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    row
}

fn message(id: &str, parent: Option<&str>, message: Value) -> Value {
    entry("message", id, parent, json!({ "message": message }))
}

fn user(id: &str, parent: Option<&str>, text: &str) -> Value {
    message(
        id,
        parent,
        json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": EPOCH_MS + 1_000}),
    )
}

fn assistant(id: &str, parent: Option<&str>, content: Value, stop: &str) -> Value {
    message(
        id,
        parent,
        json!({"role": "assistant", "content": content, "stopReason": stop, "timestamp": EPOCH_MS + 2_000}),
    )
}

fn text(text: &str) -> Value {
    json!([{"type": "text", "text": text}])
}

fn tool_call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": arguments})
}

fn tool_result(id: &str, parent: &str, call: &str, name: &str, output: &str, error: bool) -> Value {
    message(
        id,
        Some(parent),
        json!({"role": "toolResult", "toolCallId": call, "toolName": name,
               "content": [{"type": "text", "text": output}], "isError": error,
               "timestamp": EPOCH_MS + 3_000}),
    )
}

fn ids(events: &[ProviderHistoryEvent]) -> Vec<&str> {
    events.iter().map(|event| event.id.as_str()).collect()
}

fn kinds(events: &[ProviderHistoryEvent]) -> Vec<&str> {
    events.iter().map(|event| event.kind.as_str()).collect()
}

/// A named, unregistered Pi process in the fixture's working directory.
fn pi_process(started_ms: i64) -> PiProcess {
    PiProcess {
        pid: 4242,
        started_ms: Some(started_ms),
        cwd: Some(PathBuf::from(CWD)),
        named: true,
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

#[test]
fn v3_branch_maps_to_events_with_stable_ids() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "main",
        &[
            header("0190aaaa"),
            entry(
                "model_change",
                "m0",
                None,
                json!({"provider": "fixture", "modelId": "fixture-model"}),
            ),
            message(
                "s0",
                Some("m0"),
                json!({"role": "system", "content": "system prompt", "timestamp": EPOCH_MS}),
            ),
            user("u1", Some("s0"), "read the notes"),
            assistant(
                "a1",
                Some("u1"),
                json!([
                    {"type": "thinking", "thinking": "need the file"},
                    {"type": "text", "text": "Reading it."},
                    tool_call("c1", "read", json!({"path": "notes.md"})),
                ]),
                "toolUse",
            ),
            tool_result("r1", "a1", "c1", "read", "file body", false),
            entry("usage", "g1", Some("r1"), json!({"kind": "turn"})),
            entry(
                "label",
                "l1",
                Some("g1"),
                json!({"targetId": "u1", "label": "start"}),
            ),
            assistant("a2", Some("l1"), text("Done."), "stop"),
        ],
    );
    let events = fixture.events(&key);
    assert_eq!(ids(&events), ["u1", "a1/0", "a1/1", "a1/2", "r1", "a2/0"]);
    assert_eq!(
        kinds(&events),
        [
            "user_message",
            "thinking",
            "assistant_message",
            "tool_call",
            "tool_result",
            "assistant_message"
        ]
    );
    assert!(events
        .iter()
        .all(|event| event.turn_id.as_deref() == Some("u1")));
    assert_eq!(
        events[0].user_message.as_ref().unwrap().text,
        "read the notes"
    );
    assert_eq!(
        events[0].timestamp.as_deref(),
        Some("2026-01-01T00:00:01+00:00")
    );
    let call = &events[3];
    assert_eq!(
        (
            call.role.as_deref(),
            call.call_id.as_deref(),
            call.status.as_deref()
        ),
        (Some("read"), Some("c1"), Some("completed"))
    );
    assert!(call.detail.as_deref().unwrap().contains("notes.md"));
    let result = &events[4];
    assert_eq!(
        (
            result.role.as_deref(),
            result.call_id.as_deref(),
            result.result.as_deref()
        ),
        (Some("read"), Some("c1"), Some("file body"))
    );

    // Appending never renames what was already read.
    fixture.append(
        &key,
        &format!(
            "{}\n{}\n",
            user("u2", Some("a2"), "and now?"),
            assistant("a3", Some("u2"), text("Nothing more."), "stop")
        ),
    );
    let grown = fixture.events(&key);
    assert_eq!(ids(&grown)[..6], ids(&events)[..]);
    assert_eq!(ids(&grown)[6..], ["u2", "a3/0"]);
    assert_eq!(grown[7].turn_id.as_deref(), Some("u2"));

    let summary = fixture.summary(&key);
    assert_eq!(summary.id, "0190aaaa");
    assert_eq!(summary.session_key, key);
    assert_eq!(summary.title, "read the notes");
    assert_eq!(summary.cwd, CWD);
    assert_eq!(summary.message_count, 5);
    assert_eq!(summary.last_message.as_deref(), Some("Nothing more."));
    assert_eq!(summary.format_version, "pi-v3");
    assert_eq!(summary.status, "idle");
    assert_eq!(
        summary.updated_at.as_deref(),
        Some("2026-01-01T00:00:02+00:00")
    );
    assert!(summary.can_rename && summary.can_delete && !summary.can_archive);
    assert!(summary.archive_block_reason.is_some());
    assert_eq!((summary.read_error, summary.read_warning), (None, None));
    assert_eq!(
        summary.storage_size.unwrap().bytes,
        Some(fs::metadata(fixture.path(&key)).unwrap().len())
    );
    assert_eq!(
        summary.workspace_root,
        crate::workspace_root::resolve_workspace_root(CWD)
    );
}

#[test]
fn older_formats_are_upgraded_in_memory_and_stay_read_only() {
    let fixture = Fixture::new();
    // Format 1 has neither a version nor entry ids: the lines form one chain.
    let v1 = fixture.session(
        "v1",
        &[
            json!({"type": "session", "id": "legacy-one", "timestamp": "2025-06-01T00:00:00.000Z", "cwd": CWD}),
            json!({"type": "message", "timestamp": "2025-06-01T00:00:01.000Z",
                   "message": {"role": "user", "content": "old question"}}),
            json!({"type": "message", "timestamp": "2025-06-01T00:00:02.000Z",
                   "message": {"role": "assistant", "content": [{"type": "text", "text": "old answer"}], "stopReason": "stop"}}),
        ],
    );
    let events = fixture.events(&v1);
    assert_eq!(ids(&events), ["line-2", "line-3/0"]);
    assert_eq!(events[1].text.as_deref(), Some("old answer"));
    assert_eq!(
        fixture.events(&v1),
        events,
        "ids do not change between reads"
    );
    let summary = fixture.summary(&v1);
    assert_eq!(summary.format_version, "pi-v1");
    assert_eq!(
        summary.updated_at.as_deref(),
        Some("2025-06-01T00:00:02+00:00")
    );
    assert!(!summary.can_rename && summary.can_delete);
    assert!(summary.rename_block_reason.unwrap().contains("只读"));
    assert!(rename_session(&fixture.paths, &v1, "new name").is_err());

    // Format 2 has the tree but still calls extension messages `hookMessage`.
    let mut v2_header = header("legacy-two");
    v2_header["version"] = 2.into();
    let v2 = fixture.session(
        "v2",
        &[
            v2_header,
            user("u1", None, "question"),
            message(
                "h1",
                Some("u1"),
                json!({"role": "hookMessage", "customType": "reminder", "content": "from an extension", "display": true}),
            ),
        ],
    );
    let events = fixture.events(&v2);
    assert_eq!(ids(&events), ["u1", "h1"]);
    assert_eq!(
        (
            events[1].kind.as_str(),
            events[1].role.as_deref(),
            events[1].text.as_deref()
        ),
        ("system", Some("custom"), Some("reminder"))
    );
    assert_eq!(events[1].detail.as_deref(), Some("from an extension"));
    let summary = fixture.summary(&v2);
    assert_eq!(summary.format_version, "pi-v2");
    assert!(!summary.can_rename);
    let before = fs::read(fixture.path(&v2)).unwrap();
    assert!(rename_session(&fixture.paths, &v2, "new name").is_err());
    assert_eq!(fs::read(fixture.path(&v2)).unwrap(), before);

    // A newer format is read as far as it is understood, but not written.
    let mut v4_header = header("future");
    v4_header["version"] = 4.into();
    let v4 = fixture.session("v4", &[v4_header, user("u1", None, "question")]);
    assert_eq!(ids(&fixture.events(&v4)), ["u1"]);
    assert!(!fixture.summary(&v4).can_rename);
}

#[test]
fn active_branch_follows_the_last_entry_across_forks_and_roots() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "tree",
        &[
            header("tree"),
            user("u1", None, "first question"),
            assistant("a1", Some("u1"), text("first answer"), "stop"),
            user("u2", Some("a1"), "abandoned question"),
            assistant("a2", Some("u2"), text("abandoned answer"), "stop"),
            // A second root in the same file.
            user("x1", None, "unrelated root"),
            // The fork Pi would resume: it ends the file.
            user("u3", Some("a1"), "kept question"),
            assistant("a3", Some("u3"), text("kept answer"), "stop"),
        ],
    );
    assert_eq!(ids(&fixture.events(&key)), ["u1", "a1/0", "u3", "a3/0"]);
    let summary = fixture.summary(&key);
    assert_eq!(summary.title, "first question");
    assert_eq!(summary.message_count, 4);
    assert_eq!(summary.last_message.as_deref(), Some("kept answer"));
    assert_eq!(summary.read_warning, None);

    // When the file ends inside the other root, only that tree is shown.
    fixture.append(
        &key,
        &format!(
            "{}\n",
            assistant("x2", Some("x1"), text("root two answer"), "stop")
        ),
    );
    assert_eq!(ids(&fixture.events(&key)), ["x1", "x2/0"]);
    let summary = fixture.summary(&key);
    assert_eq!(summary.title, "unrelated root");
    assert_eq!(summary.read_warning, None);
}

#[test]
fn branch_with_a_missing_parent_is_cut_there_with_a_warning() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "cut",
        &[
            header("cut"),
            user("u1", None, "lost question"),
            assistant("a1", Some("u1"), text("lost answer"), "stop"),
            user("u2", Some("ghost"), "reachable question"),
            assistant("a2", Some("u2"), text("reachable answer"), "stop"),
        ],
    );
    assert_eq!(ids(&fixture.events(&key)), ["u2", "a2/0"]);
    let summary = fixture.summary(&key);
    assert!(summary.read_warning.unwrap().contains("父记录缺失"));
    assert_eq!(summary.read_error, None);
    assert_eq!(summary.title, "reachable question");
    assert!(
        summary.can_rename,
        "a warning does not make the file read-only"
    );

    // A parent loop ends the walk instead of spinning.
    let looped = fixture.session(
        "loop",
        &[
            header("loop"),
            user("u1", Some("a1"), "question"),
            assistant("a1", Some("u1"), text("answer"), "stop"),
        ],
    );
    assert_eq!(ids(&fixture.events(&looped)), ["u1", "a1/0"]);
    assert!(fixture.summary(&looped).read_warning.is_some());
}

#[test]
fn context_edits_do_not_change_what_is_read() {
    let fixture = Fixture::new();
    let lines = [
        header("edits"),
        user("u1", None, "original question"),
        message(
            "a1",
            Some("u1"),
            json!({"role": "assistant", "content": [], "stopReason": "error",
                   "errorMessage": "529 overloaded", "timestamp": EPOCH_MS + 2_000}),
        ),
    ];
    let key = fixture.session("edits", &lines);
    let failure = &fixture.events(&key)[1];
    assert_eq!(
        (
            failure.id.as_str(),
            failure.kind.as_str(),
            failure.status.as_deref()
        ),
        ("a1/error", "failure", Some("failed"))
    );
    assert_eq!(failure.detail.as_deref(), Some("529 overloaded"));
    assert_eq!(fixture.summary(&key).status, "failed");

    // Pi retracts the failed attempt, rewrites the question for the model,
    // and retries. The reader still shows every original entry.
    fixture.append(
        &key,
        &format!(
            "{}\n{}\n",
            entry(
                "context_edit",
                "e1",
                Some("a1"),
                json!({"targetId": "a1", "replacement": null})
            ),
            entry(
                "context_edit",
                "e2",
                Some("e1"),
                json!({"targetId": "u1", "replacement": {"content": "rewritten for the model"}})
            ),
        ),
    );
    let events = fixture.events(&key);
    assert_eq!(ids(&events), ["u1", "a1/error"]);
    assert_eq!(
        events[0].user_message.as_ref().unwrap().text,
        "original question"
    );
    let summary = fixture.summary(&key);
    assert_eq!(summary.title, "original question");
    // A retracted failure is a retry in flight, not a failed session.
    assert_eq!(summary.status, "idle");
    test_processes(Some(vec![pi_process(0)]));
    assert_eq!(fixture.summary(&key).status, "running");
    test_processes(Some(Vec::new()));

    let state = branch_state(&fixture.paths, &key).unwrap();
    let flags: Vec<_> = state
        .entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry.kind, entry.retracted))
        .collect();
    assert_eq!(
        flags,
        [
            ("u1", EntryKind::Message, false),
            ("a1", EntryKind::Message, true),
            ("e1", EntryKind::ContextEdit, false),
            ("e2", EntryKind::ContextEdit, false),
        ]
    );
    assert_eq!(state.entries[1].stop_reason, Some(StopReason::Error));

    fixture.append(
        &key,
        &format!(
            "{}\n",
            assistant("a2", Some("e2"), text("retry worked"), "stop")
        ),
    );
    assert_eq!(ids(&fixture.events(&key)), ["u1", "a1/error", "a2/0"]);
    assert_eq!(fixture.summary(&key).status, "idle");
}

#[test]
fn summaries_extension_messages_and_direct_commands_become_rows() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "mixed",
        &[
            header("mixed"),
            entry(
                "compaction",
                "k1",
                None,
                json!({"summary": "Earlier work, compacted.", "firstKeptEntryId": "k1", "tokensBefore": 1000}),
            ),
            entry(
                "branch_summary",
                "b1",
                Some("k1"),
                json!({"fromId": "zz", "summary": "The other branch tried A."}),
            ),
            entry(
                "custom_message",
                "x1",
                Some("b1"),
                json!({"customType": "todo", "content": [{"type": "text", "text": "3 items left"}], "display": true}),
            ),
            entry(
                "custom_message",
                "x2",
                Some("x1"),
                json!({"customType": "hidden", "content": "not shown", "display": false}),
            ),
            entry("custom", "x3", Some("x2"), json!({"customType": "state", "data": {"n": 1}})),
            message(
                "s1",
                Some("x3"),
                json!({"role": "bashExecution", "command": "ls notes", "output": "a.md\nb.md",
                       "exitCode": 0, "cancelled": false, "truncated": false, "timestamp": EPOCH_MS + 4_000}),
            ),
            message(
                "s2",
                Some("s1"),
                json!({"role": "bashExecution", "command": "false", "output": "",
                       "exitCode": 1, "cancelled": false, "truncated": true, "timestamp": EPOCH_MS + 5_000}),
            ),
            message(
                "s3",
                Some("s2"),
                json!({"role": "bashExecution", "command": "sleep 99", "output": "",
                       "cancelled": true, "truncated": false, "timestamp": EPOCH_MS + 6_000}),
            ),
        ],
    );
    let events = fixture.events(&key);
    assert_eq!(
        ids(&events),
        [
            "k1",
            "b1",
            "x1",
            "s1/call",
            "s1/result",
            "s2/call",
            "s2/result",
            "s3/call",
            "s3/result"
        ]
    );
    assert_eq!(
        kinds(&events)[..3],
        ["compaction", "branch_summary", "system"]
    );
    assert_eq!(events[0].text.as_deref(), Some("Earlier work, compacted."));
    assert_eq!(events[1].text.as_deref(), Some("The other branch tried A."));
    assert_eq!(
        (events[2].text.as_deref(), events[2].detail.as_deref()),
        (Some("todo"), Some("3 items left"))
    );
    let (call, result) = (&events[3], &events[4]);
    assert_eq!(
        (
            call.kind.as_str(),
            call.role.as_deref(),
            call.call_id.as_deref(),
            call.status.as_deref()
        ),
        (
            "tool_call",
            Some("bash"),
            Some("bash:s1"),
            Some("completed")
        )
    );
    assert!(call.detail.as_deref().unwrap().contains("ls notes"));
    assert_eq!(
        (
            result.kind.as_str(),
            result.call_id.as_deref(),
            result.result.as_deref()
        ),
        ("tool_result", Some("bash:s1"), Some("a.md\nb.md"))
    );
    assert_eq!(events[5].status.as_deref(), Some("failed"));
    assert_eq!(events[6].result.as_deref(), Some("\n[输出已截断]"));
    assert_eq!(events[7].status.as_deref(), Some("cancelled"));
    assert_eq!(events[8].result, None);
    // Nothing here is a conversation yet.
    assert_eq!(fixture.summary(&key).message_count, 0);
    assert_eq!(fixture.summary(&key).title, "mixed");
}

#[test]
fn tool_calls_end_in_a_terminal_state_once_their_round_is_over() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "tools",
        &[
            header("tools"),
            user("u1", None, "change two files"),
            assistant(
                "a1",
                Some("u1"),
                json!([
                    tool_call("c1", "edit", json!({"path": "a.rs"})),
                    tool_call("c2", "write", json!({"path": "b.rs"})),
                    tool_call("c3", "bash", json!({"command": "make"})),
                ]),
                "toolUse",
            ),
            message(
                "r1",
                Some("a1"),
                json!({"role": "toolResult", "toolCallId": "c1", "toolName": "edit",
                       "content": [{"type": "text", "text": "edited"}, {"type": "image", "data": "AAAA", "mimeType": "image/png"}],
                       "details": {"diff": "-old\n+new"}, "isError": false}),
            ),
            tool_result("r2", "r1", "c2", "write", "permission denied", true),
            // The user interrupted before `c3` produced a result.
            user("u2", Some("r2"), "stop, try something else"),
            assistant(
                "a2",
                Some("u2"),
                json!([
                    {"type": "text", "text": "Trying"},
                    tool_call("c4", "bash", json!({"command": "make"})),
                ]),
                "aborted",
            ),
            user("u3", Some("a2"), "go on"),
            assistant(
                "a3",
                Some("u3"),
                json!([tool_call("c5", "read", json!({"path": "c.rs"}))]),
                "toolUse",
            ),
        ],
    );
    let events = fixture.events(&key);
    let status = |id: &str| {
        events
            .iter()
            .find(|event| event.id == id)
            .unwrap()
            .status
            .as_deref()
    };
    assert_eq!(status("a1/0"), Some("completed"));
    assert_eq!(status("a1/1"), Some("failed"));
    assert_eq!(
        status("a1/2"),
        Some("cancelled"),
        "no result before the next turn"
    );
    assert_eq!(
        status("a2/1"),
        Some("cancelled"),
        "an aborted reply never ran its call"
    );
    assert_eq!(
        status("a3/0"),
        Some("running"),
        "the last round is still open"
    );
    assert!(
        !kinds(&events).contains(&"failure"),
        "an abort is not a failure"
    );
    let edited = events.iter().find(|event| event.id == "r1").unwrap();
    assert_eq!(
        edited.result.as_deref(),
        Some("edited\n[图片]\n\n-old\n+new")
    );
    assert_eq!(
        events
            .iter()
            .find(|event| event.id == "r2")
            .unwrap()
            .status
            .as_deref(),
        Some("failed")
    );

    let state = branch_state(&fixture.paths, &key).unwrap();
    assert_eq!(state.pending_tools, 1);
    assert_eq!(state.record_count, 8);
    assert_eq!(state.leaf_id.as_deref(), Some("a3"));
    assert_eq!(state.last_assistant_text, None);
    assert_eq!(
        (state.session_id.as_str(), state.cwd.as_str(), state.version),
        ("tools", CWD, 3)
    );
    assert_eq!(
        state.identity,
        crate::native_probe::file_identity(&fixture.path(&key)).unwrap()
    );
    let shape: Vec<_> = state
        .entries
        .iter()
        .map(|entry| {
            (
                entry.seq,
                entry.id.as_str(),
                entry.role,
                entry.stop_reason,
                entry.has_text,
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            (1, "u1", Some(Role::User), None, true),
            (
                2,
                "a1",
                Some(Role::Assistant),
                Some(StopReason::ToolUse),
                false
            ),
            (3, "r1", Some(Role::ToolResult), None, false),
            (4, "r2", Some(Role::ToolResult), None, false),
            (5, "u2", Some(Role::User), None, true),
            (
                6,
                "a2",
                Some(Role::Assistant),
                Some(StopReason::Aborted),
                true
            ),
            (7, "u3", Some(Role::User), None, true),
            (
                8,
                "a3",
                Some(Role::Assistant),
                Some(StopReason::ToolUse),
                false
            ),
        ]
    );
    assert_eq!(state.entries[0].timestamp_ms, Some(EPOCH_MS + 1_000));

    // An open tail is running only while a Pi process holds the session.
    assert_eq!(fixture.summary(&key).status, "idle");
    test_processes(Some(vec![pi_process(0)]));
    assert_eq!(fixture.summary(&key).status, "running");
}

#[test]
fn user_images_are_attachments_and_other_images_are_placeholders() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fixture = Fixture::new();
    let gif = [b"GIF89a".as_slice(), &[0; 7], &[0x3b]].concat();
    let key = fixture.session(
        "images",
        &[
            header("images"),
            message(
                "u1",
                None,
                json!({"role": "user", "timestamp": EPOCH_MS + 1_000, "content": [
                    {"type": "text", "text": "what is this?"},
                    {"type": "image", "data": STANDARD.encode(&gif), "mimeType": "image/gif"},
                ]}),
            ),
            assistant(
                "a1",
                Some("u1"),
                json!([{"type": "image", "data": "AAAA", "mimeType": "image/png"}, {"type": "text", "text": "A dot."}]),
                "stop",
            ),
        ],
    );
    let events = fixture.events(&key);
    assert_eq!(ids(&events), ["u1", "a1/0", "a1/1"]);
    assert_eq!(events[1].text.as_deref(), Some("[图片]"));
    let user = events[0].user_message.as_ref().unwrap();
    assert_eq!(user.text, "what is this?");
    assert_eq!(user.attachments.len(), 1);
    assert_eq!(user.attachments[0].kind, "image");
    let request = |message_id: &str| crate::user_message::SessionAttachmentRequest {
        root_thread_id: None,
        provider: crate::services::sessions::SessionProvider::Pi,
        session_key: key.clone(),
        message_id: message_id.into(),
        attachment_id: user.attachments[0].id.clone(),
    };
    let image = read_attachment(&fixture.paths, &request("u1")).unwrap();
    assert_eq!(image.mime_type, "image/gif");
    assert_eq!(STANDARD.decode(image.base64).unwrap(), gif);
    assert!(read_attachment(&fixture.paths, &request("a1/0")).is_err());
    assert_eq!(fixture.summary(&key).title, "what is this?");
}

#[test]
fn detail_pages_walk_back_through_the_whole_history() {
    let fixture = Fixture::new();
    let mut lines = vec![header("paged")];
    let mut parent: Option<String> = None;
    for turn in 1..=12 {
        let (question, answer) = (format!("u{turn}"), format!("a{turn}"));
        lines.push(user(
            &question,
            parent.as_deref(),
            &format!("question {turn}"),
        ));
        lines.push(assistant(
            &answer,
            Some(&question),
            text(&format!("answer {turn}")),
            "stop",
        ));
        parent = Some(answer);
    }
    let key = fixture.session("paged", &lines);
    let page = |before: Option<String>| {
        session_detail(
            &fixture.paths,
            &ProviderDetailRequest {
                session_key: key.clone(),
                agent_id: None,
                limit: Some(10),
                before,
            },
        )
    };
    let newest = page(None).unwrap();
    assert_eq!(newest.total_events, 24);
    assert_eq!(newest.events.len(), 10);
    assert_eq!(newest.events.last().unwrap().id, "a12/0");
    assert!(newest.has_more);
    assert_eq!(newest.timeline.as_ref().unwrap().len(), 12);
    assert_eq!(newest.summary.session_key, key);
    assert!(newest.summary.storage_size.is_some());
    let history = newest.history.as_ref().unwrap();
    assert!(history.epoch.starts_with(&format!("{key}#")));

    let middle = page(newest.before_cursor.clone()).unwrap();
    assert_eq!(middle.events.len(), 10);
    assert_eq!(middle.events.last().unwrap().id, "a7/0");
    assert!(middle.has_more && middle.timeline.is_none());
    assert_eq!(middle.history.as_ref().unwrap().revision, history.revision);

    let oldest = page(middle.before_cursor.clone()).unwrap();
    assert_eq!(ids(&oldest.events), ["u1", "a1/0", "u2", "a2/0"]);
    assert!(!oldest.has_more && oldest.before_cursor.is_none());

    // A cursor still resolves after the snapshot left the cache.
    HISTORY_CACHE.evict_idle(std::time::Duration::ZERO);
    assert_eq!(
        ids(&page(newest.before_cursor.clone()).unwrap().events),
        ids(&middle.events)
    );
    let error = page(Some("gone".into())).unwrap_err();
    assert!(error.to_string().contains("历史位置已变化"));
    let agent = ProviderDetailRequest {
        session_key: key.clone(),
        agent_id: Some("child".into()),
        limit: None,
        before: None,
    };
    assert!(session_detail(&fixture.paths, &agent).is_err());
}

#[test]
fn a_user_message_holding_only_context_stays_readable_without_a_timeline_mark() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "context",
        &[
            header("context"),
            user(
                "u1",
                None,
                "<system-reminder>\nKeep the example tidy.\n</system-reminder>",
            ),
            assistant("a1", Some("u1"), text("noted"), "stop"),
            user("u2", Some("a1"), "question"),
        ],
    );
    let events = fixture.events(&key);
    assert_eq!(ids(&events), ["u1", "a1/0", "u2"]);
    let context = events[0].user_message.as_ref().unwrap();
    assert!(context.text.trim().is_empty());
    assert_eq!(context.context_blocks.len(), 1);
    let detail = session_detail(
        &fixture.paths,
        &ProviderDetailRequest {
            session_key: key,
            ..Default::default()
        },
    )
    .unwrap();
    let marks: Vec<_> = detail
        .timeline
        .unwrap()
        .iter()
        .map(|entry| entry.id.clone())
        .collect();
    assert_eq!(marks, ["u2"]);
}

#[test]
fn history_epoch_holds_while_the_branch_grows_and_changes_when_it_forks() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "forked",
        &[
            header("forked"),
            user("u1", None, "first"),
            assistant("a1", Some("u1"), text("one"), "stop"),
            user("u2", Some("a1"), "second"),
            assistant("a2", Some("u2"), text("two"), "stop"),
        ],
    );
    let epoch = || {
        session_detail(
            &fixture.paths,
            &ProviderDetailRequest {
                session_key: key.clone(),
                limit: Some(50),
                ..Default::default()
            },
        )
        .unwrap()
        .history
        .unwrap()
        .epoch
    };
    let straight = epoch();
    // Growing at the leaf keeps what the reader holds valid.
    fixture.append(&key, &format!("{}\n", user("u3", Some("a2"), "third")));
    assert_eq!(epoch(), straight);
    // Pi continues from `a1`: `u2` and later leave the active branch, with the
    // same number of events or more, so the reader must start over.
    fixture.append(
        &key,
        &format!(
            "{}\n{}\n{}\n",
            user("b2", Some("a1"), "second, again"),
            assistant("c2", Some("b2"), text("two, again"), "stop"),
            user("b3", Some("c2"), "third, again"),
        ),
    );
    let forked = epoch();
    assert_ne!(forked, straight);
    assert_eq!(
        ids(&fixture.events(&key)),
        ["u1", "a1/0", "b2", "c2/0", "b3"],
        "as many events as before, none of them from the old branch"
    );
    fixture.append(
        &key,
        &format!("{}\n", assistant("c3", Some("b3"), text("three"), "stop")),
    );
    assert_eq!(epoch(), forked, "the new branch grows in place");
    // Back to the first branch.
    fixture.append(
        &key,
        &format!(
            "{}\n",
            assistant("a3", Some("u3"), text("three, first"), "stop")
        ),
    );
    assert_ne!(epoch(), forked);
}

#[test]
fn title_uses_the_latest_name_and_falls_back_when_it_is_cleared() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "named",
        &[
            header("named"),
            user("u1", None, "  the   first\nquestion  "),
            entry(
                "session_info",
                "n1",
                Some("u1"),
                json!({"name": "First name"}),
            ),
            assistant("a1", Some("n1"), text("answer"), "stop"),
            entry(
                "session_info",
                "n2",
                Some("a1"),
                json!({"name": "  Second name  "}),
            ),
        ],
    );
    assert_eq!(fixture.summary(&key).title, "Second name");
    // An empty name clears it, as `/name` with nothing does in Pi.
    fixture.append(
        &key,
        &format!(
            "{}\n",
            entry("session_info", "n3", Some("n2"), json!({"name": "  "}))
        ),
    );
    let cleared = fixture.summary(&key);
    assert_eq!(cleared.title, "the first question");
    // Naming is not activity: the order of the list does not move.
    assert_eq!(
        cleared.updated_at.as_deref(),
        Some("2026-01-01T00:00:02+00:00")
    );

    // The name is file-wide, even when it sits on an abandoned fork.
    fixture.append(
        &key,
        &format!(
            "{}\n{}\n",
            entry(
                "session_info",
                "n4",
                Some("u1"),
                json!({"name": "Fork name"})
            ),
            assistant("a9", Some("a1"), text("other fork"), "stop")
        ),
    );
    assert_eq!(fixture.summary(&key).title, "Fork name");

    let blank = fixture.session(
        "blank",
        &[
            header("blank-id"),
            entry("model_change", "m1", None, json!({})),
        ],
    );
    assert_eq!(fixture.summary(&blank).title, "blank-id");
}

#[test]
fn list_orders_filters_and_limits_sessions_in_both_layouts() {
    let fixture = Fixture::new();
    let at = |ms: i64, text: &str| {
        message(
            "u1",
            None,
            json!({"role": "user", "content": text, "timestamp": ms}),
        )
    };
    let old = fixture.session(
        "old",
        &[header("old"), at(EPOCH_MS + 10_000, "alpha topic")],
    );
    let new = fixture.session("new", &[header("new"), at(EPOCH_MS + 90_000, "beta topic")]);
    // A flat custom session directory keeps files directly in the root.
    fs::write(
        fixture.paths.sessions.join("flat.jsonl"),
        format!(
            "{}\n{}\n",
            header("flat"),
            at(EPOCH_MS + 50_000, "gamma topic")
        ),
    )
    .unwrap();
    // None of these are sessions.
    fs::write(
        fixture.path(&format!("{PROJECT}/notes.jsonl")),
        "{\"type\":\"note\"}\n",
    )
    .unwrap();
    fs::write(fixture.path(&format!("{PROJECT}/empty.jsonl")), "").unwrap();
    fs::write(
        fixture.path(&format!("{PROJECT}/readme.txt")),
        header("txt").to_string(),
    )
    .unwrap();
    fs::create_dir_all(fixture.paths.sessions.join(PROJECT).join("nested")).unwrap();
    fs::write(
        fixture
            .paths
            .sessions
            .join(PROJECT)
            .join("nested/deep.jsonl"),
        format!("{}\n", header("deep")),
    )
    .unwrap();

    let keys = |items: &[ProviderSessionSummary]| -> Vec<String> {
        items.iter().map(|item| item.session_key.clone()).collect()
    };
    let all = fixture.list();
    assert_eq!(keys(&all), [new.clone(), "flat.jsonl".into(), old.clone()]);
    assert!(all.iter().all(|item| item.storage_size.is_some()));
    let request =
        |q: Option<&str>, archived: Option<bool>, limit: Option<usize>| ProviderListRequest {
            q: q.map(str::to_owned),
            archived,
            limit,
        };
    let list = |request: ProviderListRequest| list_sessions(&fixture.paths, &request).unwrap();
    assert_eq!(
        keys(&list(request(Some("GAMMA"), None, None))),
        ["flat.jsonl"]
    );
    assert_eq!(keys(&list(request(None, Some(false), Some(1)))), [new]);
    assert!(list(request(None, Some(true), None)).is_empty());
    assert!(
        list_sessions_without_storage(&fixture.paths, &ProviderListRequest::default())
            .unwrap()
            .iter()
            .all(|item| item.storage_size.is_none())
    );

    // No session directory yet is an empty list, not an error.
    let absent = PiPaths::at(fixture.agent.join("absent"));
    assert!(list_sessions(&absent, &ProviderListRequest::default())
        .unwrap()
        .is_empty());
    assert!(session_summary(&absent, &old).is_err());
    let relative = PiPaths::at("relative/agent");
    assert!(list_sessions(&relative, &ProviderListRequest::default()).is_err());
}

#[test]
fn links_and_escaping_keys_are_never_read_or_changed() {
    let fixture = Fixture::new();
    let real = fixture.session("real", &[header("real"), user("u1", None, "question")]);
    let outside = fixture.agent.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("secret.jsonl"),
        format!(
            "{}\n{}\n",
            header("secret"),
            user("u1", None, "outside text")
        ),
    )
    .unwrap();
    let file_link = format!("{PROJECT}/link.jsonl");
    std::os::unix::fs::symlink(outside.join("secret.jsonl"), fixture.path(&file_link)).unwrap();
    std::os::unix::fs::symlink(&outside, fixture.paths.sessions.join("--linked--")).unwrap();
    let directory_link = "--linked--/secret.jsonl";

    assert_eq!(
        fixture
            .list()
            .iter()
            .map(|item| item.session_key.as_str())
            .collect::<Vec<_>>(),
        [real.as_str()]
    );
    for key in [
        file_link.as_str(),
        directory_link,
        "../outside/secret.jsonl",
    ] {
        assert!(session_summary(&fixture.paths, key).is_err(), "{key}");
        assert!(load_all_events(&fixture.paths, key).is_err(), "{key}");
        assert!(branch_state(&fixture.paths, key).is_err(), "{key}");
        assert!(
            rename_session(&fixture.paths, key, "renamed").is_err(),
            "{key}"
        );
        assert!(execute_batch_item(&fixture.paths, key).is_err(), "{key}");
        assert!(
            preview_delete_batch(&fixture.paths, &[key.to_owned()])[0].is_err(),
            "{key}"
        );
        let cleanup = execute_empty_cleanup_batch(
            &fixture.paths,
            vec![EmptyCleanupRequest {
                key: key.to_owned(),
                confirmed: true,
                fingerprint: "fixture".into(),
            }],
        );
        assert!(cleanup[0].is_err(), "{key}");
    }
    assert_eq!(
        fs::read_to_string(outside.join("secret.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn unfinished_and_broken_lines_are_tolerated() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "tail",
        &[
            header("tail"),
            user("u1", None, "question"),
            assistant("a1", Some("u1"), text("answer"), "stop"),
        ],
    );
    // Pi is in the middle of appending the next entry.
    fixture.append(&key, "{\"type\":\"message\",\"id\":\"u2\",\"par");
    assert_eq!(ids(&fixture.events(&key)), ["u1", "a1/0"]);
    let summary = fixture.summary(&key);
    assert_eq!((summary.read_error, summary.read_warning), (None, None));
    assert!(!summary.can_rename && summary.can_delete);
    assert!(summary.rename_block_reason.unwrap().contains("尚未写完"));
    let before = fs::read(fixture.path(&key)).unwrap();
    assert!(rename_session(&fixture.paths, &key, "name").is_err());
    assert_eq!(fs::read(fixture.path(&key)).unwrap(), before);

    // Once the line is complete it is an entry like any other.
    fixture.append(
        &key,
        "entId\":\"a1\",\"message\":{\"role\":\"user\",\"content\":\"second\"}}\n",
    );
    assert_eq!(ids(&fixture.events(&key)), ["u1", "a1/0", "u2"]);
    assert!(fixture.summary(&key).can_rename);

    // A complete last line without its newline is read, but not appended to.
    let complete = fixture.session("complete", &[header("complete")]);
    fixture.append(&complete, &user("u1", None, "question").to_string());
    assert_eq!(ids(&fixture.events(&complete)), ["u1"]);
    assert!(!fixture.summary(&complete).can_rename);

    // Garbage between entries is skipped and reported.
    let broken = fixture.session("broken", &[header("broken"), user("u1", None, "question")]);
    fixture.append(
        &broken,
        &format!(
            "not json\n\n[1, 2\n{}\n",
            assistant("a1", Some("u1"), text("answer"), "stop")
        ),
    );
    assert_eq!(ids(&fixture.events(&broken)), ["u1", "a1/0"]);
    let summary = fixture.summary(&broken);
    assert!(summary.read_warning.unwrap().contains("2 行"));
    assert!(summary.can_rename);
    assert_eq!(
        branch_state(&fixture.paths, &broken).unwrap().record_count,
        2
    );

    // Unparsable lines before the header are skipped, as Pi does.
    let late = format!("{PROJECT}/late.jsonl");
    fs::write(
        fixture.path(&late),
        format!(
            "\nnot json\n{}\n{}\n",
            header("late"),
            user("u1", None, "question")
        ),
    )
    .unwrap();
    assert_eq!(fixture.summary(&late).id, "late");
}

#[test]
fn oversized_file_keeps_its_header_and_reports_a_read_error() {
    let fixture = Fixture::new();
    let key = fixture.session("huge", &[header("huge"), user("u1", None, "question")]);
    // Sparse: no real data is written.
    OpenOptions::new()
        .write(true)
        .open(fixture.path(&key))
        .unwrap()
        .set_len(MAX_SESSION_BYTES + 1)
        .unwrap();
    let summary = fixture.summary(&key);
    assert_eq!(summary.id, "huge");
    assert!(summary.read_error.unwrap().contains("512 MiB"));
    assert!(!summary.can_rename && summary.can_delete);
    assert!(fixture.events(&key).is_empty());
    assert!(rename_session(&fixture.paths, &key, "name").is_err());
    // Unreadable is not the same as empty.
    assert!(find_empty_inactive_sessions(&fixture.paths)
        .unwrap()
        .is_empty());
}

#[test]
fn rename_appends_the_entry_pi_itself_would_write() {
    let fixture = Fixture::new();
    let key = fixture.session(
        "rename",
        &[
            header("rename"),
            user("u1", None, "question"),
            assistant("a1", Some("u1"), text("answer"), "stop"),
        ],
    );
    let events_before = fixture.events(&key);
    let updated_before = fixture.summary(&key).updated_at;
    let renamed = rename_session(
        &fixture.paths,
        &key,
        "  Quarterly\r\n\r\nreport\u{7} draft \n",
    )
    .unwrap();
    assert_eq!(renamed.title, "Quarterly report draft");
    assert_eq!(
        renamed.updated_at, updated_before,
        "renaming does not reorder the list"
    );
    assert_eq!(fixture.events(&key), events_before);

    let raw = fs::read_to_string(fixture.path(&key)).unwrap();
    let last = raw.lines().last().unwrap();
    assert!(raw.ends_with('\n'));
    // Same key order and value shapes as `SessionManager.appendSessionInfo`.
    let prefix = "{\"type\":\"session_info\",\"id\":\"";
    assert!(last.starts_with(prefix), "{last}");
    let id = &last[prefix.len()..prefix.len() + 8];
    assert!(id
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    let rest = &last[prefix.len() + 8..];
    assert!(
        rest.starts_with("\",\"parentId\":\"a1\",\"timestamp\":\""),
        "{last}"
    );
    assert!(
        last.ends_with("\",\"name\":\"Quarterly report draft\"}"),
        "{last}"
    );
    let appended: Value = serde_json::from_str(last).unwrap();
    assert_eq!(appended.as_object().unwrap().len(), 5);
    let timestamp = appended["timestamp"].as_str().unwrap();
    assert_eq!(timestamp.len(), "2026-01-01T00:00:00.000Z".len());
    assert!(timestamp.ends_with('Z') && timestamp.parse::<jiff::Timestamp>().is_ok());

    // The new entry is the leaf now, so the next rename chains onto it.
    rename_session(&fixture.paths, &key, "Final").unwrap();
    let lines = fixture.lines(&key);
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[4]["parentId"], lines[3]["id"]);
    assert_ne!(lines[4]["id"], lines[3]["id"]);
    assert_eq!(fixture.summary(&key).title, "Final");
    assert_eq!(ids(&fixture.events(&key)), ids(&events_before));
    let state = branch_state(&fixture.paths, &key).unwrap();
    assert_eq!(state.entries.last().unwrap().kind, EntryKind::SessionInfo);
    assert_eq!(state.record_count, 4);

    for invalid in ["", " \r\n ", &"长".repeat(MAX_TITLE_CHARS + 1)] {
        assert!(rename_session(&fixture.paths, &key, invalid).is_err());
    }
    assert_eq!(fixture.lines(&key).len(), 5);

    // A session without entries gets a root-level name.
    let bare = fixture.session("bare", &[header("bare")]);
    rename_session(&fixture.paths, &bare, "Bare").unwrap();
    assert_eq!(fixture.lines(&bare)[1]["parentId"], Value::Null);
    assert_eq!(fixture.summary(&bare).title, "Bare");
}

#[test]
fn occupied_or_unconfirmed_sessions_cannot_be_renamed_or_deleted() {
    let fixture = Fixture::new();
    let lines = |id: &str| {
        vec![
            header(id),
            user("u1", None, "question"),
            assistant("a1", Some("u1"), text("answer"), "stop"),
        ]
    };
    let first = fixture.session("first", &lines("first"));
    let second = fixture.session("second", &lines("second"));
    let untouched = fs::read(fixture.path(&first)).unwrap();
    let blocked = |key: &str, word: &str| {
        let summary = fixture.summary(key);
        assert!(!summary.can_rename && !summary.can_delete, "{key}");
        assert!(summary.rename_block_reason.unwrap().contains(word), "{key}");
        assert!(summary.delete_block_reason.unwrap().contains(word), "{key}");
        let rename = rename_session(&fixture.paths, key, "renamed").unwrap_err();
        assert!(rename.to_string().contains(word), "{rename}");
        let preview = preview_delete_batch(&fixture.paths, &[key.to_owned()]).remove(0);
        assert!(preview.unwrap_err().to_string().contains(word));
        let delete = execute_batch_item(&fixture.paths, key).unwrap_err();
        assert!(delete.to_string().contains(word), "{delete}");
    };

    // A process that started after both files were last written resumed one
    // of them and has not appended yet: neither can be ruled out.
    test_processes(Some(vec![pi_process(now_ms() + 60_000)]));
    blocked(&first, "未登记的 Pi 进程");
    blocked(&second, "未登记的 Pi 进程");
    let activities = session_activities(&fixture.paths, true).unwrap();
    assert_eq!(activities.len(), 2);
    assert!(activities.values().all(|activity| {
        activity.occupancy == Occupancy::Unknown
            && activity.reason == Some(OccupancyReason::UnregisteredProcess)
    }));

    // Without a process list nothing can be confirmed either.
    test_processes(None);
    blocked(&first, "进程列表不可用");

    // A process in another directory does not concern these sessions.
    let mut elsewhere = pi_process(0);
    elsewhere.cwd = Some(PathBuf::from("/Users/example/other"));
    test_processes(Some(vec![elsewhere]));
    assert!(fixture.summary(&first).can_rename && fixture.summary(&first).can_delete);

    // The extension registered the process on the first session: that one is
    // open with the registered state, and its neighbour is free again.
    let started = now_ms();
    let status = |state: &str, prompt: Value| {
        fs::create_dir_all(&fixture.paths.status_dir).unwrap();
        fs::write(
            fixture.paths.status_dir.join("4242.json"),
            json!({"v": 1, "pid": 4242, "startedAtMs": started + 400, "sessionId": "first",
                   "sessionFile": fixture.path(&first), "cwd": CWD, "state": state,
                   "settled": null, "prompt": prompt, "updatedAtMs": started + 900})
            .to_string(),
        )
        .unwrap();
    };
    status("running", Value::Null);
    test_processes(Some(vec![pi_process(started)]));
    blocked(&first, "正在 Pi 中打开");
    assert_eq!(fixture.summary(&first).status, "running");
    assert!(fixture.summary(&second).can_rename && fixture.summary(&second).can_delete);
    let activities = session_activities(&fixture.paths, false).unwrap();
    assert_eq!(activities[&first].reason, Some(OccupancyReason::Registered));
    assert!(activities[&first]
        .registration
        .as_ref()
        .unwrap()
        .is_running());
    assert_eq!(activities[&second].occupancy, Occupancy::Inactive);
    status(
        "running",
        json!({"id": "p1", "kind": "confirm", "title": "Allow?", "startedAtMs": started + 800}),
    );
    assert_eq!(fixture.summary(&first).status, "waiting");
    status("idle", Value::Null);
    assert_eq!(fixture.summary(&first).status, "idle");
    blocked(&first, "正在 Pi 中打开");
    assert_eq!(fs::read(fixture.path(&first)).unwrap(), untouched);

    // The preview is not a licence: the process appears before execution.
    test_processes(Some(Vec::new()));
    let preview = preview_delete_batch(&fixture.paths, &[first.clone(), second.clone()]);
    let item = preview[0].as_ref().unwrap();
    assert!(item.allowed && item.fingerprint.is_some());
    assert_eq!(
        (item.id.as_str(), item.title.as_str(), item.bytes),
        ("first", "question", untouched.len() as u64)
    );
    assert_eq!(
        item.paths,
        [fixture.paths.sessions.canonicalize().unwrap().join(&first)]
    );
    test_processes(Some(vec![pi_process(0)]));
    // The only process of the directory wrote nothing since it started, so
    // it could hold either file.
    assert!(execute_batch_item(&fixture.paths, &first).is_err());
    assert!(fixture.path(&first).exists());

    // Once Pi has exited the same request goes through.
    test_processes(Some(Vec::new()));
    let deleted = execute_batch_item(&fixture.paths, &first).unwrap();
    assert_eq!(
        (
            deleted.status.as_str(),
            deleted.deleted_ids.as_slice(),
            deleted.residuals.len()
        ),
        ("succeeded", [first.clone()].as_slice(), 0)
    );
    assert!(!fixture.path(&first).exists());
    assert!(
        fixture.path(&second).exists(),
        "the directory still has a session"
    );
    // Deleting a file that is already gone completes, as for other providers.
    let again = execute_batch_item(&fixture.paths, &first).unwrap();
    assert_eq!(
        (again.status.as_str(), again.deleted_ids.as_slice()),
        ("succeeded", [first.clone()].as_slice())
    );
    // A batch judges its items against one catalog and still deletes each.
    let mut batch = DeleteBatch::new(&fixture.paths);
    assert_eq!(batch.delete(&second).unwrap().status, "succeeded");
    assert_eq!(batch.delete(&first).unwrap().status, "succeeded");
    assert!(
        !fixture.paths.sessions.join(PROJECT).exists(),
        "empty project directory is removed"
    );
    assert!(fixture.paths.sessions.exists());
}

#[test]
fn sole_writer_inference_opens_one_session_and_keeps_its_neighbours_unknown() {
    let fixture = Fixture::new();
    let lines = |id: &str| vec![header(id), user("u1", None, "question")];
    let written = fixture.session("written", &lines("written"));
    let older = fixture.session("older", &lines("older"));
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
    File::options()
        .write(true)
        .open(fixture.path(&older))
        .unwrap()
        .set_modified(past)
        .unwrap();
    // Started between the two writes: only `written` can be its session.
    test_processes(Some(vec![pi_process(now_ms() - 1_800_000)]));
    let open = fixture.summary(&written);
    assert!(!open.can_delete && open.delete_block_reason.unwrap().contains("正在 Pi 中打开"));
    assert_eq!(
        open.status, "running",
        "an unanswered question in an open session"
    );
    // The same process could have resumed `older` without writing to it.
    let neighbour = fixture.summary(&older);
    assert!(!neighbour.can_delete && !neighbour.can_rename);
    assert!(neighbour
        .delete_block_reason
        .unwrap()
        .contains("未登记的 Pi 进程"));
    assert_eq!(neighbour.status, "idle");
    let activities = session_activities(&fixture.paths, true).unwrap();
    assert_eq!(
        activities[&written].reason,
        Some(OccupancyReason::SoleWriter)
    );
    assert_eq!(
        activities[&older].reason,
        Some(OccupancyReason::UnregisteredProcess)
    );
    // Once the process exits, both are free again.
    test_processes(Some(Vec::new()));
    assert!(fixture.summary(&older).can_delete);
}

#[test]
fn empty_sessions_are_found_and_cleaned_only_while_unoccupied_and_unchanged() {
    let fixture = Fixture::new();
    let empty = fixture.session(
        "empty",
        &[
            header("empty"),
            entry(
                "model_change",
                "m1",
                None,
                json!({"provider": "fixture", "modelId": "fixture-model"}),
            ),
            entry(
                "thinking_level_change",
                "t1",
                Some("m1"),
                json!({"thinkingLevel": "off"}),
            ),
        ],
    );
    let header_only = fixture.session("header-only", &[header("header-only")]);
    let talked = fixture.session("talked", &[header("talked"), user("u1", None, "question")]);
    // The conversation sits on an abandoned fork: the file is still not empty.
    let forked = fixture.session(
        "forked",
        &[
            header("forked"),
            user("u1", None, "question"),
            entry("model_change", "m1", None, json!({})),
        ],
    );
    // A message cut off mid-write, or a line that cannot be parsed, may be
    // the very content that makes the session worth keeping.
    let cut = fixture.session("cut", &[header("cut")]);
    fixture.append(
        &cut,
        r#"{"type":"message","id":"u1","parentId":null,"message":{"role":"user""#,
    );
    let corrupt = fixture.session("corrupt", &[header("corrupt")]);
    fixture.append(&corrupt, "{\"type\":\"message\",\"id\":\n");
    let found = || {
        let mut found = find_empty_inactive_sessions(&fixture.paths).unwrap();
        found.sort_by(|a, b| a.0.session_key.cmp(&b.0.session_key));
        found
    };
    let candidates = found();
    assert_eq!(
        candidates
            .iter()
            .map(|(summary, _, _)| summary.session_key.as_str())
            .collect::<Vec<_>>(),
        [empty.as_str(), header_only.as_str()]
    );
    let (summary, fingerprint, bytes) = &candidates[0];
    assert_eq!(summary.message_count, 0);
    assert_eq!(*bytes, fs::metadata(fixture.path(&empty)).unwrap().len());
    assert_eq!(empty_cleanup_block_reason(&fixture.paths, &empty), None);
    let request = |key: &str, fingerprint: &str, confirmed: bool| EmptyCleanupRequest {
        key: key.to_owned(),
        confirmed,
        fingerprint: fingerprint.to_owned(),
    };
    let run = |request: EmptyCleanupRequest| {
        execute_empty_cleanup_batch(&fixture.paths, vec![request]).remove(0)
    };
    let refused = |request: EmptyCleanupRequest, word: &str| {
        let error = run(request).err().expect("cleanup must be refused");
        assert!(format!("{error:#}").contains(word), "{error:#}");
    };

    refused(request(&empty, fingerprint, false), "确认");
    refused(request(&empty, "  ", true), "缺少预览指纹");
    refused(request(&empty, "stale", true), "已变化");
    refused(request(&talked, fingerprint, true), "已有对话内容");
    refused(request(&forked, fingerprint, true), "已有对话内容");
    refused(
        request("../escape.jsonl", fingerprint, true),
        "无效的 Pi 会话定位键",
    );
    refused(
        request(&format!("{PROJECT}/missing.jsonl"), fingerprint, true),
        "已不存在",
    );

    // A Pi process that may have resumed the file blocks the cleanup, and the
    // file leaves the candidate list for as long as it runs.
    test_processes(Some(vec![pi_process(now_ms() + 60_000)]));
    assert!(found().is_empty());
    assert!(empty_cleanup_block_reason(&fixture.paths, &empty)
        .unwrap()
        .contains("清理"));
    refused(request(&empty, fingerprint, true), "未登记的 Pi 进程");
    test_processes(Some(Vec::new()));

    // The first message arrived after the preview.
    let (_, stale, _) = &candidates[1];
    fixture.append(&header_only, &format!("{}\n", user("u1", None, "question")));
    refused(request(&header_only, stale, true), "已有对话内容");

    let cleaned = run(request(&empty, fingerprint, true)).unwrap();
    assert!(cleaned.deleted && cleaned.residuals.is_empty());
    assert_eq!(cleaned.bytes, *bytes);
    assert!(!fixture.path(&empty).exists());
    assert!(fixture.path(&talked).exists() && fixture.path(&forked).exists());
    assert!(found().is_empty());
}
