use super::*;
use crate::api::test_support::{TestHttpResponse, TestHttpRouter};
use reqwest::StatusCode;
#[tokio::test]
async fn transport_only_reads_allowlisted_methods_and_refuses_redirects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new()
        .post(format!("{SERVICE}GetAllCascadeTrajectories"), |_| async {
            TestHttpResponse::ok_json(json!({"trajectorySummaries":{}}))
        })
        .post(format!("{SERVICE}GetCascadeTrajectory"), |_| async {
            TestHttpResponse::status_only(StatusCode::FOUND)
                .with_header("location", "http://example.invalid/redirect")
        });
    let task = router.serve_on(listener).await;
    let client = client().unwrap();
    assert!(query(
        &client,
        port,
        "fixture-token",
        "GetAllCascadeTrajectories",
        json!({})
    )
    .await
    .is_ok());
    assert!(query(
        &client,
        port,
        "fixture-token",
        "GetCascadeTrajectory",
        json!({})
    )
    .await
    .is_err());
    assert!(
        query(&client, port, "fixture-token", "SendUserMessage", json!({}))
            .await
            .is_err()
    );
    task.abort();
}
#[tokio::test]
async fn unavailable_native_endpoint_returns_a_safe_error() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = query(
        &client().unwrap(),
        port,
        "fixture-token",
        "GetAllCascadeTrajectories",
        json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "Antigravity read unavailable");
}

#[tokio::test]
async fn scan_paginates_steps_and_suppresses_completion_while_subtrajectory_runs() {
    let root_id = "11111111-1111-4111-8111-111111111111";
    let sub_id = "22222222-2222-4222-8222-222222222222";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new()
        .post(
            format!("{SERVICE}GetCascadeTrajectory"),
            move |_| async move {
                TestHttpResponse::ok_json(json!({
                    "status": "CASCADE_RUN_STATUS_IDLE",
                    "numTotalSteps": 2,
                    "trajectory": {
                        "cascadeId": root_id,
                        "trajectoryId": "traj-root",
                        "steps": [
                            {
                                "type": "CORTEX_STEP_TYPE_USER_INPUT",
                                "status": "CORTEX_STEP_STATUS_DONE",
                                "metadata": { "executionId": "exec-1", "createdAt": "2026-01-01T00:00:00Z" }
                            }
                        ],
                        "executorMetadatas": [
                            {
                                "executionId": "exec-1",
                                "lastStepIdx": 1,
                                "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"
                            }
                        ]
                    }
                }))
            },
        )
        .post(
            format!("{SERVICE}GetCascadeTrajectorySteps"),
            |req| async move {
                let body = req.json();
                assert_eq!(body["stepOffset"], json!(1));
                TestHttpResponse::ok_json(json!({
                    "steps": [
                        {
                            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                            "status": "CORTEX_STEP_STATUS_DONE",
                            "metadata": {
                                "executionId": "exec-1",
                                "createdAt": "2026-01-01T00:00:01Z",
                                "completedAt": "2026-01-01T00:00:02Z"
                            },
                            "plannerResponse": { "response": "Final paginated reply" }
                        }
                    ]
                }))
            },
        );
    let task = router.serve_on(listener).await;
    let http = client().unwrap();

    // 1. Subagent is RUNNING -> root scan skips subagent as stream AND suppresses root completion
    let summaries_busy = json!({
        "trajectorySummaries": {
            root_id: {
                "trajectoryId": "traj-root",
                "createdTime": "2026-01-01T00:00:00Z",
                "summary": "Root task",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "trajectoryMetadata": { "rootConversationId": root_id }
            },
            sub_id: {
                "trajectoryId": "traj-sub",
                "createdTime": "2026-01-01T00:00:00Z",
                "summary": "Child research",
                "status": "CASCADE_RUN_STATUS_RUNNING",
                "trajectoryMetadata": {
                    "rootConversationId": root_id,
                    "parentConversationId": root_id,
                    "nestingDepth": 1
                }
            }
        }
    });
    let scan_busy = scan_at(&http, port, "fixture-token", 42, &summaries_busy, None)
        .await
        .unwrap();
    assert_eq!(scan_busy.errors, 0);
    assert_eq!(scan_busy.streams.len(), 1);
    assert!(scan_busy.streams[0].events.is_empty());

    // 2. Subagent finishes -> root scan paginates step 1 and emits completion
    let mut summaries_idle = summaries_busy.clone();
    summaries_idle["trajectorySummaries"][sub_id]["status"] = json!("CASCADE_RUN_STATUS_IDLE");
    let scan_idle = scan_at(&http, port, "fixture-token", 42, &summaries_idle, None)
        .await
        .unwrap();
    assert_eq!(scan_idle.errors, 0);
    assert_eq!(scan_idle.streams.len(), 1);
    assert_eq!(scan_idle.streams[0].events.len(), 1);
    assert_eq!(scan_idle.streams[0].events[0].body, "Final paginated reply");

    task.abort();
}

