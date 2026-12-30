use super::*;
use serde_json::json;
use std::sync::Mutex;

static TEST_CACHE_LOCK: Mutex<()> = Mutex::new(());

fn lock_test_cache() -> std::sync::MutexGuard<'static, ()> {
    TEST_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn read(path: &Path, id: &str, key: &str) -> Result<Option<NativeStreamSnapshot>> {
    with_state(path, FILE_LIMIT, |state, identity| {
        state.snapshot(id, key, identity)
    })
}

fn state() -> State {
    let mut s = State::default();
    s.consume(
        format!(
            "{}",
            json!({"type":"session","version":4,"id":"fixture","isSeeded":false})
        )
        .as_bytes(),
    )
    .unwrap();
    s
}
fn event(s: &mut State, kind: &str, data: Value) {
    s.consume(json!({"type":kind,"seq":s.next_seq,"time":1_800_000_000_000_i64+s.next_seq as i64,"data":data}).to_string().as_bytes()).unwrap();
}
fn kinds(s: &State) -> Vec<String> {
    s.snapshot("fixture", "project/fixture", "source")
        .unwrap()
        .unwrap()
        .events
        .iter()
        .map(|e| e.kind.clone())
        .collect()
}
#[test]
fn completion_failure_cancel_and_resume_follow_main_turn_boundaries() {
    let mut s = state();
    event(&mut s, "turn/start", json!({"turn":1}));
    event(
        &mut s,
        "assistant/message",
        json!({"turn":1,"message":{"content":[{"type":"text","text":"Fixture answer"},{"type":"reasoning","text":"private"}]}}),
    );
    event(
        &mut s,
        "turn/end",
        json!({"turn":1,"reason":{"kind":"completed"}}),
    );
    assert_eq!(kinds(&s), ["completion"]);
    assert_eq!(s.events[0].body, "Fixture answer");
    event(&mut s, "turn/start", json!({"turn":2}));
    event(
        &mut s,
        "turn/end",
        json!({"turn":2,"reason":{"kind":"error"}}),
    );
    assert_eq!(kinds(&s), ["completion", "failure"]);
    event(&mut s, "turn/start", json!({"turn":3}));
    assert_eq!(kinds(&s), ["completion"]);
    event(
        &mut s,
        "turn/end",
        json!({"turn":3,"reason":{"kind":"aborted"}}),
    );
    assert_eq!(kinds(&s), ["completion"]);
}
#[test]
fn approvals_need_an_unanswered_native_request_and_clear_on_decision() {
    let mut s = state();
    event(&mut s, "turn/start", json!({"turn":1}));
    event(
        &mut s,
        "tool/call",
        json!({"turn":1,"callId":"tool","name":"shell","arguments":"{}"}),
    );
    assert!(kinds(&s).is_empty());
    event(
        &mut s,
        "approval/asked",
        json!({"id":"approval","toolName":"shell"}),
    );
    assert_eq!(kinds(&s), ["authorization"]);
    event(
        &mut s,
        "approval/decided",
        json!({"id":"approval","outcome":"allowed-once"}),
    );
    assert!(kinds(&s).is_empty());
}
#[test]
fn timed_question_survives_pending_results_turn_end_and_other_user_messages() {
    let mut s = state();
    event(
        &mut s,
        "request/header",
        json!({"header":{"tools":[{"name":"ask_user_question","parameters":{"properties":{"timeout":{}}}}]}}),
    );
    event(&mut s, "turn/start", json!({"turn":1}));
    event(
        &mut s,
        "tool/call",
        json!({"turn":1,"name":"ask_user_question","callId":"ask","arguments":"{\"questions\":[{\"question\":\"Continue?\"}]}"}),
    );
    let original = s.pending["question:ask"].0.clone();
    event(
        &mut s,
        "tool/result",
        json!({"message":{"toolCallId":"ask","content":[{"type":"text","text":"{\"pending\":true}"}]}}),
    );
    event(
        &mut s,
        "turn/end",
        json!({"turn":1,"reason":{"kind":"completed"}}),
    );
    event(
        &mut s,
        "user/message",
        json!({"content":[],"source":{"kind":"user"}}),
    );
    assert!(kinds(&s).contains(&"reply_needed".into()));
    assert_eq!(s.pending["question:ask"].0, original);
    event(
        &mut s,
        "user/message",
        json!({"content":[],"source":{"kind":"user-question-reply","callId":"ask"}}),
    );
    assert_eq!(kinds(&s), ["completion"]);
}
#[test]
fn events_that_leave_the_four_states_alone_do_not_stop_later_turns_from_reporting() {
    let mut s = state();
    event(&mut s, "turn/start", json!({"turn":1}));
    for kind in [
        "environment/change",
        "action-cards/decision",
        "team/mode",
        "workspace-root/change",
    ] {
        event(&mut s, kind, json!({"id":"fixture"}));
    }
    event(
        &mut s,
        "turn/end",
        json!({"turn":1,"reason":{"kind":"completed"}}),
    );
    assert_eq!(kinds(&s), ["completion"]);
}
#[test]
fn only_this_sessions_own_running_commands_mark_its_completion() {
    let job = |id: &str, owner: &str, kind: &str| json!({"jobId":id,"owner":owner,"kind":kind,"label":"fixture","startedAt":1_800_000_000_000_i64});
    let complete = |s: &mut State, turn: u64, reason: &str| {
        event(s, "turn/end", json!({"turn":turn,"reason":{"kind":reason}}));
        s.events.back().unwrap().background
    };
    let mut s = state();
    event(&mut s, "turn/start", json!({"turn":1}));
    // A command that ended within its turn, a subagent, another session's.
    event(&mut s, "job/registered", job("done", "fixture", "bash"));
    event(&mut s, "job/settled", job("done", "fixture", "bash"));
    event(
        &mut s,
        "job/registered",
        job("agent", "fixture", "subagent"),
    );
    event(&mut s, "job/registered", job("other", "elsewhere", "bash"));
    assert!(!complete(&mut s, 1, "completed"));

    event(&mut s, "turn/start", json!({"turn":2}));
    event(&mut s, "job/registered", job("server", "fixture", "bash"));
    event(
        &mut s,
        "tool/call",
        json!({"turn":2,"callId":"q","name":"ask_user_question","arguments":{"questions":[{"question":"Continue?"}]}}),
    );
    event(
        &mut s,
        "approval/asked",
        json!({"id":"a","reason":"Write fixture"}),
    );
    assert!(s.pending.values().all(|(event, _, _)| !event.background));
    assert!(!complete(&mut s, 2, "error"));
    // It is still running when a later turn ends.
    event(&mut s, "turn/start", json!({"turn":3}));
    assert!(complete(&mut s, 3, "completed"));

    // The user writes again: the server was already there when they asked,
    // and only what their request starts holds its completion.
    for (turn, kind) in [(4, "subagent"), (5, "bash"), (6, "pwsh"), (7, "pty-send")] {
        event(&mut s, "turn/start", json!({"turn":turn}));
        event(
            &mut s,
            "user/message",
            json!({"source":{"kind":"user"},"content":"fixture"}),
        );
        event(&mut s, "job/registered", job(kind, "fixture", kind));
        assert_eq!(complete(&mut s, turn, "completed"), kind != "subagent");
    }
    // A turn DSH starts by itself still belongs to that request.
    event(&mut s, "turn/start", json!({"turn":8}));
    event(
        &mut s,
        "user/message",
        json!({"source":{"kind":"tool-jobs"},"content":"fixture"}),
    );
    assert!(complete(&mut s, 8, "completed"));
    assert_eq!(
        s.next_seq,
        s.snapshot("fixture", "p/fixture", "x")
            .unwrap()
            .unwrap()
            .settled_count
    );

    // A fork inherits the records, not the commands behind them.
    let mut fork = State::default();
    for row in [
        json!({"type":"session","version":4,"id":"fixture","isSeeded":true,"inheritedEventCount":1}),
        json!({"type":"job/registered","seq":0,"time":1_800_000_000_000_i64,"data":job("old", "fixture", "bash")}),
    ] {
        fork.consume(row.to_string().as_bytes()).unwrap();
    }
    event(&mut fork, "turn/start", json!({"turn":1}));
    assert!(!complete(&mut fork, 1, "completed"));
}

