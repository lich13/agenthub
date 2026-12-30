use super::{background_work, unfinished_turn_ended_ms, CodexPaths};
use crate::native_probe::BackgroundWork;
use serde_json::{json, Value};
use std::{fs, io::Write, path::PathBuf};

const THREAD: &str = "11111111-1111-4111-8111-111111111111";

struct Fixture {
    paths: CodexPaths,
    rollout: PathBuf,
    lock: fs::File,
}

impl Fixture {
    /// A thread open in a terminal: its process holds the writer lock.
    fn new() -> Self {
        let home =
            std::env::temp_dir().join(format!("agenthub-background-{}", uuid::Uuid::new_v4()));
        let paths = CodexPaths::new(&home);
        fs::create_dir_all(paths.sessions_dir()).unwrap();
        fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
        let rollout = paths.sessions_dir().join("rollout.jsonl");
        let conn = rusqlite::Connection::open(paths.state_db()).unwrap();
        conn.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, source TEXT, archived_at INTEGER, rollout_path TEXT);").unwrap();
        conn.execute(
            "INSERT INTO threads VALUES (?1,'Fixture','cli',NULL,?2)",
            [THREAD, rollout.to_str().unwrap()],
        )
        .unwrap();
        let lock =
            fs::File::create(home.join(format!("thread-writer-locks/{THREAD}.lock"))).unwrap();
        lock.try_lock().unwrap();
        let fixture = Self {
            paths,
            rollout,
            lock,
        };
        fixture.append(json!({"type":"session_meta","payload":{"id":THREAD}}));
        fixture
    }

    fn lock_path(&self) -> PathBuf {
        self.paths
            .home
            .join(format!("thread-writer-locks/{THREAD}.lock"))
    }

    fn append(&self, record: Value) {
        self.append_raw(&format!("{record}\n"));
    }

    fn append_raw(&self, text: &str) {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.rollout)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    fn start(&self, turn: &str) {
        self.append(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}));
    }

    fn ask(&self, text: &str) {
        self.append(json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}));
    }

    fn sessions(&self, sessions: Value) {
        self.append(world_state(sessions));
    }

    fn answer(&self, turn: &str) {
        self.append(json!({"timestamp":"2026-01-01T00:00:10Z","type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"started."}],"internal_chat_message_metadata_passthrough":{"turn_id":turn}}}));
    }

    fn complete(&self, turn: &str) {
        self.append(json!({"timestamp":"2026-01-01T00:00:11Z","type":"event_msg","payload":{"type":"task_complete","turn_id":turn,"last_agent_message":"started."}}));
    }

    fn work(&self, turn: &str) -> anyhow::Result<BackgroundWork> {
        background_work(&self.paths, THREAD, Some(turn))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.paths.home);
    }
}

fn world_state(sessions: Value) -> Value {
    json!({"timestamp":"2026-01-01T00:00:05Z","type":"world_state","payload":{"full":false,"state":{"command_sessions":{"sessions":sessions}}}})
}

fn running(id: &str) -> Value {
    json!({ id: {"session_id":id.parse::<u64>().unwrap(),"status":"Running","in_use":false} })
}

/// The record a finished command leaves under the turn that started it.
fn command_ended(turn: &str, id: &str, at_ms: i64) -> Value {
    json!({"timestamp":"2026-01-01T00:01:00Z","type":"event_msg","payload":{"type":"item_completed","turn_id":turn,"item":{"type":"CommandExecution","process_id":id,"status":"completed","exit_code":0},"completed_at_ms":at_ms}})
}

const ANSWERED_MS: i64 = 1_767_225_610_000;
const COMPLETED_MS: i64 = ANSWERED_MS + 1_000;

#[test]
fn a_completed_turn_waits_for_its_commands_until_they_end_or_another_turn_starts() {
    let fixture = Fixture::new();
    fixture.start("turn-1");
    fixture.sessions(running("96356"));
    fixture.answer("turn-1");
    // The Stop hook runs before the turn records its own end.
    let ended = || unfinished_turn_ended_ms(&fixture.paths, THREAD, Some("turn-1")).unwrap();
    assert_eq!(ended(), Some(ANSWERED_MS));
    fixture.complete("turn-1");
    assert_eq!(ended(), Some(COMPLETED_MS));
    assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Running);

    // An idle thread only records the command itself, under the turn that is already over.
    fixture.append(command_ended("turn-1", "96356", COMPLETED_MS + 45_000));
    assert_eq!(
        fixture.work("turn-1").unwrap(),
        BackgroundWork::Finished {
            at_ms: COMPLETED_MS + 45_000
        }
    );
    assert_eq!(ended(), None);

    fixture.start("turn-2");
    fixture.sessions(json!({"96356":{"status":"Exited"}}));
    assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Superseded);
    assert_eq!(
        unfinished_turn_ended_ms(&fixture.paths, THREAD, Some("turn-2")).unwrap(),
        None
    );
}