#[tokio::test]
async fn long_session_scan_fetches_only_current_turn_tail_steps_without_full_trajectory() {
    let root_id = "33333333-3333-4333-8333-333333333333";
    let waiting_id = "44444444-4444-4444-8444-444444444444";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new()
        .post(format!("{SERVICE}GetCascadeTrajectory"), |_| async {
            TestHttpResponse::status_only(StatusCode::PAYLOAD_TOO_LARGE)
        })
        .post(
            format!("{SERVICE}GetCascadeTrajectorySteps"),
            move |req| async move {
                let body = req.json();
                if body["cascadeId"] == json!(waiting_id) {
                    assert_eq!(body["stepOffset"], json!(1800));
                    return TestHttpResponse::ok_json(json!({
                        "steps": [
                            {
                                "type": "CORTEX_STEP_TYPE_USER_INPUT",
                                "status": "CORTEX_STEP_STATUS_DONE",
                                "metadata": { "executionId": "exec-w1", "createdAt": "2026-10-29T04:10:00Z" }
                            },
                            {
                                "type": "CORTEX_STEP_TYPE_ASK_QUESTION",
                                "status": "CORTEX_STEP_STATUS_WAITING",
                                "askQuestion": {
                                    "questions": [{ "question": "确认清理范围？" }]
                                },
                                "metadata": { "executionId": "exec-w1", "startedAt": "2026-10-29T04:10:03Z" }
                            }
                        ]
                    }));
                }
                assert_eq!(body["stepOffset"], json!(2305));
                TestHttpResponse::ok_json(json!({
                    "steps": [
                        {
                            "type": "CORTEX_STEP_TYPE_USER_INPUT",
                            "status": "CORTEX_STEP_STATUS_DONE",
                            "metadata": { "executionId": "exec-98", "createdAt": "2026-10-29T04:00:00Z" }
                        },
                        {
                            "type": "CORTEX_STEP_TYPE_GENERIC",
                            "status": "CORTEX_STEP_STATUS_DONE",
                            "generic": { "name": "read_file" },
                            "metadata": {
                                "executionId": "exec-98",
                                "createdAt": "2026-10-29T04:00:01Z",
                                "completedAt": "2026-10-29T04:00:02Z"
                            }
                        },
                        {
                            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                            "status": "CORTEX_STEP_STATUS_DONE",
                            "metadata": {
                                "executionId": "exec-99",
                                "createdAt": "2026-10-29T04:00:03Z",
                                "completedAt": "2026-10-29T04:00:05Z"
                            },
                            "plannerResponse": { "response": "Long session completed via incremental steps." }
                        }
                    ]
                }))
            },
        )
        .post(
            format!("{SERVICE}GetCascadeTrajectoryExecutorMetadatas"),
            move |req| async move {
                let body = req.json();
                if body["cascadeId"] == json!(waiting_id) {
                    return TestHttpResponse::ok_json(json!({}));
                }
                let off = body["executorMetadataOffset"].as_u64().unwrap_or(0);
                if off == 0 {
                    TestHttpResponse::ok_json(json!({
                        "executorMetadata": [
                            {
                                "executionId": "exec-98",
                                "lastStepIdx": 2306,
                                "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"
                            },
                            {
                                "executionId": "exec-99",
                                "lastStepIdx": 2307,
                                "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"
                            }
                        ]
                    }))
                } else {
                    TestHttpResponse::ok_json(json!({}))
                }
            },
        );
    let task = router.serve_on(listener).await;
    let summaries = json!({
        "trajectorySummaries": {
            root_id: {
                "trajectoryId": "traj-long",
                "createdTime": "2026-10-28T00:00:00Z",
                "lastModifiedTime": "2026-10-29T04:00:05Z",
                "summary": "2300-step long session",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "stepCount": 2308,
                "lastUserInputStepIndex": 2305,
                "latestExecutorTerminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL",
                "trajectoryMetadata": { "rootConversationId": root_id }
            },
            waiting_id: {
                "trajectoryId": "traj-waiting",
                "createdTime": "2026-10-28T00:00:00Z",
                "lastModifiedTime": "2026-10-29T04:10:03Z",
                "summary": "Forked session waiting on first turn without termination reason",
                "status": "CASCADE_RUN_STATUS_WAITING",
                "stepCount": 1802,
                "lastUserInputStepIndex": 1800,
                "trajectoryMetadata": { "rootConversationId": waiting_id }
            }
        }
    });
    let scan = scan_at(
        &client().unwrap(),
        port,
        "fixture-token",
        0,
        &summaries,
        None,
    )
    .await
    .unwrap();
    assert_eq!(scan.errors, 0);
    assert_eq!(scan.streams.len(), 2);

    let completed = scan.streams.iter().find(|s| s.id == root_id).unwrap();
    assert_eq!(completed.record_count, 2308);
    assert_eq!(completed.settled_count, 2308);
    assert_eq!(completed.events.len(), 1);
    assert_eq!(completed.events[0].position, 2308);
    assert_eq!(completed.events[0].turn_id, "exec-99");
    assert_eq!(
        completed.events[0].body,
        "Long session completed via incremental steps."
    );

    let waiting = scan.streams.iter().find(|s| s.id == waiting_id).unwrap();
    assert_eq!(waiting.record_count, 1802);
    assert_eq!(waiting.settled_count, 1801);
    assert_eq!(waiting.events.len(), 1);
    assert_eq!(waiting.events[0].kind, "reply_needed");
    assert_eq!(waiting.events[0].body, "确认清理范围？");
    task.abort();
}