#[test]
fn background_work_follows_the_log_and_the_session_lock() {
    let _cache_guard = lock_test_cache();
    let home = std::env::temp_dir().join(format!("agenthub-dsh-held-{}", uuid::Uuid::new_v4()));
    let paths = DshPaths { home: home.clone() };
    let directory = home.join("sessions/project/fixture");
    fs::create_dir_all(&directory).unwrap();
    let log = directory.join("session.v4.jsonl");
    let write = |rows: &[(&str, Value)]| {
        let mut text = json!({"type":"session","version":4,"id":"fixture"}).to_string() + "\n";
        for (seq, (kind, data)) in rows.iter().enumerate() {
            let time = 1_800_000_000_000_i64 + seq as i64;
            text += &json!({"type":kind,"seq":seq,"time":time,"data":data}).to_string();
            text.push('\n');
        }
        fs::write(&log, text).unwrap();
    };
    let job = |id: &str| json!({"jobId":id,"owner":"fixture","kind":"bash","startedAt":1_800_000_000_000_i64});
    let settled = |id: &str, at: i64| json!({"jobId":id,"owner":"fixture","kind":"bash","finishedAt":at,"status":"completed"});
    let turn = [
        ("turn/start", json!({"turn":1})),
        ("job/registered", job("one")),
        ("job/registered", job("two")),
        ("turn/end", json!({"turn":1,"reason":{"kind":"completed"}})),
    ];
    let with = |more: &[(&'static str, Value)]| write(&[&turn[..], more].concat());
    with(&[]);
    let held = scan(&paths).unwrap().streams[0].events[0].clone();
    assert!(held.background);
    let work = || background_work_in(&paths, "project/fixture", "fixture", &held);

    // Without the lock file nothing shows whether DSH still runs.
    assert_eq!(work().unwrap(), BackgroundWork::Unknown);
    let lock_path = directory.join("session.lock");
    let lock = File::create(&lock_path).unwrap();
    // SAFETY: `lock` owns the descriptor for the whole test.
    let flock = |mode| {
        use std::os::unix::io::AsRawFd;
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), mode) }, 0);
    };
    flock(libc::LOCK_EX);
    assert_eq!(work().unwrap(), BackgroundWork::Running);
    // The log is unchanged, so this answer has to come from the lock alone.
    flock(libc::LOCK_UN);
    assert_eq!(work().unwrap(), BackgroundWork::Exited);
    flock(libc::LOCK_EX);

    with(&[("job/settled", settled("one", 1_800_000_009_000))]);
    assert_eq!(work().unwrap(), BackgroundWork::Running);
    let ended = [
        ("job/settled", settled("one", 1_800_000_009_000)),
        ("job/settled", settled("two", 1_800_000_005_000)),
    ];
    with(&ended);
    let finished = BackgroundWork::Finished {
        at_ms: 1_800_000_009_000,
    };
    assert_eq!(work().unwrap(), finished);
    // A server from an earlier request neither holds the completion nor
    // moves the time its own commands ended.
    let mut older = ended.to_vec();
    older.push(("job/settled", settled("server", 1_800_000_020_000)));
    let request = [
        ("job/registered", job("server")),
        ("user/message", json!({"content":"fixture"})),
    ];
    let with_server =
        |more: &[(&'static str, Value)]| write(&[&request[..], &turn[..], more].concat());
    with_server(&ended);
    let held = scan(&paths).unwrap().streams[0].events[0].clone();
    assert!(held.background);
    for more in [&ended[..], &older[..]] {
        with_server(more);
        assert_eq!(
            background_work_in(&paths, "project/fixture", "fixture", &held).unwrap(),
            finished
        );
    }

    // Context DSH adds by itself is not the user writing again.
    let message = |source: &str| {
        (
            "user/message",
            json!({"source":{"kind":source},"content":"fixture"}),
        )
    };
    with(&[ended[0].clone(), ended[1].clone(), message("tool-jobs")]);
    assert_eq!(work().unwrap(), finished);
    with(&[message("user")]);
    assert_eq!(work().unwrap(), BackgroundWork::Superseded);
    with(&[("turn/start", json!({"turn":2}))]);
    assert_eq!(work().unwrap(), BackgroundWork::Superseded);

    // Unreadable or replaced sources are never taken for an exit.
    flock(libc::LOCK_UN);
    write(&turn[..1]);
    assert!(work().is_err());
    fs::write(&log, "not a log\n").unwrap();
    assert!(work().is_err());
    with(&[]);
    assert_eq!(work().unwrap(), BackgroundWork::Exited);
    fs::remove_file(&lock_path).unwrap();
    std::os::unix::fs::symlink(&log, &lock_path).unwrap();
    assert_eq!(work().unwrap(), BackgroundWork::Unknown);
    for key in ["../fixture", "fixture", "project/other", "a/b/fixture"] {
        assert!(
            background_work_in(&paths, key, "fixture", &held).is_err(),
            "{key}"
        );
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn blocking_questions_clear_on_tool_result_and_subagents_are_excluded() {
    let mut s = state();
    event(&mut s, "turn/start", json!({"turn":1}));
    event(
        &mut s,
        "tool/call",
        json!({"turn":1,"name":"ask_user_question","callId":"ask","arguments":{"questions":[{"question":"Choose?"}]}}),
    );
    assert_eq!(kinds(&s), ["reply_needed"]);
    event(
        &mut s,
        "tool/result",
        json!({"message":{"toolCallId":"ask","content":[],"isError":true}}),
    );
    assert!(kinds(&s).is_empty());
    s.header.as_mut().unwrap()["origin"] = json!("subagent");
    assert!(s
        .snapshot("fixture", "project/fixture", "source")
        .unwrap()
        .is_none());
}
#[test]
fn fork_inherited_events_do_not_produce_notifications() {
    let mut s = State::default();
    s.consume(json!({"type":"session","version":4,"id":"fixture","isSeeded":true,"inheritedEventCount":2}).to_string().as_bytes()).unwrap();
    event(&mut s, "turn/start", json!({"turn":1}));
    event(
        &mut s,
        "turn/end",
        json!({"turn":1,"reason":{"kind":"completed"}}),
    );
    assert!(kinds(&s).is_empty());
    event(&mut s, "turn/start", json!({"turn":2}));
    event(
        &mut s,
        "turn/end",
        json!({"turn":2,"reason":{"kind":"completed"}}),
    );
    assert_eq!(kinds(&s), ["completion"]);
}
/// The records a source leaves behind when it is forked inside its second
/// turn: a finished turn, and an open one with a call, a question, an
/// approval, and a command.
fn source_records() -> Vec<(&'static str, Value)> {
    vec![
        ("session/title", json!({"title":"Fixture"})),
        ("turn/start", json!({"turn":1})),
        ("turn/end", json!({"turn":1,"reason":{"kind":"completed"}})),
        ("turn/start", json!({"turn":2})),
        (
            "tool/call",
            json!({"turn":2,"name":"ask_user_question","callId":"ask","arguments":{"questions":[{"question":"Continue?"}]}}),
        ),
        ("approval/asked", json!({"id":"approval"})),
        (
            "job/registered",
            json!({"jobId":"job","owner":"fixture","kind":"bash"}),
        ),
    ]
}
/// What DSH appends to close an open turn after the fact.
fn closers(turn: u64, reason: &str) -> Vec<(&'static str, Value)> {
    vec![
        (
            "tool/result",
            json!({"turn":turn,"message":{"toolCallId":"ask","isError":true,"content":[]},"error":{"code":"TOOL_OUTCOME_UNKNOWN"}}),
        ),
        ("step/end", json!({"turn":turn,"step":0})),
        ("turn/end", json!({"turn":turn,"reason":{"kind":reason}})),
    ]
}
#[test]
fn a_fork_inside_a_turn_reports_only_the_turns_of_its_own() {
    let marker = || ("session/end-seed", json!({"inherited":true}));
    let fork = |records: Vec<(&'static str, Value)>| {
        let mut s = State::default();
        s.consume(
            json!({"type":"session","version":4,"id":"fixture","isSeeded":true})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        for (kind, data) in records {
            event(&mut s, kind, data);
        }
        s
    };
    let turn = |turn: u64| {
        vec![
            ("turn/start", json!({"turn":turn})),
            (
                "turn/end",
                json!({"turn":turn,"reason":{"kind":"completed"}}),
            ),
        ]
    };
    let once = [source_records(), vec![marker()], closers(2, "forked")].concat();
    let nested = [
        once.clone(),
        turn(3),
        vec![("turn/start", json!({"turn":4}))],
        vec![marker()],
        closers(4, "forked"),
    ]
    .concat();
    for (inherited, next) in [(once, 3), (nested, 5)] {
        let s = fork(inherited.clone());
        assert!(kinds(&s).is_empty());
        assert_eq!(s.title, "Fixture");
        let s = fork([inherited, turn(next)].concat());
        assert_eq!(kinds(&s), ["completion"]);
        assert_eq!(s.events[0].turn_id, format!("turn:{next}"));
        assert!(!s.events[0].background, "the source runs the command");
    }
    // Without its marker nothing tells which records are its own.
    assert!(fork(turn(1)).snapshot("fixture", "p/fixture", "x").is_err());
}
#[test]
fn reopening_a_session_ends_what_was_open_and_keeps_what_was_reported() {
    let mut s = state();
    for (kind, data) in [source_records(), closers(2, "interrupted")].concat() {
        event(&mut s, kind, data);
    }
    event(&mut s, "session/end-seed", json!({}));
    assert_eq!(kinds(&s), ["completion"]);
    assert!(s.commands.is_empty());
    // The command ended with the process, so nothing holds the next turn.
    event(&mut s, "turn/start", json!({"turn":3}));
    event(
        &mut s,
        "turn/end",
        json!({"turn":3,"reason":{"kind":"completed"}}),
    );
    assert_eq!(kinds(&s), ["completion", "completion"]);
    assert!(!s.events[1].background);
}
#[test]
fn side_conversations_stay_quiet_and_rewind_children_report_like_any_session() {
    for (origin, reports) in [
        ("subagent", false),
        ("side", false),
        ("rewind", true),
        ("future", true),
    ] {
        let mut s = State::default();
        s.consume(
            json!({"type":"session","version":4,"id":"fixture","origin":origin,"parentSession":"root"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        let stream = s.snapshot("fixture", "p/fixture", "x").unwrap();
        assert_eq!(stream.is_some(), reports, "{origin}");
    }
}
struct FileFixture(PathBuf);
impl FileFixture {
    fn new(extension: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "agenthub-dsh-notifications-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir.join(format!("session.v4.{extension}")))
    }
}
impl Drop for FileFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0.parent().unwrap());
    }
}
fn lines() -> Vec<Vec<u8>> {
    vec![
    json!({"type":"session","version":4,"id":"fixture","isSeeded":false}),
    json!({"type":"turn/start","seq":0,"time":1800000000000_i64,"data":{"turn":1}}),
    json!({"type":"turn/end","seq":1,"time":1800000001000_i64,"data":{"turn":1,"reason":{"kind":"completed"}}})
].into_iter().map(|v|format!("{v}\n").into_bytes()).collect()
}
#[test]
fn compressed_frames_incrementally_accept_only_complete_records_and_replacement_resets() {
    let _cache_guard = lock_test_cache();
    let f = FileFixture::new("jsonl.zstd");
    let lines = lines();
    let frames = lines
        .iter()
        .map(|s| zstd::stream::encode_all(s.as_slice(), 1).unwrap())
        .collect::<Vec<_>>();
    fs::write(&f.0, [frames[0].clone(), frames[1].clone()].concat()).unwrap();
    assert!(read(&f.0, "fixture", "p/fixture")
        .unwrap()
        .unwrap()
        .events
        .is_empty());
    let mut append = OpenOptions::new().append(true).open(&f.0).unwrap();
    let cut = frames[2].len() / 2;
    append.write_all(&frames[2][..cut]).unwrap();
    assert!(read(&f.0, "fixture", "p/fixture")
        .unwrap()
        .unwrap()
        .events
        .is_empty());
    append.write_all(&frames[2][cut..]).unwrap();
    let done = read(&f.0, "fixture", "p/fixture").unwrap().unwrap();
    assert_eq!(done.events.len(), 1);
    assert_eq!(
        read(&f.0, "fixture", "p/fixture").unwrap().unwrap().events,
        done.events
    );
    fs::write(&f.0, &frames[0]).unwrap();
    assert!(read(&f.0, "fixture", "p/fixture")
        .unwrap()
        .unwrap()
        .events
        .is_empty());
}
#[test]
fn plaintext_partial_tail_is_not_published() {
    let _cache_guard = lock_test_cache();
    let f = FileFixture::new("jsonl");
    let l = lines();
    fs::write(
        &f.0,
        [l[0].clone(), l[1].clone(), l[2][..l[2].len() - 1].to_vec()].concat(),
    )
    .unwrap();
    assert!(read(&f.0, "fixture", "p/fixture")
        .unwrap()
        .unwrap()
        .events
        .is_empty());
    OpenOptions::new()
        .append(true)
        .open(&f.0)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    assert_eq!(
        read(&f.0, "fixture", "p/fixture")
            .unwrap()
            .unwrap()
            .events
            .len(),
        1
    );
}

#[test]
fn unknown_records_never_stop_a_session_and_doubtful_ones_show_in_its_source_status() {
    let end = |turn: u64, reason: &str| ("turn/end", json!({"turn":turn,"reason":{"kind":reason}}));
    let start = |turn: u64| ("turn/start", json!({"turn":turn}));
    for (skipped, doubtful) in [
        (("future/record", json!({"turn":1})), false),
        (("tool/future", json!({"turn":1})), false),
        (("approval/policy", json!({"policy":"fixture"})), false),
        (("turn/suspended", json!({"turn":1})), true),
        (("approval/withdrawn", json!({"id":"a"})), true),
    ] {
        let mut s = state();
        for (kind, data) in [start(1), skipped, end(1, "completed")] {
            event(&mut s, kind, data);
        }
        assert_eq!(kinds(&s), ["completion"]);
        assert_eq!(s.unrecognized, doubtful);
    }
    // The writer itself says this one may be skipped.
    let mut s = state();
    s.consume(br#"{"type":"turn/note","seq":0,"time":1800000000000,"ignorable":true,"data":{}}"#)
        .unwrap();
    assert!(!s.unrecognized);

    // An outcome without a meaning here closes its turn and reports nothing.
    for (kind, data) in [
        start(1),
        end(1, "handed-over"),
        start(2),
        end(2, "completed"),
    ] {
        event(&mut s, kind, data);
    }
    assert_eq!(kinds(&s), ["completion"]);
    assert_eq!(s.events[0].turn_id, "turn:2");
    assert!(s.unrecognized);

    // Damage and turns that do not pair up are still errors.
    for broken in [
        json!({"type":"turn/end","seq":5,"time":1,"data":{"turn":3,"reason":{"kind":"completed"}}}),
        json!({"type":"future/record","seq":7,"time":1,"data":{}}),
        json!({"seq":5,"time":1,"data":{}}),
    ] {
        let mut s = state();
        for (kind, data) in [start(1), end(1, "aborted"), start(2), end(2, "aborted")] {
            event(&mut s, kind, data);
        }
        event(&mut s, "step/end", json!({}));
        assert!(s.consume(broken.to_string().as_bytes()).is_err());
    }
    assert!(state().consume(b"{\"type\":").is_err());
}

#[test]
fn targeted_scan_preserves_identity_and_cache_covers_more_than_64_sessions() {
    let _cache_guard = lock_test_cache();
    let root = std::env::temp_dir().join(format!("agenthub-dsh-cache-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let paths = DshPaths {
        home: root.as_path().to_path_buf(),
    };
    for i in 0..80 {
        let id = format!("fixture-{i}");
        let dir = root.as_path().join("sessions/project").join(&id);
        fs::create_dir_all(&dir).unwrap();
        let mut rows = lines();
        rows[0] = format!(
            "{}\n",
            json!({"type":"session","version":4,"id":id,"isSeeded":false,"cwd":"/workspace/fixture"})
        )
        .into_bytes();
        fs::write(dir.join("session.v4.jsonl"), rows.concat()).unwrap();
    }
    let full = scan(&paths).unwrap();
    assert_eq!(full.streams.len(), 80);
    CACHE.with_entries(|entries, bytes| {
        assert_eq!(
            entries
                .iter()
                .filter(|e| e.path.starts_with(root.as_path()))
                .count(),
            80
        );
        assert_eq!(bytes, entries.iter().map(|e| e.bytes as u64).sum::<u64>());
    });
    let request = crate::provider_sessions::ProviderListRequest {
        limit: Some(1),
        q: Some("fixture-0".into()),
        ..Default::default()
    };
    let (items, candidates) =
        crate::dsh::sessions::probe_sessions(&paths, &request, |_| true).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].storage_size.is_none());
    assert_eq!(candidates.streams.len(), 1);
    assert!(
        crate::dsh::sessions::list_sessions(&paths, &request).unwrap()[0]
            .storage_size
            .is_some()
    );
    let unrelated = root
        .as_path()
        .join("sessions/project/fixture-1/session.v4.jsonl");
    fs::write(&unrelated, "broken\n").unwrap();
    let (_, empty) = crate::dsh::sessions::probe_sessions(&paths, &request, |_| false).unwrap();
    assert!(empty.streams.is_empty());
    assert_eq!(empty.errors, 0);
    let broken = scan_selected(&paths, Some("fixture-1")).unwrap();
    assert!(broken.streams.is_empty());
    assert_eq!(broken.errors, 1);
    let targeted = scan_selected(&paths, Some("fixture-0")).unwrap();
    assert_eq!(targeted.errors, 0);
    assert_eq!(targeted.streams.len(), 1);
    assert_eq!(
        targeted.streams[0].events,
        full.streams
            .iter()
            .find(|s| s.id == "fixture-0")
            .unwrap()
            .events
    );
    // DSH keeps resume pins next to the project directories; an entry named
    // after a session there is not a second copy of it.
    fs::create_dir_all(root.as_path().join("sessions/resume-pins/fixture-0")).unwrap();
    let pinned = scan_selected(&paths, Some("fixture-0")).unwrap();
    assert_eq!((pinned.streams.len(), pinned.errors), (1, 0));
    let duplicate = root.as_path().join("sessions/other/fixture-0");
    fs::create_dir_all(&duplicate).unwrap();
    fs::copy(
        root.as_path()
            .join("sessions/project/fixture-0/session.v4.jsonl"),
        duplicate.join("session.v4.jsonl"),
    )
    .unwrap();
    let ambiguous = scan_selected(&paths, Some("fixture-0")).unwrap();
    assert!(ambiguous.streams.is_empty());
    assert_eq!(ambiguous.errors, 1);
    fs::remove_dir_all(root).unwrap();
}

fn assert_cumulative_decoded_frames_match_incremental_and_cold_reads(
    padding_len: usize,
    frame_limit: u64,
) {
    let _cache_guard = lock_test_cache();
    let f = FileFixture::new("jsonl.zstd");
    let rows = lines();
    let padding = "x".repeat(padding_len);
    let frame = |first: bool| {
        let mut records = Vec::new();
        if first {
            records.extend_from_slice(&rows[0]);
            records.extend_from_slice(&rows[1]);
        }
        for seq in if first { 1..66 } else { 66..131 } {
            writeln!(
                records,
                "{}",
                json!({"type":"assistant/attempt","seq":seq,"time":1800000000000_i64,"data":{"diagnostic":padding}})
            )
            .unwrap();
        }
        if !first {
            writeln!(
                records,
                "{}",
                json!({"type":"turn/end","seq":131,"time":1800000001000_i64,"data":{"turn":1,"reason":{"kind":"completed"}}})
            )
            .unwrap();
        }
        zstd::stream::encode_all(records.as_slice(), 1).unwrap()
    };
    let read_limited = || {
        with_state(&f.0, frame_limit, |state, identity| {
            state.snapshot("fixture", "p/fixture", identity)
        })
    };
    // Individual frames/records obey frame_limit; cumulative decoded size exceeds frame_limit.
    fs::write(&f.0, frame(true)).unwrap();
    assert!(read_limited().unwrap().unwrap().events.is_empty());
    OpenOptions::new()
        .append(true)
        .open(&f.0)
        .unwrap()
        .write_all(&frame(false))
        .unwrap();
    let incremental = read_limited().unwrap().unwrap();
    evict_idle_cache(std::time::Duration::ZERO);
    let cold = read_limited().unwrap().unwrap();
    assert_eq!(incremental.events, cold.events);
    assert_eq!(cold.events.len(), 1);
}

#[test]
fn cumulative_decoded_frames_match_incremental_and_cold_reads() {
    // 65 * ~1 KiB = ~70 KiB per frame; 2 frames = ~140 KiB > 96 KiB frame_limit.
    assert_cumulative_decoded_frames_match_incremental_and_cold_reads(1024, 96 * 1024);
}

#[test]
#[ignore]
fn cumulative_128_mib_decoded_frames_match_incremental_and_cold_reads() {
    assert_cumulative_decoded_frames_match_incremental_and_cold_reads(1024 * 1024, FILE_LIMIT);
}

#[test]
fn a_change_reads_only_the_sessions_it_names_unless_the_index_changed() {
    let _cache_guard = lock_test_cache();
    let home = std::env::temp_dir().join(format!("agenthub-dsh-watch-{}", uuid::Uuid::new_v4()));
    let paths = DshPaths { home: home.clone() };
    let mut expected = vec![archive_index(&paths)];
    let logs = ["first", "second"].map(|id| {
        let directory = home.join("sessions/project").join(id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("session.v4.jsonl"),
            json!({"type":"session","version":4,"id":id}).to_string() + "\n",
        )
        .unwrap();
        LOG_NAMES.map(|name| directory.join(name))
    });
    expected.extend(logs.iter().flatten().cloned());
    assert_eq!(watch(&paths).files(), expected.into_iter().collect());

    let ids = |changed: &[PathBuf]| {
        let scan = scan_changes(&paths, changed).unwrap();
        assert_eq!(scan.errors, 0);
        let mut ids: Vec<_> = scan.streams.into_iter().map(|stream| stream.id).collect();
        ids.sort();
        ids
    };
    for log in &logs[1] {
        assert_eq!(ids(std::slice::from_ref(log)), ["second"]);
    }
    assert_eq!(ids(&[archive_index(&paths)]), ["first", "second"]);
    fs::remove_dir_all(home).unwrap();
}
