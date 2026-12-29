use super::*;

fn fixture_paths(root: &std::path::Path) -> UnifiedCleanupPaths {
    UnifiedCleanupPaths {
        codex: CodexPaths::new(root.join("codex")),
        antigravity: crate::antigravity::sessions::AntigravityPaths::offline(root.join("ag")),
        dsh: crate::dsh::DshPaths {
            home: root.join("dsh"),
        },
        claude: crate::claude::ClaudePaths {
            config: root.join("claude"),
            projects: root.join("claude/projects"),
        },
        grok: crate::grok::GrokPaths {
            home: root.join("grok"),
        },
        pi: crate::pi::PiPaths::at(root.join("pi")),
    }
}

fn execute(
    paths: &UnifiedCleanupPaths,
    request: UnifiedCleanupExecuteRequest,
) -> Result<UnifiedCleanupResult> {
    execute_unified_with_deleted_streams(paths, request).map(|(result, _)| result)
}

#[test]
fn unified_cleanup_recomputes_targets_preserves_non_empty_and_continues_after_failure() {
    use std::fs;
    let tmp =
        std::env::temp_dir().join(format!("agenthub-unified-cleanup-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&tmp).unwrap();

    let paths = fixture_paths(&tmp);
    let (claude, grok) = (&paths.claude, &paths.grok);
    for directory in [
        paths.codex.home.clone(),
        paths.antigravity.conversations_dir(),
        paths.antigravity.annotations_dir(),
        paths.dsh.home.clone(),
        claude.projects.join("proj"),
        grok.sessions().join("ws"),
    ] {
        fs::create_dir_all(directory).unwrap();
    }

    // Seed 1 empty Claude session + 1 non-empty Claude session
    let claude_empty_id = "11111111-1111-4111-8111-111111111111";
    let claude_active_id = "22222222-2222-4222-8222-222222222222";
    let claude_empty_file = claude
        .projects
        .join("proj")
        .join(format!("{claude_empty_id}.jsonl"));
    let claude_active_file = claude
        .projects
        .join("proj")
        .join(format!("{claude_active_id}.jsonl"));
    fs::write(&claude_empty_file, "").unwrap();
    fs::write(
        &claude_active_file,
        concat!(
            "{\"type\":\"user\",\"uuid\":\"u1\",\"sessionId\":\"22222222-2222-4222-8222-222222222222\",\"timestamp\":\"2026-10-29T00:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"a1\",\"parentUuid\":\"u1\",\"sessionId\":\"22222222-2222-4222-8222-222222222222\",\"timestamp\":\"2026-10-29T00:00:01Z\",\"message\":{\"role\":\"assistant\",\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"world\"}]}}\n"
        ),
    )
    .unwrap();

    // Seed 1 empty Grok session + 1 non-empty Grok session
    let grok_empty_id = "33333333-3333-4333-8333-333333333333";
    let grok_active_id = "44444444-4444-4444-8444-444444444444";
    let grok_empty_dir = grok.sessions().join("ws").join(grok_empty_id);
    let grok_active_dir = grok.sessions().join("ws").join(grok_active_id);
    fs::create_dir_all(&grok_empty_dir).unwrap();
    fs::create_dir_all(&grok_active_dir).unwrap();
    fs::write(
        grok_empty_dir.join("summary.json"),
        serde_json::json!({"info":{"id":grok_empty_id,"cwd":"/work"},"generated_title":"Empty Grok","num_messages":0}).to_string(),
    )
    .unwrap();
    fs::write(grok_empty_dir.join("updates.jsonl"), "").unwrap();
    fs::write(
        grok_active_dir.join("summary.json"),
        serde_json::json!({"info":{"id":grok_active_id,"cwd":"/work"},"generated_title":"Active Grok","num_messages":2}).to_string(),
    )
    .unwrap();
    fs::write(
        grok_active_dir.join("updates.jsonl"),
        "{\"timestamp\":\"2026-10-29T00:00:00Z\",\"sessionUpdate\":\"user_message_chunk\",\"messageId\":\"m1\",\"content\":{\"text\":\"hi\"}}\n",
    )
    .unwrap();

    let plan = dry_run_unified_with_capability(&paths, &Default::default()).unwrap();
    let ag = plan
        .scopes
        .iter()
        .find(|s| s.scope == "antigravity_archived")
        .unwrap();
    assert!(ag.supported && ag.scanned);
    assert_eq!(plan.total_deletable, 2);
    let preview_targets: Vec<UnifiedCleanupTargetSelection> = plan
        .scopes
        .iter()
        .flat_map(|s| {
            s.candidates
                .iter()
                .filter(|c| c.blocked_reason.is_none())
                .map(move |c| UnifiedCleanupTargetSelection {
                    scope: s.scope.clone(),
                    id: c.id.clone(),
                    fingerprint: c.fingerprint.clone(),
                })
        })
        .collect();
    assert_eq!(preview_targets.len(), 2);
    assert!(preview_targets
        .iter()
        .all(|t| t.fingerprint.as_deref().is_some_and(|fp| !fp.is_empty())));

    // Unconfirmed or targetless execute must fail closed.
    assert!(execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: false,
            scopes: vec!["claude_empty".into()],
            targets: preview_targets.clone(),
        },
    )
    .is_err());
    assert!(execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["claude_empty".into()],
            targets: Vec::new(),
        },
    )
    .is_err());

    // Out-of-bounds / path-traversal target ID must fail closed immediately.
    assert!(execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["grok_empty".into()],
            targets: vec![UnifiedCleanupTargetSelection {
                scope: "grok_empty".into(),
                id: "../escape".into(),
                fingerprint: Some("forged".into()),
            }],
        },
    )
    .is_err());

    // Seed a brand-new empty Grok session AFTER preview: intersection must NOT delete it!
    let late_grok_id = "55555555-5555-4555-8555-555555555555";
    let late_grok_dir = paths.grok.sessions().join("ws").join(late_grok_id);
    fs::create_dir_all(&late_grok_dir).unwrap();
    fs::write(
        late_grok_dir.join("summary.json"),
        serde_json::json!({"info":{"id":late_grok_id,"cwd":"/work"},"generated_title":"Late Empty Grok","num_messages":0}).to_string(),
    )
    .unwrap();
    fs::write(late_grok_dir.join("updates.jsonl"), "").unwrap();

    // Fingerprint mismatch must skip without deleting the modified session.
    let mut stale_fp_targets = preview_targets.clone();
    for t in &mut stale_fp_targets {
        if t.scope == "grok_empty" {
            t.fingerprint = Some("stale-fingerprint".into());
        }
    }
    let skipped_res = execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["grok_empty".into()],
            targets: stale_fp_targets,
        },
    )
    .unwrap();
    assert_eq!(skipped_res.deleted_count, 0);
    assert_eq!(skipped_res.skipped_count, 1);
    assert!(grok_empty_dir.exists());

    // A failed Claude target does not prevent the independent Grok deletion.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let claude_proj = paths.claude.projects.join("proj");
        fs::set_permissions(&claude_proj, fs::Permissions::from_mode(0o555)).unwrap();
        let stopped = execute(
            &paths,
            UnifiedCleanupExecuteRequest {
                confirmed: true,
                scopes: vec!["claude_empty".into(), "grok_empty".into()],
                targets: preview_targets.clone(),
            },
        )
        .unwrap();
        fs::set_permissions(&claude_proj, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(stopped.failed_count, 1);
        assert!(
            !grok_empty_dir.exists(),
            "independent scope continues after earlier scope failure"
        );
    }

    // Recreate the same fixture and refresh only its fingerprint for a second independent request.
    fs::create_dir_all(&grok_empty_dir).unwrap();
    fs::write(
        grok_empty_dir.join("summary.json"),
        serde_json::json!({"info":{"id":grok_empty_id,"cwd":"/work"},"num_messages":0}).to_string(),
    )
    .unwrap();
    fs::write(grok_empty_dir.join("updates.jsonl"), "").unwrap();
    let refreshed = crate::grok::find_empty_inactive_sessions(&paths.grok).unwrap();
    let mut preview_targets = preview_targets;
    for target in &mut preview_targets {
        if target.id == grok_empty_id {
            target.fingerprint = Some(
                refreshed
                    .iter()
                    .find(|(s, _, _)| s.id == grok_empty_id)
                    .unwrap()
                    .1
                    .clone(),
            );
        }
    }

    // Normal confirmed execution cleans ONLY previewed targets while preserving late & active sessions.
    let ok = execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["claude_empty".into(), "grok_empty".into()],
            targets: preview_targets,
        },
    )
    .unwrap();
    assert_eq!(ok.deleted_count, 2);
    assert!(!claude_empty_file.exists());
    assert!(!grok_empty_dir.exists());
    assert!(
        late_grok_dir.exists(),
        "session created after preview must not be deleted"
    );
    assert!(claude_active_file.exists());
    assert!(grok_active_dir.exists());

    // A running Codex target fails while another confirmed target is deleted.
    fs::create_dir_all(paths.codex.sessions_dir()).unwrap();
    fs::write(paths.codex.session_index(), b"").unwrap();
    let conn = rusqlite::Connection::open(paths.codex.state_db()).unwrap();
    conn.execute_batch(
        "CREATE TABLE threads(
            id TEXT PRIMARY KEY,
            rollout_path TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            source TEXT NOT NULL,
            thread_source TEXT NOT NULL,
            parent_thread_id TEXT,
            has_user_event INTEGER NOT NULL,
            first_user_message TEXT NOT NULL,
            preview TEXT NOT NULL,
            cwd TEXT NOT NULL,
            title TEXT NOT NULL,
            archived INTEGER NOT NULL DEFAULT 0,
            archived_at INTEGER,
            status TEXT
        );",
    )
    .unwrap();
    let h1 = "66666666-6666-4666-8666-666666666666";
    let h2 = "77777777-7777-4777-8777-777777777777";
    let h_late = "88888888-8888-4888-8888-888888888888";
    for (id, status) in [(h1, "running"), (h2, "completed")] {
        let r = paths
            .codex
            .sessions_dir()
            .join(format!("rollout-{id}.jsonl"));
        fs::write(&r, "{}\n").unwrap();
        conn.execute(
            "INSERT INTO threads VALUES(?1, ?2, 1, 10, 'codex', 'subagent', NULL, 1, 'u', 'u', '/tmp', ?1, 0, NULL, ?3)",
            (id, r.display().to_string(), status),
        )
        .unwrap();
    }
    let codex_plan = crate::archive::hidden_delete_plan_with_work(
        &paths.codex,
        &crate::scan_work::ScanWork::default(),
    )
    .unwrap();
    let hidden_targets: Vec<UnifiedCleanupTargetSelection> = codex_plan
        .candidates
        .iter()
        .map(|c| UnifiedCleanupTargetSelection {
            scope: "codex_hidden".into(),
            id: c.id.clone(),
            fingerprint: c.fingerprint.clone(),
        })
        .collect();
    assert_eq!(hidden_targets.len(), 2);

    // Add unpreviewed hidden thread h_late after preview
    let r_late = paths
        .codex
        .sessions_dir()
        .join(format!("rollout-{h_late}.jsonl"));
    fs::write(&r_late, "{}\n").unwrap();
    conn.execute(
        "INSERT INTO threads VALUES(?1, ?2, 1, 20, 'codex', 'subagent', NULL, 1, 'u', 'u', '/tmp', ?1, 0, NULL, 'completed')",
        (h_late, r_late.display().to_string()),
    )
    .unwrap();

    // Running target h1 stops execution before h2 is deleted!
    let running_stop = execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["codex_hidden".into()],
            targets: hidden_targets.clone(),
        },
    )
    .unwrap();
    assert_eq!(running_stop.failed_count, 1);
    assert_eq!(running_stop.deleted_count, 1);
    assert!(!paths
        .codex
        .sessions_dir()
        .join(format!("rollout-{h2}.jsonl"))
        .exists());

    // Changed and already deleted targets are skipped; late archived threads remain untouched.
    conn.execute(
        "UPDATE threads SET status='completed', updated_at=99 WHERE id=?1",
        [h1],
    )
    .unwrap();
    let after_stop = execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["codex_hidden".into()],
            targets: hidden_targets,
        },
    )
    .unwrap();
    assert_eq!(after_stop.skipped_count, 2);
    assert_eq!(after_stop.deleted_count, 0);
    assert!(paths
        .codex
        .sessions_dir()
        .join(format!("rollout-{h1}.jsonl"))
        .exists());
    assert!(!paths
        .codex
        .sessions_dir()
        .join(format!("rollout-{h2}.jsonl"))
        .exists());
    assert!(r_late.exists());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn grok_cleanup_reports_unknown_ownership_as_failure() {
    let root = std::env::temp_dir().join(format!(
        "agenthub-cleanup-ownership-{}",
        uuid::Uuid::new_v4()
    ));
    let paths = fixture_paths(&root);
    let grok = &paths.grok;
    let id = "11111111-1111-4111-8111-111111111111";
    let session = grok.sessions().join("fixture").join(id);
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(
        session.join("summary.json"),
        serde_json::json!({"info":{"id":id,"cwd":"/fixture"},"num_messages":0}).to_string(),
    )
    .unwrap();
    std::fs::write(session.join("updates.jsonl"), "").unwrap();
    std::fs::write(grok.home.join("active_sessions.json"), "{}").unwrap();
    let candidates = crate::grok::find_empty_inactive_sessions(grok).unwrap();
    assert_eq!(candidates.len(), 1);
    std::fs::write(grok.home.join("active_sessions.json"), "invalid").unwrap();
    let target = UnifiedCleanupTargetSelection {
        scope: "grok_empty".into(),
        id: id.into(),
        fingerprint: Some(candidates[0].1.clone()),
    };
    let result = execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: Vec::new(),
            targets: vec![target],
        },
    )
    .unwrap();
    assert_eq!(
        (
            result.failed_count,
            result.skipped_count,
            result.deleted_count
        ),
        (1, 0, 0)
    );
    assert!(session.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn linux_unified_cleanup_supports_archived_antigravity_cli_sessions() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!(
        "agenthub-linux-ag-cleanup-{}",
        uuid::Uuid::new_v4()
    ));
    let ag = crate::antigravity::sessions::AntigravityPaths::offline_user_home(&tmp);
    let cli_home = ag.cli_home.as_ref().unwrap().clone();
    fs::create_dir_all(cli_home.join("conversations")).unwrap();
    fs::create_dir_all(cli_home.join("annotations")).unwrap();
    let archived_id = uuid::Uuid::new_v4().to_string();
    let active_id = uuid::Uuid::new_v4().to_string();
    for id in [&archived_id, &active_id] {
        fs::write(
            cli_home.join("conversations").join(format!("{id}.db")),
            b"cli-sqlite-fixture",
        )
        .unwrap();
    }
    let conn = rusqlite::Connection::open(cli_home.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT,
            preview TEXT,
            step_count INTEGER,
            last_modified_time TEXT,
            workspace_uris TEXT,
            parent_conversation_id TEXT,
            nesting_depth INTEGER
        );
        CREATE VIRTUAL TABLE conversations_fts USING fts5(
            conversation_id UNINDEXED,
            chunk_index UNINDEXED,
            archived UNINDEXED,
            title
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1, 'CLI 已归档', '', 2, '2026-10-29T00:00:00Z', '', '', 0), (?2, 'CLI 活跃', '', 1, '2026-10-29T00:01:00Z', '', '', 0)",
        rusqlite::params![archived_id, active_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversations_fts VALUES (?1, -1, 1, 'CLI 已归档'), (?2, -1, 0, 'CLI 活跃')",
        rusqlite::params![archived_id, active_id],
    )
    .unwrap();
    drop(conn);

    let paths = UnifiedCleanupPaths {
        antigravity: ag,
        ..fixture_paths(&tmp)
    };
    let plan = dry_run_unified_with_capability(&paths, &Default::default()).unwrap();
    let ag_scope = plan
        .scopes
        .iter()
        .find(|s| s.scope == "antigravity_archived")
        .unwrap();
    assert!(ag_scope.supported && ag_scope.scanned);
    assert_eq!(ag_scope.candidates.len(), 1);
    assert_eq!(ag_scope.candidates[0].id, archived_id);

    let exec = execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["antigravity_archived".into()],
            targets: vec![UnifiedCleanupTargetSelection {
                scope: "antigravity_archived".into(),
                id: archived_id.clone(),
                fingerprint: ag_scope.candidates[0].fingerprint.clone(),
            }],
        },
    )
    .unwrap();
    assert_eq!(exec.deleted_count, 1);
    assert_eq!(exec.failed_count, 0);
    assert!(!cli_home
        .join("conversations")
        .join(format!("{archived_id}.db"))
        .exists());
    assert!(cli_home
        .join("conversations")
        .join(format!("{active_id}.db"))
        .exists());
    let _ = fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn antigravity_unified_cleanup_includes_verified_orphan_subagents_and_skips_locked() {
    use std::fs::{self, OpenOptions};
    use std::os::unix::io::AsRawFd;

    let tmp =
        std::env::temp_dir().join(format!("agenthub-ag-orphan-clean-{}", uuid::Uuid::new_v4()));
    let ag_home = tmp.join("ag");
    for d in ["conversations", "brain", "presence"] {
        fs::create_dir_all(ag_home.join(d)).unwrap();
    }
    let deleted_root = uuid::Uuid::new_v4().to_string();
    let orphan_l1 = uuid::Uuid::new_v4().to_string();
    let orphan_l2 = uuid::Uuid::new_v4().to_string();
    let locked_orphan = uuid::Uuid::new_v4().to_string();
    let live_root = uuid::Uuid::new_v4().to_string();
    let live_child = uuid::Uuid::new_v4().to_string();

    for cid in [
        &orphan_l1,
        &orphan_l2,
        &locked_orphan,
        &live_root,
        &live_child,
    ] {
        fs::write(
            ag_home.join("conversations").join(format!("{cid}.db")),
            b"orphan-bytes",
        )
        .unwrap();
    }
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(
            ag_home
                .join("presence")
                .join(format!("{locked_orphan}.lock")),
        )
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );

    let conn = rusqlite::Connection::open(ag_home.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT, preview TEXT, step_count INTEGER,
            last_modified_time TEXT, workspace_uris TEXT,
            status TEXT, parent_conversation_id TEXT,
            nesting_depth INTEGER, not_fully_idle NUMERIC
        );
        CREATE TABLE conversation_parents (
            conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries VALUES \
         (?1, '孤立一层', '', 1, '2026-11-24T00:00:00Z', '', 'CASCADE_RUN_STATUS_IDLE', ?2, 1, 0), \
         (?3, '孤立二层', '', 1, '2026-11-24T00:00:01Z', '', 'CASCADE_RUN_STATUS_IDLE', ?1, 2, 0), \
         (?4, '占用中孤立子代理', '', 1, '2026-11-24T00:00:02Z', '', 'CASCADE_RUN_STATUS_IDLE', ?2, 1, 0), \
         (?5, '正常根会话', '', 1, '2026-11-24T00:00:03Z', '', 'CASCADE_RUN_STATUS_IDLE', '', 0, 0), \
         (?6, '正常子会话', '', 1, '2026-11-24T00:00:04Z', '', 'CASCADE_RUN_STATUS_IDLE', ?5, 1, 0)",
        rusqlite::params![orphan_l1, deleted_root, orphan_l2, locked_orphan, live_root, live_child],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_parents VALUES (?1, ?2), (?3, ?1), (?4, ?2), (?5, ?6)",
        rusqlite::params![
            orphan_l1,
            deleted_root,
            orphan_l2,
            locked_orphan,
            live_child,
            live_root
        ],
    )
    .unwrap();
    drop(conn);

    let paths = fixture_paths(&tmp);
    let plan = dry_run_unified_with_capability(&paths, &Default::default()).unwrap();
    let ag_scope = plan
        .scopes
        .iter()
        .find(|s| s.scope == "antigravity_archived")
        .unwrap();
    assert_eq!(ag_scope.label, "Antigravity 已归档与孤立子会话");
    // Only orphan_l1 (cascading orphan_l2) is eligible; locked_orphan and live_child are excluded!
    assert_eq!(ag_scope.candidates.len(), 1);
    assert_eq!(ag_scope.candidates[0].id, orphan_l1);
    assert!(ag_scope.candidates[0].title.contains("孤立子会话 ←"));
    assert_eq!(
        ag_scope.candidates[0].estimated_bytes,
        (b"orphan-bytes".len() * 2) as u64
    );

    let exec = execute(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: vec!["antigravity_archived".into()],
            targets: vec![UnifiedCleanupTargetSelection {
                scope: "antigravity_archived".into(),
                id: orphan_l1.clone(),
                fingerprint: ag_scope.candidates[0].fingerprint.clone(),
            }],
        },
    )
    .unwrap();
    assert_eq!(exec.deleted_count, 1);
    assert_eq!(exec.failed_count, 0);
    assert!(!ag_home
        .join("conversations")
        .join(format!("{orphan_l1}.db"))
        .exists());
    assert!(!ag_home
        .join("conversations")
        .join(format!("{orphan_l2}.db"))
        .exists());
    assert!(ag_home
        .join("conversations")
        .join(format!("{locked_orphan}.db"))
        .exists());
    assert!(ag_home
        .join("conversations")
        .join(format!("{live_child}.db"))
        .exists());

    unsafe {
        let _ = libc::flock(lock_file.as_raw_fd(), libc::LOCK_UN);
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn pi_empty_cleanup_deletes_only_previewed_unoccupied_empty_sessions() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!("agenthub-pi-cleanup-{}", uuid::Uuid::new_v4()));
    let paths = fixture_paths(&tmp);
    let cwd = "/Users/example/project";
    let empty_key = "--Users-example-project--/empty.jsonl";
    let talked_key = "--Users-example-project--/talked.jsonl";
    let header = |id: &str| {
        serde_json::json!({"type": "session", "version": 3, "id": id,
                           "timestamp": "2026-01-01T00:00:00.000Z", "cwd": cwd})
    };
    fs::create_dir_all(paths.pi.sessions.join("--Users-example-project--")).unwrap();
    fs::write(
        paths.pi.sessions.join(empty_key),
        format!("{}\n", header("empty")),
    )
    .unwrap();
    fs::write(
        paths.pi.sessions.join(talked_key),
        format!(
            "{}\n{}\n",
            header("talked"),
            serde_json::json!({"type": "message", "id": "u1", "parentId": null,
                               "timestamp": "2026-01-01T00:00:01.000Z",
                               "message": {"role": "user", "content": "hello"}})
        ),
    )
    .unwrap();
    let bytes = fs::metadata(paths.pi.sessions.join(empty_key))
        .unwrap()
        .len();

    // An App before v2.1.44 sends no request: it never sees `pi_empty`, so
    // it cannot select and delete a scope it does not show.
    let legacy = dry_run_unified_with_capability(&paths, &Default::default()).unwrap();
    assert_eq!(
        legacy
            .scopes
            .iter()
            .map(|s| s.scope.as_str())
            .collect::<Vec<_>>(),
        [
            "codex_archived",
            "codex_hidden",
            "antigravity_archived",
            "dsh_archived",
            "claude_empty",
            "grok_empty",
        ]
    );
    let unknown = UnifiedCleanupDryRunRequest {
        scopes: Some(vec!["pi_empty".into(), "example_scope".into()]),
    };
    assert!(dry_run_unified_with_capability(&paths, &unknown).is_err());
    // Named scopes come back in their usual order.
    let named = UnifiedCleanupDryRunRequest {
        scopes: Some(vec!["pi_empty".into(), "grok_empty".into()]),
    };
    assert_eq!(
        dry_run_unified_with_capability(&paths, &named)
            .unwrap()
            .scopes
            .iter()
            .map(|s| s.scope.as_str())
            .collect::<Vec<_>>(),
        ["grok_empty", "pi_empty"]
    );
    let plan = dry_run_unified_with_capability(&paths, &named).unwrap();
    let scope = plan
        .scopes
        .iter()
        .find(|scope| scope.scope == "pi_empty")
        .unwrap();
    assert_eq!(
        (scope.provider.as_str(), scope.label.as_str()),
        ("pi", "Pi 空残余会话")
    );
    assert_eq!(
        (
            scope.candidate_count,
            scope.deletable_count,
            scope.estimated_bytes
        ),
        (1, 1, bytes)
    );
    assert_eq!(scope.candidates[0].id, empty_key);
    let fingerprint = scope.candidates[0].fingerprint.clone();
    assert!(fingerprint.is_some());

    let execute = |id: &str, fingerprint: Option<String>| {
        execute(
            &paths,
            UnifiedCleanupExecuteRequest {
                confirmed: true,
                scopes: vec!["pi_empty".into()],
                targets: vec![UnifiedCleanupTargetSelection {
                    scope: "pi_empty".into(),
                    id: id.into(),
                    fingerprint,
                }],
            },
        )
    };
    let counts = |result: &UnifiedCleanupResult| {
        (
            result.deleted_count,
            result.skipped_count,
            result.failed_count,
        )
    };

    // Only keys shaped like a Pi session file reach the provider.
    for forged in [
        "../escape.jsonl",
        "/absolute/session.jsonl",
        "a/b/c.jsonl",
        "plain-id",
        "--project--/notes.txt",
    ] {
        let error = execute(forged, Some("forged".into())).unwrap_err();
        assert!(error.to_string().contains("非法"), "{forged}: {error}");
    }
    // A session with a conversation is not a candidate, whatever the request says.
    assert_eq!(
        counts(&execute(talked_key, Some("forged".into())).unwrap()),
        (0, 1, 0)
    );
    assert_eq!(
        counts(&execute(empty_key, Some("stale".into())).unwrap()),
        (0, 1, 0)
    );
    assert_eq!(counts(&execute(empty_key, None).unwrap()), (0, 1, 0));

    // A Pi process that may have resumed the file since the preview blocks it.
    crate::pi::activity::test_processes(Some(vec![crate::pi::activity::PiProcess {
        pid: 4242,
        started_ms: Some(jiff::Timestamp::now().as_millisecond() + 60_000),
        cwd: Some(cwd.into()),
        named: true,
    }]));
    let blocked = execute(empty_key, fingerprint.clone()).unwrap();
    assert_eq!(counts(&blocked), (0, 0, 1));
    assert!(blocked.scopes[0].issues[0].contains("Pi 进程"));
    assert!(paths.pi.sessions.join(empty_key).exists());
    crate::pi::activity::test_processes(Some(Vec::new()));

    let (done, streams) = execute_unified_with_deleted_streams(
        &paths,
        UnifiedCleanupExecuteRequest {
            confirmed: true,
            scopes: Vec::new(),
            targets: vec![UnifiedCleanupTargetSelection {
                scope: "pi_empty".into(),
                id: empty_key.into(),
                fingerprint: fingerprint.clone(),
            }],
        },
    )
    .unwrap();
    assert_eq!(counts(&done), (1, 0, 0));
    assert_eq!(done.deleted_bytes, bytes);
    assert_eq!(
        streams,
        [(
            crate::native_probe::NativeProvider::Pi,
            vec![empty_key.to_owned()]
        )]
    );
    assert!(!paths.pi.sessions.join(empty_key).exists());
    assert!(paths.pi.sessions.join(talked_key).exists());

    // Confirming a file that is already gone completes; a file that only
    // cannot be examined does not.
    let gone = execute(empty_key, fingerprint.clone()).unwrap();
    assert_eq!((counts(&gone), gone.deleted_bytes), ((1, 0, 0), 0));
    let project = paths.pi.sessions.join("--Users-example-project--");
    fs::rename(&project, tmp.join("moved")).unwrap();
    fs::write(&project, "").unwrap();
    assert_eq!(
        counts(&execute(empty_key, fingerprint).unwrap()).0,
        0,
        "the project path is not a directory"
    );
    let _ = fs::remove_dir_all(&tmp);
}