#[test]
fn ps_etime_parser_handles_mm_ss_hh_mm_ss_and_days() {
    assert_eq!(parse_ps_etime_ms("00:45"), Some(45_000));
    assert_eq!(parse_ps_etime_ms(" 02:03:04 "), Some(7_384_000));
    assert_eq!(parse_ps_etime_ms("1-00:00:05"), Some(86_405_000));
    assert_eq!(parse_ps_etime_ms(""), None);
    assert_eq!(parse_ps_etime_ms("00:99"), None);
}

#[test]
fn untracked_child_process_matcher_isolates_current_turn_command_from_other_sessions_and_daemons() {
    let now_ms = 1_800_000_000_000_i64;
    let moved_ms = now_ms - 30_000;
    let mut specs = vec![antigravity::UntrackedCommandSpec {
        created_ms: moved_ms,
        moved_ms,
        command_line: "cd /workspace && cargo build --release -p app".into(),
    }];

    // Process table containing:
    // - 100: language_server root
    // - 200: another session's Vite dev server started 10m ago
    // - 201: another session's different command started at the exact same 30s timestamp
    // - 202: daemonized background process started 30s ago
    // - 300: non-descendant process with identical command started 30s ago
    let unrelated_table = "\
  100     1    02:00:00 /Applications/Antigravity.app/Contents/Resources/bin/language_server
  200   100       10:00 pnpm --dir webui run dev
  201   100       00:30 /bin/zsh -c pytest tests/other_suite.py
  202   100       00:30 nohup cargo build --release -p app
  300   999       00:30 cargo build --release -p app
";
    assert!(!ps_table_matches_untracked_commands(
        unrelated_table,
        100,
        &specs,
        now_ms,
    ));

    // Grandchild (shell -> cargo build) spawned around the move to the background matches!
    let matching_table = format!(
        "{unrelated_table}  205   100       00:29 /bin/zsh -c cd /workspace && cargo build --release -p app\n  206   205       00:28 cargo build --release -p app\n"
    );
    assert!(ps_table_matches_untracked_commands(
        &matching_table,
        100,
        &specs,
        now_ms,
    ));

    // The agent may wait on a command for a while before it moves on without it.
    let waited_table =
        format!("{unrelated_table}  205   100       01:10 cargo build --release -p app\n");
    for (created_ms, matched) in [(moved_ms, false), (moved_ms - 40_000, true)] {
        specs[0].created_ms = created_ms;
        assert_eq!(
            ps_table_matches_untracked_commands(&waited_table, 100, &specs, now_ms),
            matched
        );
    }
}