#[test]
fn a_completion_waits_only_for_commands_started_since_the_user_last_spoke() {
    let fixture = Fixture::new();
    let ended = |turn: &str| unfinished_turn_ended_ms(&fixture.paths, THREAD, Some(turn)).unwrap();
    fixture.start("turn-1");
    fixture.ask("开着服务");
    fixture.sessions(running("10"));
    fixture.complete("turn-1");
    assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Running);

    // Only the start of the next turn lists a command its predecessor left unrecorded.
    fixture.start("turn-2");
    fixture.sessions(running("11"));
    fixture.ask("改一处文案");
    fixture.complete("turn-2");
    assert_eq!(ended("turn-2"), None);
    assert_eq!(
        fixture.work("turn-2").unwrap(),
        BackgroundWork::Finished {
            at_ms: COMPLETED_MS
        }
    );

    // Compaction lists every command again without starting any, also from a cached scan.
    fixture.start("turn-3");
    fixture.ask("跑一遍测试");
    fixture.sessions(running("20"));
    let mut every = running("10");
    for id in ["11", "20"] {
        every[id] = running(id)[id].clone();
    }
    fixture.append(json!({"type":"world_state","payload":{"full":true,"state":{"command_sessions":{"sessions":every}}}}));
    fixture.complete("turn-3");
    assert_eq!(ended("turn-3"), Some(COMPLETED_MS));
    fixture.append(command_ended("turn-1", "10", COMPLETED_MS + 5_000));
    assert_eq!(fixture.work("turn-3").unwrap(), BackgroundWork::Running);
    fixture.append(command_ended("turn-3", "20", COMPLETED_MS + 9_000));
    // The service left over from the first turn neither holds the completion nor delays it.
    let finished = BackgroundWork::Finished {
        at_ms: COMPLETED_MS + 9_000,
    };
    assert_eq!(fixture.work("turn-3").unwrap(), finished);
    fixture.append(command_ended("turn-1", "11", COMPLETED_MS + 60_000));
    assert_eq!(fixture.work("turn-3").unwrap(), finished);
}

#[test]
fn an_automatic_continuation_keeps_waiting_for_what_the_user_started() {
    for prompt in [
        "<hook_prompt hook_run_id=\"run-1\">继续检查</hook_prompt>",
        "<subagent_notification>{\"status\":{\"completed\":\"done\"}}</subagent_notification>",
        "<heartbeat>\n  <automation_id>nightly</automation_id>\n</heartbeat>",
    ] {
        let fixture = Fixture::new();
        fixture.start("turn-1");
        fixture.ask("跑一遍测试");
        fixture.sessions(running("10"));
        fixture.complete("turn-1");
        fixture.start("turn-2");
        fixture.ask(prompt);
        fixture.complete("turn-2");
        assert_eq!(
            fixture.work("turn-2").unwrap(),
            BackgroundWork::Running,
            "{prompt}"
        );
    }
}

#[test]
fn a_released_or_removed_writer_lock_means_the_commands_are_gone() {
    let fixture = Fixture::new();
    fixture.start("turn-1");
    fixture.sessions(running("67699"));
    fixture.complete("turn-1");
    assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Running);
    fixture.lock.unlock().unwrap();
    assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Exited);
    fs::remove_file(fixture.lock_path()).unwrap();
    assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Exited);
    assert!(!fixture.lock_path().exists());
    // A lock that cannot be examined proves nothing.
    fs::create_dir(fixture.lock_path()).unwrap();
    assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Unknown);
    assert!(
        unfinished_turn_ended_ms(&fixture.paths, THREAD, Some("turn-1"))
            .unwrap()
            .is_some(),
        "the commands were last seen running, so the completion waits"
    );
}

#[test]
fn aborted_and_continued_turns_supersede_their_completion() {
    for record in [
        json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn-1"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"继续"}]}}),
    ] {
        let fixture = Fixture::new();
        fixture.start("turn-1");
        fixture.sessions(running("1"));
        fixture.complete("turn-1");
        fixture.append(record);
        assert_eq!(fixture.work("turn-1").unwrap(), BackgroundWork::Superseded);
    }
}

#[test]
fn unreadable_or_foreign_records_never_answer() {
    for damage in [
        "{\"type\":".to_owned(),
        "{\"type\":\n".to_owned(),
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":"other"}})
        ),
    ] {
        let fixture = Fixture::new();
        fixture.start("turn-1");
        fixture.sessions(running("1"));
        fixture.complete("turn-1");
        fixture.append_raw(&damage);
        assert!(fixture.work("turn-1").is_err(), "{damage}");
    }
    let fixture = Fixture::new();
    fixture.start("turn-1");
    assert!(background_work(&fixture.paths, THREAD, None).is_err());
    assert!(background_work(&fixture.paths, "unknown", Some("turn-1")).is_err());
    fs::remove_file(&fixture.rollout).unwrap();
    assert!(fixture.work("turn-1").is_err());
}
