//! Every history reader returns the latest tools and messages, pages back to the
//! start without gaps or repeats, and follows appended turns.

use agenthub_core::{
    claude::{claude_session_detail, ClaudeDetailRequest, ClaudePaths},
    codex::{thread_detail_page_from_summary, ThreadStatus, ThreadSummary},
    grok::{grok_session_page, GrokPaths},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const SESSION_ID: &str = "00000000-0000-4000-8000-000000000001";
const WORKSPACE: &str = "/workspace/reader-fixture";
const TIMESTAMP: &str = "2025-01-01T00:00:00Z";
const PAGE_LIMIT: usize = 160;
const TURNS: usize = 150;

struct Fixture(PathBuf);

impl Fixture {
    fn new(provider: &str) -> Self {
        let root = env::temp_dir().join(format!("agenthub-readers-{}", uuid::Uuid::new_v4()));
        let history = history_path(&root, provider);
        fs::create_dir_all(history.parent().unwrap()).unwrap();
        let mut rows = Vec::new();
        match provider {
            "codex" => {
                let header = json!({"type":"session_meta","timestamp":TIMESTAMP,
                    "payload":{"id":SESSION_ID,"cwd":WORKSPACE,"source":"cli"}});
                rows.extend(format!("{header}\n").into_bytes());
            }
            "grok" => {
                let summary = json!({"info":{"id":SESSION_ID,"cwd":WORKSPACE},
                    "generated_title":"Synthetic reader fixture","num_messages":0});
                fs::write(history.with_file_name("summary.json"), summary.to_string()).unwrap();
                fs::write(root.join("active_sessions.json"), "{}").unwrap();
            }
            _ => {}
        }
        rows.extend((0..TURNS).flat_map(|turn| turn_bytes(provider, turn, 1024)));
        fs::write(history, rows).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn history_path(root: &Path, provider: &str) -> PathBuf {
    match provider {
        "codex" => root.join("rollout.jsonl"),
        "claude" => root.join(format!("projects/workspace/{SESSION_ID}.jsonl")),
        "grok" => root.join(format!("sessions/workspace/{SESSION_ID}/updates.jsonl")),
        _ => panic!("unsupported synthetic provider"),
    }
}

fn turn_bytes(provider: &str, turn: usize, text_bytes: usize) -> Vec<u8> {
    let marker = format!("fixture-turn-{turn:08}");
    let text = format!(
        "{marker} {}",
        "synthetic example text. ".repeat(text_bytes / 24)
    );
    let call = format!("fixture-call-{turn:08}");
    let turn_id = format!("fixture-turn-id-{turn:08}");
    let rows = match provider {
        "codex" => vec![
            json!({"type":"event_msg","timestamp":TIMESTAMP,
                "payload":{"type":"task_started","turn_id":turn_id}}),
            json!({"type":"response_item","timestamp":TIMESTAMP,
                "payload":{"type":"message","role":"user","turn_id":turn_id,
                    "content":[{"type":"input_text","text":text}]}}),
            json!({"type":"response_item","timestamp":TIMESTAMP,
                "payload":{"type":"function_call","name":"fixture_tool","call_id":call,
                    "arguments":"{\"query\":\"example.invalid\"}","turn_id":turn_id}}),
            json!({"type":"response_item","timestamp":TIMESTAMP,
                "payload":{"type":"function_call_output","call_id":call,"output":text,
                    "turn_id":turn_id}}),
            json!({"type":"response_item","timestamp":TIMESTAMP,
                "payload":{"type":"message","role":"assistant","turn_id":turn_id,
                    "content":[{"type":"output_text","text":text}]}}),
            json!({"type":"event_msg","timestamp":TIMESTAMP,
                "payload":{"type":"task_complete","turn_id":turn_id}}),
        ],
        "claude" => {
            let ids: Vec<_> = (0..4).map(|n| format!("fixture-{turn:08}-{n}")).collect();
            let mut rows = vec![
                json!({"type":"user","message":{"role":"user","content":text}}),
                json!({"type":"assistant","message":{"role":"assistant","content":[
                    {"type":"tool_use","id":call,"name":"fixture_tool",
                        "input":{"query":"example.invalid"}}],"stop_reason":"tool_use"}}),
                json!({"type":"user","message":{"role":"user","content":[
                    {"type":"tool_result","tool_use_id":call,"content":text}]}}),
                json!({"type":"assistant","message":{"role":"assistant","content":[
                    {"type":"text","text":text}],"stop_reason":"end_turn"}}),
            ];
            for (index, row) in rows.iter_mut().enumerate() {
                row["uuid"] = json!(ids[index]);
                row["parentUuid"] = if index > 0 {
                    json!(ids[index - 1])
                } else if turn > 0 {
                    json!(format!("fixture-{:08}-3", turn - 1))
                } else {
                    Value::Null
                };
                row["sessionId"] = json!(SESSION_ID);
                row["cwd"] = json!(WORKSPACE);
                row["version"] = json!("2.1.284");
                row["timestamp"] = json!(TIMESTAMP);
            }
            rows
        }
        "grok" => vec![
            json!({"timestamp":TIMESTAMP,"method":"session/update","params":{"update":{
                "sessionUpdate":"user_message_chunk","messageId":turn_id,
                "updateId":format!("fixture-user-{turn:08}"),
                "content":{"type":"text","text":text}}}}),
            json!({"timestamp":TIMESTAMP,"method":"session/update","params":{"update":{
                "sessionUpdate":"tool_call","toolCallId":call,"title":"fixture_tool",
                "status":"in_progress"}}}),
            json!({"timestamp":TIMESTAMP,"method":"session/update","params":{"update":{
                "sessionUpdate":"tool_call_update","toolCallId":call,"status":"completed",
                "content":[{"type":"content","content":{"type":"text","text":text}}]}}}),
            json!({"timestamp":TIMESTAMP,"method":"session/update","params":{"update":{
                "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}}}),
        ],
        _ => panic!("unsupported synthetic provider"),
    };
    let mut bytes = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut bytes, &row).expect("serialize synthetic record");
        bytes.push(b'\n');
    }
    bytes
}

fn codex_summary(root: &Path) -> ThreadSummary {
    ThreadSummary {
        activity_updated_at: None,
        storage_size: None,
        id: SESSION_ID.into(),
        title: "Synthetic reader fixture".into(),
        status: ThreadStatus::Recent,
        updated_at: Some(TIMESTAMP.into()),
        archived_at: None,
        message_count: 0,
        latest_message: None,
        cwd: Some(WORKSPACE.into()),
        workspace_root: None,
        model: None,
        rollout_path: Some(history_path(root, "codex")),
        active_turn_id: None,
        active_job_id: None,
        pending_elicitation: None,
        last_event_kind: None,
    }
}

fn claude_request(before: Option<&str>) -> ClaudeDetailRequest {
    // The native fixture has a deterministic relative path and session identity.
    let key = hex::encode(Sha256::digest(format!(
        "workspace/{SESSION_ID}.jsonl\0{SESSION_ID}"
    )));
    ClaudeDetailRequest {
        agent_id: None,
        session_key: format!("claude:{key}"),
        limit: Some(PAGE_LIMIT),
        before: before.map(str::to_owned),
    }
}

/// One row as its kind, identity and text. Grok rows have no identity of their own.
type Row = (String, String, Option<String>);

struct Page {
    rows: Vec<Row>,
    total: usize,
    cursor: Option<String>,
}

fn read(root: &Path, provider: &str, before: Option<&str>) -> Page {
    match provider {
        "codex" => {
            let detail = thread_detail_page_from_summary(
                codex_summary(root),
                true,
                Some(PAGE_LIMIT),
                before,
                None,
            )
            .unwrap();
            Page {
                rows: detail
                    .blocks
                    .iter()
                    .map(|b| (b.role.clone(), b.id.clone(), b.text.clone()))
                    .collect(),
                total: detail.total_blocks,
                cursor: detail.before_cursor,
            }
        }
        "claude" => {
            let paths = ClaudePaths {
                config: root.into(),
                projects: root.join("projects"),
            };
            let detail = claude_session_detail(&paths, &claude_request(before)).unwrap();
            assert_eq!(detail.summary.read_error, None);
            assert_eq!(detail.summary.read_warning, None);
            Page {
                rows: detail
                    .events
                    .iter()
                    .map(|e| (e.kind.clone(), e.id.clone(), e.text.clone()))
                    .collect(),
                total: detail.total_events,
                cursor: detail.before_cursor,
            }
        }
        "grok" => {
            let detail = grok_session_page(
                &GrokPaths { home: root.into() },
                SESSION_ID,
                Some(WORKSPACE),
                Some(PAGE_LIMIT),
                before,
                None,
            )
            .unwrap();
            Page {
                rows: detail
                    .events
                    .iter()
                    .map(|e| (e.kind.clone(), format!("{:?}", e.as_ref()), e.text.clone()))
                    .collect(),
                total: detail.total_events,
                cursor: detail.before_cursor,
            }
        }
        _ => panic!("unsupported synthetic provider"),
    }
}

#[test]
fn readers_keep_latest_rows_page_without_gaps_and_follow_appends() {
    for provider in ["codex", "claude", "grok"] {
        let fixture = Fixture::new(provider);
        let first = read(&fixture.0, provider, None);
        assert_eq!(first.rows, read(&fixture.0, provider, None).rows);
        for kind in ["tool", "user", "a"] {
            assert!(
                first.rows.iter().any(|(row, ..)| row.starts_with(kind)),
                "{provider} {kind}"
            );
        }
        let shows = |page: &Page, turn: usize| {
            let marker = format!("fixture-turn-{turn:08}");
            page.rows
                .iter()
                .any(|(.., text)| text.as_deref().is_some_and(|text| text.contains(&marker)))
        };
        assert!(shows(&first, TURNS - 1), "{provider}");

        let total = first.total;
        let mut seen = HashSet::new();
        let mut page = first;
        loop {
            assert!(!page.rows.is_empty(), "{provider}");
            for (_, id, _) in &page.rows {
                assert!(seen.insert(id.clone()), "{provider} repeated a row");
            }
            let Some(cursor) = page.cursor else { break };
            page = read(&fixture.0, provider, Some(&cursor));
        }
        assert_eq!(seen.len(), total, "{provider}");
        assert!(shows(&page, 0), "{provider}");

        OpenOptions::new()
            .append(true)
            .open(history_path(&fixture.0, provider))
            .unwrap()
            .write_all(&turn_bytes(provider, TURNS, 1024))
            .unwrap();
        let appended = read(&fixture.0, provider, None);
        assert!(appended.total > total, "{provider}");
        assert!(shows(&appended, TURNS), "{provider}");
    }
}