#[tokio::test]
async fn idle_reply_needed_stream_hits_cache_and_executor_metadatas_fetch_incrementally() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let cascade_id = "77777777-7777-4777-8777-777777777777";
    let step_calls = Arc::new(AtomicUsize::new(0));
    let meta_offsets = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));

    let step_calls_handler = step_calls.clone();
    let meta_offsets_handler = meta_offsets.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new()
        .post(
            format!("{SERVICE}GetCascadeTrajectorySteps"),
            move |req| {
                let step_calls_handler = step_calls_handler.clone();
                async move {
                    let body = req.json();
                    step_calls_handler.fetch_add(1, Ordering::SeqCst);
                    let off = body["stepOffset"].as_u64().unwrap_or(0);
                    if off == 10 {
                        TestHttpResponse::ok_json(json!({
                            "steps": [
                                {
                                    "type": "CORTEX_STEP_TYPE_USER_INPUT",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "metadata": { "executionId": "exec-3", "createdAt": "2026-10-30T01:00:00Z" }
                                },
                                {
                                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "metadata": {
                                        "executionId": "exec-3",
                                        "createdAt": "2026-10-30T01:00:02Z",
                                        "completedAt": "2026-10-30T01:00:04Z"
                                    },
                                    "plannerResponse": { "response": "补丁已准备好。你希望直接部署还是先保留本地构建？" }
                                }
                            ]
                        }))
                    } else if off == 12 {
                        TestHttpResponse::ok_json(json!({
                            "steps": [
                                {
                                    "type": "CORTEX_STEP_TYPE_USER_INPUT",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "metadata": { "executionId": "exec-4", "createdAt": "2026-10-30T01:05:00Z" }
                                },
                                {
                                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "metadata": {
                                        "executionId": "exec-4",
                                        "createdAt": "2026-10-30T01:05:01Z",
                                        "completedAt": "2026-10-30T01:05:03Z"
                                    },
                                    "plannerResponse": { "response": "已完成部署。" }
                                }
                            ]
                        }))
                    } else {
                        TestHttpResponse::ok_json(json!({}))
                    }
                }
            },
        )
        .post(
            format!("{SERVICE}GetCascadeTrajectoryExecutorMetadatas"),
            move |req| {
                let meta_offsets_handler = meta_offsets_handler.clone();
                async move {
                    let body = req.json();
                    let off = body["executorMetadataOffset"].as_u64().unwrap_or(0);
                    meta_offsets_handler.lock().unwrap().push(off);
                    let all_four = meta_offsets_handler.lock().unwrap().len() >= 3;
                    let mut all = vec![
                        json!({"executionId": "exec-1", "lastStepIdx": 4, "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"}),
                        json!({"executionId": "exec-2", "lastStepIdx": 9, "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"}),
                        json!({"executionId": "exec-3", "lastStepIdx": 11, "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"}),
                    ];
                    if all_four {
                        all.push(json!({"executionId": "exec-4", "lastStepIdx": 13, "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"}));
                    }
                    let slice = if (off as usize) < all.len() {
                        all[off as usize..].to_vec()
                    } else {
                        Vec::new()
                    };
                    TestHttpResponse::ok_json(json!({ "executorMetadata": slice }))
                }
            },
        );
    let task = router.serve_on(listener).await;

    let http = client().unwrap();
    let summaries_turn_1 = json!({
        "trajectorySummaries": {
            cascade_id: {
                "trajectoryId": "traj-inc-1",
                "createdTime": "2026-10-30T00:00:00Z",
                "lastModifiedTime": "2026-10-30T01:00:04Z",
                "summary": "Incremental metadata & reply_needed cache test",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "stepCount": 12,
                "lastUserInputStepIndex": 10,
                "trajectoryMetadata": { "rootConversationId": cascade_id }
            }
        }
    });

    // 1st scan: fetches steps once + executor metadatas from offset 0 -> emits reply_needed.
    let s1 = scan_at(&http, port, "fixture-token", 0, &summaries_turn_1, None)
        .await
        .unwrap();
    assert_eq!(s1.streams[0].events.len(), 1);
    assert_eq!(s1.streams[0].events[0].kind, "reply_needed");
    assert_eq!(step_calls.load(Ordering::SeqCst), 1);
    assert_eq!(*meta_offsets.lock().unwrap(), vec![0, 3]);

    // 2nd scan with unchanged summary: settled idle `reply_needed` MUST hit CACHE (0 RPC calls!).
    let s2 = scan_at(&http, port, "fixture-token", 0, &summaries_turn_1, None)
        .await
        .unwrap();
    assert_eq!(s2.streams[0].events[0].kind, "reply_needed");
    assert_eq!(step_calls.load(Ordering::SeqCst), 1);
    assert_eq!(*meta_offsets.lock().unwrap(), vec![0, 3]);

    // 3rd scan after user answers & turn 2 completes: signature changes, META_CACHE fetches from cached_len - 1 (offset 2, NOT 0!).
    let summaries_turn_2 = json!({
        "trajectorySummaries": {
            cascade_id: {
                "trajectoryId": "traj-inc-1",
                "createdTime": "2026-10-30T00:00:00Z",
                "lastModifiedTime": "2026-10-30T01:05:03Z",
                "summary": "Incremental metadata & reply_needed cache test",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "stepCount": 14,
                "lastUserInputStepIndex": 12,
                "trajectoryMetadata": { "rootConversationId": cascade_id }
            }
        }
    });
    let s3 = scan_at(&http, port, "fixture-token", 0, &summaries_turn_2, None)
        .await
        .unwrap();
    assert_eq!(s3.streams[0].events.len(), 1);
    assert_eq!(s3.streams[0].events[0].kind, "completion");
    assert_eq!(s3.streams[0].events[0].turn_id, "exec-4");
    assert_eq!(*meta_offsets.lock().unwrap(), vec![0, 3, 2, 4]);

    task.abort();
}

#[tokio::test]
async fn scan_propagates_nested_subagent_background_task_up_to_root() {
    let root_id = "88888888-8888-4888-8888-888888888881";
    let d1_id = "88888888-8888-4888-8888-888888888882";
    let d2_id = "88888888-8888-4888-8888-888888888883";
    let d3_id = "88888888-8888-4888-8888-888888888884";
    let base = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(10);
    let t0 = base.to_string();
    let t1 = (base + jiff::SignedDuration::from_secs(1)).to_string();
    let t2 = (base + jiff::SignedDuration::from_secs(2)).to_string();
    let t3 = (base + jiff::SignedDuration::from_secs(3)).to_string();
    let t4 = (base + jiff::SignedDuration::from_secs(4)).to_string();
    let t5 = (base + jiff::SignedDuration::from_secs(5)).to_string();
    let (t0_r, t1_r, t2_r, t3_r, t4_r, t5_r) = (
        t0.clone(),
        t1.clone(),
        t2.clone(),
        t3.clone(),
        t4.clone(),
        t5.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let fail_children = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_response = fail_children.clone();
    let router = TestHttpRouter::new()
        .post(format!("{SERVICE}GetCascadeTrajectory"), move |req| {
            let fail = fail_response.clone();
            async move {
                if fail.load(std::sync::atomic::Ordering::Relaxed) {
                    return TestHttpResponse::status_only(StatusCode::SERVICE_UNAVAILABLE);
                }
                let body = req.json();
                let total = if body["cascadeId"] == d1_id { 300 } else { 2 };
                TestHttpResponse::ok_json(json!({"numTotalSteps":total,"trajectory":{"cascadeId":body["cascadeId"],"steps":[]}}))
            }
        })
        .post(
            format!("{SERVICE}GetCascadeTrajectorySteps"),
            move |req| {
                let (t0, t1, t2, t3, t4, t5) = (
                    t0_r.clone(),
                    t1_r.clone(),
                    t2_r.clone(),
                    t3_r.clone(),
                    t4_r.clone(),
                    t5_r.clone(),
                );
                async move {
                    let body = req.json();
                    let cid = body["cascadeId"].as_str().unwrap_or("");
                    let offset = body["stepOffset"].as_u64().unwrap_or(0) as usize;
                    if cid == root_id {
                        TestHttpResponse::ok_json(json!({
                            "steps": [
                                {
                                    "type": "CORTEX_STEP_TYPE_USER_INPUT",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "metadata": { "executionId": "root-exec", "createdAt": t0 }
                                },
                                {
                                    "type": "CORTEX_STEP_TYPE_GENERIC",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "generic": {
                                        "name": "invoke_subagent",
                                        "output": format!("Created the following subagent:\n{{\"conversationId\":\"{d1_id}\"}}")
                                    },
                                    "metadata": { "executionId": "root-exec", "createdAt": t1 }
                                },
                                {
                                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "metadata": {
                                        "executionId": "root-exec",
                                        "createdAt": t2,
                                        "completedAt": t3
                                    },
                                    "plannerResponse": { "response": "Waiting for DeepCoder..." }
                                }
                            ]
                        }))
                    } else if cid == d1_id {
                        // The parent origin and early running task must survive a later child return.
                        let steps: Vec<Value> = (offset..300)
                            .map(|index| {
                                if index == 0 { return json!({"type":"CORTEX_STEP_TYPE_SYSTEM_MESSAGE","systemMessage":{"agentMessage":{"sender":root_id}},"metadata":{"executionId":"d1-exec","createdAt":t1}}); }
                                if index == 1 { return json!({"type":"CORTEX_STEP_TYPE_RUN_COMMAND","status":"CORTEX_STEP_STATUS_RUNNING","taskDetails":{"id":format!("{d1_id}/task-early"),"movedToBackgroundAt":t2},"metadata":{"executionId":"d1-exec","createdAt":t2}}); }
                                if index == 298 { return json!({"type":"CORTEX_STEP_TYPE_SYSTEM_MESSAGE","systemMessage":{"agentMessage":{"sender":"returned-child"}},"metadata":{"executionId":"d1-exec","createdAt":t2}}); }
                                json!({
                                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "metadata": { "executionId": "d1-exec", "createdAt": t2 },
                                    "plannerResponse": { "response": "Intermediate step" }
                                })
                            })
                            .collect();
                        TestHttpResponse::ok_json(json!({ "steps": steps }))
                    } else if cid == d2_id {
                        TestHttpResponse::ok_json(json!({
                            "steps": [
                                {
                                    "type": "CORTEX_STEP_TYPE_SYSTEM_MESSAGE",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "systemMessage": { "agentMessage": { "sender": d1_id } },
                                    "metadata": { "executionId": "d2-exec", "createdAt": t2 }
                                },
                                {
                                    "type": "CORTEX_STEP_TYPE_GENERIC",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "generic": {
                                        "name": "invoke_subagent",
                                        "result": format!("Created the following subagent:\n{{\"conversationId\":\"{d3_id}\"}}")
                                    },
                                    "metadata": { "executionId": "d2-exec", "createdAt": t3 }
                                }
                            ]
                        }))
                    } else if cid == d3_id {
                        TestHttpResponse::ok_json(json!({
                            "steps": [
                                {
                                    "type": "CORTEX_STEP_TYPE_SYSTEM_MESSAGE",
                                    "status": "CORTEX_STEP_STATUS_DONE",
                                    "systemMessage": { "agentMessage": { "sender": d2_id } },
                                    "metadata": { "executionId": "d3-exec", "createdAt": t3 }
                                },
                                {
                                    "type": "CORTEX_STEP_TYPE_RUN_COMMAND",
                                    "status": "CORTEX_STEP_STATUS_RUNNING",
                                    "taskDetails": {
                                        "id": format!("{d3_id}/task-96"),
                                        "movedToBackgroundAt": t5
                                    },
                                    "metadata": {
                                        "executionId": "d3-exec",
                                        "createdAt": t4,
                                        "toolCall": {
                                            "name": "run_command",
                                            "argumentsJson": "{\"CommandLine\":\"~/.codex/bin/gh-ci-wait\",\"IsDaemon\":false}"
                                        }
                                    }
                                }
                            ]
                        }))
                    } else {
                        TestHttpResponse::ok_json(json!({}))
                    }
                }
            },
        )
        .post(
            format!("{SERVICE}GetCascadeTrajectoryExecutorMetadatas"),
            move |req| async move {
                let body = req.json();
                if body["cascadeId"] == json!(root_id)
                    && body["executorMetadataOffset"].as_u64().unwrap_or(0) == 0
                {
                    TestHttpResponse::ok_json(json!({
                        "executorMetadata": [
                            {
                                "executionId": "root-exec",
                                "lastStepIdx": 2,
                                "terminationReason": "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL"
                            }
                        ]
                    }))
                } else {
                    TestHttpResponse::ok_json(json!({}))
                }
            },
        );
    let task = router.serve_on(listener).await;
    let summaries = json!({
        "trajectorySummaries": {
            root_id: {
                "trajectoryId": "traj-root",
                "createdTime": t0,
                "lastModifiedTime": t3,
                "summary": "Root conversation",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "stepCount": 3,
                "lastUserInputStepIndex": 0,
                "trajectoryMetadata": { "rootConversationId": root_id }
            },
            d1_id: {
                "trajectoryId": "traj-d1",
                "createdTime": t1,
                "lastModifiedTime": t2,
                "summary": "DeepCoder subagent (>256 steps)",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "stepCount": 300,
                "trajectoryMetadata": {
                    "rootConversationId": root_id,
                    "parentConversationId": root_id,
                    "nestingDepth": 1
                }
            },
            d2_id: {
                "trajectoryId": "traj-d2",
                "createdTime": t2,
                "lastModifiedTime": t3,
                "summary": "Coordinator subagent",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "stepCount": 2,
                "trajectoryMetadata": {
                    "rootConversationId": root_id,
                    "parentConversationId": d1_id,
                    "nestingDepth": 2
                }
            },
            d3_id: {
                "trajectoryId": "traj-d3",
                "createdTime": t3,
                "lastModifiedTime": t5,
                "summary": "Worker subagent",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "stepCount": 2,
                "trajectoryMetadata": {
                    "rootConversationId": root_id,
                    "parentConversationId": d2_id,
                    "nestingDepth": 3
                }
            }
        }
    });
    let scan = scan_at(
        &client().unwrap(),
        port,
        "fixture-token",
        0,
        &summaries,
        None,
    )
    .await
    .unwrap();
    assert_eq!(scan.errors, 0);
    assert_eq!(scan.streams.len(), 1);
    assert!(
        scan.streams[0].events.is_empty(),
        "root must not emit completion while D1 (300 steps) -> D2 -> D3 has a RUNNING background command step"
    );
    assert_eq!(scan.streams[0].settled_count, 0);
    fail_children.store(true, std::sync::atomic::Ordering::Relaxed);
    let failed = scan_at(
        &client().unwrap(),
        port,
        "fixture-token",
        0,
        &summaries,
        None,
    )
    .await
    .unwrap();
    assert_eq!(failed.errors, 1);
    assert!(failed.streams.is_empty());
    task.abort();
}

#[tokio::test]
async fn incomplete_subagent_trajectory_is_not_terminal_evidence() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new()
        .post(format!("{SERVICE}GetCascadeTrajectory"), |_| async {
            TestHttpResponse::ok_json(json!({"numTotalSteps":2,"trajectory":{"steps":[{"type":"CORTEX_STEP_TYPE_SYSTEM_MESSAGE"}]}}))
        })
        .post(format!("{SERVICE}GetCascadeTrajectorySteps"), |_| async {
            TestHttpResponse::ok_json(json!({"steps":[]}))
        });
    let task = router.serve_on(listener).await;
    assert!(fetch_subagent_trajectory(
        &client().unwrap(),
        port,
        "fixture",
        "child",
        Some(&json!({"stepCount":2}))
    )
    .await
    .is_err());
    task.abort();
}

#[tokio::test]
async fn current_turn_inspects_nine_children_once_and_keeps_cycle_deduplication() {
    let root = "11111111-1111-4111-8111-111111111111";
    let children: Vec<_> = (1..=9)
        .map(|n| format!("22222222-2222-4222-8222-{n:012}"))
        .collect();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let observed = calls.clone();
    let child_ids = children.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new().post(format!("{SERVICE}GetCascadeTrajectory"), move |req| {
        let observed = observed.clone();
        let child_ids = child_ids.clone();
        async move {
            let body = req.json();
            let id = body["cascadeId"].as_str().unwrap();
            observed.lock().unwrap().push(id.to_owned());
            let invoke = |id: &str| json!({"type":"CORTEX_STEP_TYPE_GENERIC","status":"CORTEX_STEP_STATUS_DONE","generic":{"name":"invoke_subagent","output":format!("Created the following subagent:\n{{\"conversationId\":\"{id}\"}}")},"metadata":{"executionId":"fixture","createdAt":"2026-01-01T00:00:01Z"}});
            let mut steps = vec![json!({"type":"CORTEX_STEP_TYPE_USER_INPUT","status":"CORTEX_STEP_STATUS_DONE","metadata":{"executionId":"fixture","createdAt":"2026-01-01T00:00:00Z"}})];
            if id == root {
                steps.extend(child_ids.iter().map(|id| invoke(id)));
            } else {
                steps.push(invoke(root));
                steps.push(invoke(&child_ids[0]));
            }
            TestHttpResponse::ok_json(json!({"numTotalSteps":steps.len(),"trajectory":{"cascadeId":id,"trajectoryId":"fixture","steps":steps}}))
        }
    });
    let task = router.serve_on(listener).await;
    let summary = json!({"trajectoryId":"fixture","status":"CASCADE_RUN_STATUS_IDLE"});
    let result = load_trajectory_with_context(
        &client().unwrap(),
        port,
        "fixture-token",
        42,
        root,
        &summary,
        &serde_json::Map::new(),
        &BTreeMap::new(),
        BTreeMap::new(),
        jiff::Timestamp::now().as_millisecond(),
        true,
    )
    .await;
    task.abort();
    assert!(result.is_ok(), "{}", result.unwrap_err());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 10);
    for id in children {
        assert_eq!(calls.iter().filter(|call| **call == id).count(), 1);
    }
}

#[tokio::test]
async fn descendants_discovered_later_anchor_earlier_pending_work() {
    let root = "11111111-1111-4111-8111-111111111111";
    let first = "22222222-2222-4222-8222-222222222222";
    let second = "33333333-3333-4333-8333-333333333333";
    let missing = "44444444-4444-4444-8444-444444444444";
    let late = "55555555-5555-4555-8555-555555555555";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new().post(format!("{SERVICE}GetCascadeTrajectory"), move |req| async move {
        let body = req.json();
        let id = body["cascadeId"].as_str().unwrap();
        let children: &[&str] = if id == root { &[first, second] } else if id == first { &[missing] } else if id == second { &[late] } else { &[] };
        let mut steps = vec![json!({"type":"CORTEX_STEP_TYPE_USER_INPUT","status":"CORTEX_STEP_STATUS_DONE","metadata":{"executionId":"fixture","createdAt":"2026-01-01T00:00:00Z"}})];
        steps.extend(children.iter().map(|child| json!({"type":"CORTEX_STEP_TYPE_GENERIC","status":"CORTEX_STEP_STATUS_DONE","generic":{"name":"invoke_subagent","output":format!("Created the following subagent:\n{{\"conversationId\":\"{child}\"}}")},"metadata":{"executionId":"fixture","createdAt":"2026-01-01T00:00:01Z"}})));
        TestHttpResponse::ok_json(json!({"numTotalSteps":steps.len(),"trajectory":{"cascadeId":id,"trajectoryId":"fixture","steps":steps}}))
    });
    let task = router.serve_on(listener).await;
    let summaries = serde_json::Map::from_iter([(
        late.into(),
        json!({"parentConversationId":second,"status":"CASCADE_RUN_STATUS_IDLE","lastModifiedTime":"2026-01-01T00:04:59Z"}),
    )]);
    let now = agenthub_core::native_probe::timestamp(&json!("2026-01-01T00:05:00Z")).unwrap();
    let (_, context) = load_trajectory_with_context(
        &client().unwrap(),
        port,
        "fixture-token",
        42,
        root,
        &json!({"trajectoryId":"fixture","status":"CASCADE_RUN_STATUS_IDLE"}),
        &summaries,
        &index_children_by_parent(&summaries),
        BTreeMap::new(),
        now,
        true,
    )
    .await
    .unwrap();
    task.abort();
    assert!(
        context.subagents[first].unsettled_background,
        "the later descendant timestamp must be present when evaluating the earlier branch"
    );
    assert!(context.subagents[second].unsettled_background);
}

#[tokio::test]
async fn summary_parent_index_keeps_both_fields_and_excludes_settled_senders() {
    let root = "11111111-1111-4111-8111-111111111111";
    let child = "22222222-2222-4222-8222-222222222222";
    let direct = "33333333-3333-4333-8333-333333333333";
    let nested = "44444444-4444-4444-8444-444444444444";
    let settled = "55555555-5555-4555-8555-555555555555";
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = TestHttpRouter::new().post(format!("{SERVICE}GetCascadeTrajectory"), move |req| {
        let observed = observed.clone();
        async move {
            let body = req.json();
            let id = body["cascadeId"].as_str().unwrap();
            observed.lock().unwrap().push(id.to_owned());
            let mut steps = vec![json!({"type":"CORTEX_STEP_TYPE_USER_INPUT","status":"CORTEX_STEP_STATUS_DONE","metadata":{"executionId":"fixture","createdAt":"2026-01-01T00:00:00Z"}})];
            if id == root {
                steps.push(json!({"type":"CORTEX_STEP_TYPE_GENERIC","status":"CORTEX_STEP_STATUS_DONE","generic":{"name":"invoke_subagent","output":format!("Created the following subagent:\n{{\"conversationId\":\"{child}\"}}")},"metadata":{"executionId":"fixture","createdAt":"2026-01-01T00:00:01Z"}}));
            } else if id == child {
                steps.push(json!({"type":"CORTEX_STEP_TYPE_SYSTEM_MESSAGE","status":"CORTEX_STEP_STATUS_DONE","systemMessage":{"agentMessage":{"sender":settled}},"metadata":{"executionId":"fixture"}}));
            }
            TestHttpResponse::ok_json(json!({"numTotalSteps":steps.len(),"trajectory":{"cascadeId":id,"trajectoryId":"fixture","steps":steps}}))
        }
    });
    let task = router.serve_on(listener).await;
    let summaries = serde_json::Map::from_iter([
        (direct.into(), json!({"parentConversationId":child})),
        (
            nested.into(),
            json!({"trajectoryMetadata":{"parentConversationId":child}}),
        ),
        (settled.into(), json!({"parentConversationId":child})),
        // A cycle in summary metadata must not cause another request for root.
        (root.into(), json!({"parentConversationId":nested})),
    ]);
    let result = load_trajectory_with_context(
        &client().unwrap(),
        port,
        "fixture-token",
        0,
        root,
        &json!({"trajectoryId":"fixture"}),
        &summaries,
        &index_children_by_parent(&summaries),
        BTreeMap::new(),
        jiff::Timestamp::now().as_millisecond(),
        true,
    )
    .await;
    task.abort();
    result.unwrap();
    let mut calls = calls.lock().unwrap().clone();
    calls.sort();
    assert_eq!(calls, vec![root, child, direct, nested]);
}

#[test]
fn offline_hook_reads_again_until_the_stopped_conversation_is_on_disk() {
    use agenthub_core::native_probe::{NativeProvider, NativeTurnEvent};
    let stream = |events: Vec<NativeTurnEvent>, settled_count: u64| NativeStreamSnapshot {
        provider: NativeProvider::Antigravity,
        session_key: "fixture".into(),
        id: "fixture".into(),
        title: "Fixture".into(),
        identity: "cli:fixture".into(),
        record_count: 4,
        settled_count,
        events: events.into(),
    };
    let scan = |streams: Vec<NativeStreamSnapshot>, errors: usize| NativeScan {
        streams,
        errors,
        needs_followup: false,
    };
    // Stop ran before the store held the conversation, or while it was
    // being written: read again.
    assert!(!offline_target_settled(&scan(vec![], 0)));
    assert!(!offline_target_settled(&scan(vec![], 1)));
    assert!(!offline_target_settled(&scan(vec![stream(vec![], 2)], 0)));
    // The turn's event or a settled conversation ends the reads.
    assert!(offline_target_settled(&scan(vec![stream(vec![], 4)], 0)));
    let event = NativeTurnEvent {
        prompt_id: None,
        position: 4,
        turn_id: "turn".into(),
        kind: "completion".into(),
        body: "Fixture done".into(),
        timestamp_ms: 1,
        background: false,
    };
    assert!(offline_target_settled(&scan(
        vec![stream(vec![event], 2)],
        0
    )));
}

#[test]
fn a_held_completion_is_released_only_once_every_server_is_known_to_be_gone() {
    use agenthub_core::native_probe::{NativeProvider, NativeTurnEvent};
    let home = std::env::temp_dir().join(format!("agenthub-app-exit-{}", uuid::Uuid::new_v4()));
    let id = "a0000000-0000-4000-8000-000000000001";
    let turn = "b0000000-0000-4000-8000-000000000001";
    let database = home.join(format!("conversations/{id}.db"));
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let text = |tag: u8, value: &[u8]| [&[tag, value.len() as u8], value].concat();
    let conn = rusqlite::Connection::open(&database).unwrap();
    conn.execute_batch(
        "CREATE TABLE trajectory_meta (trajectory_id TEXT);
         INSERT INTO trajectory_meta VALUES ('fixture-trajectory');
         CREATE TABLE trajectory_metadata_blob (id TEXT, data BLOB);
         CREATE TABLE executor_metadata (idx INTEGER PRIMARY KEY, data BLOB);
         CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);
         INSERT INTO steps VALUES (0, 14, NULL), (1, 15, NULL);",
    )
    .unwrap();
    // Created 1970-01-01T00:02:00Z; the execution ended with step 1.
    conn.execute(
        "INSERT INTO trajectory_metadata_blob VALUES ('main', ?1)",
        [text(0x12, &[0x08, 120])],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO executor_metadata VALUES (0, ?1)",
        [[vec![0x18, 1], text(0x4a, turn.as_bytes())].concat()],
    )
    .unwrap();
    let mut delivery = NativeDelivery {
        event_key: String::new(),
        provider: NativeProvider::Antigravity,
        session_key: id.into(),
        thread_id: id.into(),
        title: "Fixture".into(),
        event: NativeTurnEvent {
            position: 2,
            turn_id: turn.into(),
            kind: "completion".into(),
            body: "started".into(),
            timestamp_ms: 121_000,
            prompt_id: None,
            background: true,
        },
    };
    let from_app = NativeStreamSnapshot {
        provider: NativeProvider::Antigravity,
        session_key: id.into(),
        id: id.into(),
        title: "Fixture".into(),
        identity: antigravity::identity(
            id,
            &json!({"trajectoryId":"fixture-trajectory","createdTime":"1970-01-01T00:02:00Z","trajectoryMetadata":{"rootConversationId":""}}),
        )
        .unwrap(),
        record_count: 2,
        settled_count: 2,
        events: vec![delivery.event.clone()].into(),
    };
    delivery.event_key = from_app.event_key(&delivery.event);

    let store = AntigravityPaths::offline(home.clone());
    let work = |running: Option<&[u32]>, answered: &[u32]| {
        let records = read_records_after_exit(
            &store,
            running.map(|pids| pids.iter().copied().collect()),
            &answered.iter().copied().collect(),
            &delivery,
        )
        .unwrap();
        work_after_exit(records.as_ref(), &delivery).unwrap()
    };
    // No process list, or a server that does not answer.
    assert_eq!(work(None, &[]), BackgroundWork::Unknown);
    assert_eq!(work(Some(&[7, 8]), &[8]), BackgroundWork::Unknown);
    // Gone, or replaced by one that does not have the conversation.
    assert_eq!(work(Some(&[]), &[]), BackgroundWork::Exited);
    assert_eq!(work(Some(&[8]), &[8]), BackgroundWork::Exited);
    conn.execute("INSERT INTO steps VALUES (2, 14, NULL)", [])
        .unwrap();
    assert_eq!(work(Some(&[]), &[]), BackgroundWork::Superseded);
    drop(conn);
    std::fs::remove_dir_all(home).unwrap();
}
