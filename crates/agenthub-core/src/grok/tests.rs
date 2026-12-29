use super::*;

#[cfg(unix)]
fn native_fixture(script: &str) -> (GrokPaths, GrokSessionSummary, PathBuf) {
    let (paths, id, _) = fixture();
    let mut session = resolve_session(&paths, &id).unwrap();
    session.cwd = paths.home.to_string_lossy().into_owned();
    let executable = paths.home.join("fake-grok");
    crate::write_executable_fixture(&executable, script);
    (paths, session, executable)
}

#[cfg(unix)]
#[tokio::test]
async fn grok_native_rename_uses_only_fixed_protocol_and_correlates_responses() {
    let (paths, session, executable) = native_fixture(
        r#"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = agent ] && [ "$2" = stdio ] || exit 2
IFS= read -r request
printf '%s\n' "$request" >> "$GROK_HOME/requests.jsonl"
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{}}' '{"jsonrpc":"2.0","id":99,"result":{}}' '{"jsonrpc":"2.0","id":1,"result":{}}'
IFS= read -r request
printf '%s\n' "$request" >> "$GROK_HOME/requests.jsonl"
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{}}'
"#,
    );
    rename_native(
        &executable,
        &paths,
        &session,
        "A quoted \"title\"",
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let requests: Vec<Value> = fs::read_to_string(paths.home.join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["method"], "initialize");
    assert_eq!(requests[1]["method"], "_x.ai/session/rename");
    assert_eq!(
        requests[1]["params"],
        serde_json::json!({"sessionId":session.id,"cwd":session.cwd,"title":"A quoted \"title\""})
    );
    assert_eq!(
        resolve_session(&paths, &session.id).unwrap().title,
        "Original"
    );
    fs::remove_dir_all(paths.home).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn grok_native_rename_failure_does_not_modify_session_files() {
    for response in ["not-json", r#"{"id":1,"error":{"code":-1}}"#, r#"{"id":1}"#] {
        let script = format!(
            "#!/bin/sh\nread -r request\nprintf '%s\\n' '{}'\n",
            response
        );
        let (paths, session, executable) = native_fixture(&script);
        let before = directory_snapshot(&session.path).unwrap();
        assert!(rename_native(
            &executable,
            &paths,
            &session,
            "New title",
            Duration::from_secs(2)
        )
        .await
        .is_err());
        assert_eq!(directory_snapshot(&session.path).unwrap(), before);
        fs::remove_dir_all(paths.home).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn grok_native_rename_timeout_reaps_the_child() {
    let (paths, session, executable) = native_fixture("#!/bin/sh\nprintf '%s' $$ > \"$GROK_HOME/pid\"\nwhile read -r request; do read -r next; done\n");
    let error = rename_native(
        &executable,
        &paths,
        &session,
        "New title",
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("result unknown"), "{error:#}");
    let pid = fs::read_to_string(paths.home.join("pid")).unwrap();
    let status = std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    fs::remove_dir_all(paths.home).unwrap();
}

pub(super) fn fixture() -> (GrokPaths, String, PathBuf) {
    let home = std::env::temp_dir().join(format!("agenthub-grok-{}", uuid::Uuid::new_v4()));
    let id = uuid::Uuid::new_v4().to_string();
    let path = home.join("sessions/%2Fwork").join(&id);
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("summary.json"),
        serde_json::to_vec(&serde_json::json!({
            "info": {"id": id, "cwd": "/work"}, "generated_title": "Original", "num_messages": 3
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(path.join("updates.jsonl"), "").unwrap();
    fs::write(home.join("active_sessions.json"), "{}").unwrap();
    (GrokPaths { home }, id, path)
}

#[test]
fn lists_sort_by_conversation_time_for_updates_and_native_history() {
    use std::io::Write;
    let (paths, first_id, first) = fixture();
    let second_id = uuid::Uuid::new_v4().to_string();
    let second = first.parent().unwrap().join(&second_id);
    fs::create_dir_all(&second).unwrap();
    // A session without summary metadata can still be ordered from its native messages.
    fs::write(second.join("chat_history.jsonl"), format!("{}\n", serde_json::json!({"type":"assistant","timestamp":"2026-10-01T04:00:00Z","content":"Fixture answer"}))).unwrap();
    let updates = first.join("updates.jsonl");
    let message = |kind: &str, time: &str| serde_json::json!({"timestamp":time,"params":{"update":{"sessionUpdate":kind,"content":{"text":"Fixture request"}}}});
    fs::write(
        &updates,
        format!(
            "{}\n{}\n",
            message("user_message_chunk", "2026-10-01T11:00:00+08:00"),
            message("tool_call", "2026-12-01T00:00:00Z")
        ),
    )
    .unwrap();
    let mut metadata: Value =
        serde_json::from_slice(&fs::read(first.join("summary.json")).unwrap()).unwrap();
    metadata["updated_at"] = serde_json::json!("2026-12-02T00:00:00Z");
    fs::write(first.join("summary.json"), metadata.to_string()).unwrap();
    assert_eq!(
        list_grok_sessions(&paths, 1, None).unwrap()[0].id,
        second_id
    );
    let reads = HISTORY_READS.with(|count| count.get());
    list_grok_sessions(&paths, 1, None).unwrap();
    assert_eq!(HISTORY_READS.with(|count| count.get()), reads);
    let mut file = fs::OpenOptions::new().append(true).open(&updates).unwrap();
    writeln!(
        file,
        "{}",
        message("agent_message_chunk", "2026-10-01T05:00:00Z")
    )
    .unwrap();
    let latest = list_grok_sessions(&paths, 1, None).unwrap();
    assert_eq!(latest[0].id, first_id);
    assert_eq!(
        latest[0].updated_at.as_deref(),
        Some("2026-10-01T05:00:00Z")
    );
    assert_eq!(
        grok_session_page(&paths, &first_id, None, None, None, None)
            .unwrap()
            .summary
            .updated_at,
        latest[0].updated_at
    );
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_history_cache_reuses_unchanged_files_and_invalidates_updates() {
    let (paths, id, path) = fixture();
    HISTORY_READS.with(|reads| reads.set(0));
    assert!(grok_session_page(&paths, &id, None, None, None, None)
        .unwrap()
        .events
        .is_empty());
    assert!(grok_session_page(&paths, &id, None, None, None, None)
        .unwrap()
        .events
        .is_empty());
    HISTORY_READS.with(|reads| assert_eq!(reads.get(), 1));
    fs::write(path.join("updates.jsonl"), "{\"params\":{\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"text\":\"Final answer\"}}}}\n").unwrap();
    assert_eq!(
        grok_session_page(&paths, &id, None, None, None, None)
            .unwrap()
            .events[0]
            .text
            .as_deref(),
        Some("Final answer")
    );
    HISTORY_READS.with(|reads| assert_eq!(reads.get(), 2));
    fs::remove_dir_all(&paths.home).unwrap();
    assert!(grok_session_page(&paths, &id, None, None, None, None).is_err());
}

#[test]
fn grok_cached_tool_and_user_chunk_snapshots_remain_stable_after_append_updates() {
    use base64::Engine as _;

    let (paths, id, path) = fixture();
    let history = path.join("updates.jsonl");
    let attachment_path = paths.home.join("attachment.png");
    let attachment = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aN1cAAAAASUVORK5CYII=")
        .unwrap();
    fs::write(&attachment_path, attachment).unwrap();
    let initial = [
        serde_json::json!({"params":{"update":{"sessionUpdate":"tool_call","title":"Open file","toolCallId":"call-1"}}}),
        serde_json::json!({"params":{"update":{"sessionUpdate":"user_message_chunk","promptId":"prompt-1","content":[{"type":"text","text":"Inspect "},{"type":"local_image","path":attachment_path.to_string_lossy().into_owned()}]}}}),
    ];
    fs::write(
        &history,
        initial
            .iter()
            .map(|record| record.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    let previous = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(previous.events.len(), 2);
    assert_eq!(previous.events[0].text.as_deref(), Some("Open file"));
    assert_eq!(previous.events[1].text.as_deref(), Some("Inspect "));
    let previous_user = previous.events[1].user_message.as_ref().unwrap();
    assert_eq!(previous_user.attachments.len(), 1);
    let previous_attachment = &previous_user.attachments[0];
    assert_eq!(previous_attachment.reason, None);
    assert_eq!(
        previous_user
            .read_attachment(&previous_attachment.id)
            .unwrap()
            .mime_type,
        "image/png"
    );

    let appended = [
        serde_json::json!({"params":{"update":{"sessionUpdate":"user_message_chunk","promptId":"prompt-1","content":{"type":"text","text":"the file"}}}}),
        serde_json::json!({"params":{"update":{"sessionUpdate":"tool_call_update","title":"Open file.txt","toolCallId":"call-1","status":"completed"}}}),
    ];
    fs::remove_file(&attachment_path).unwrap();
    let appended_text = appended
        .iter()
        .map(|record| record.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut file = fs::OpenOptions::new().append(true).open(&history).unwrap();
    std::io::Write::write_all(&mut file, appended_text.as_bytes()).unwrap();
    drop(file);

    let latest = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(previous.events[0].text.as_deref(), Some("Open file"));
    assert_eq!(previous.events[0].status, None);
    assert_eq!(previous.events[1].text.as_deref(), Some("Inspect "));
    assert_eq!(
        previous.events[1].user_message.as_ref().unwrap().text,
        "Inspect "
    );
    assert_eq!(latest.events[0].text.as_deref(), Some("Open file.txt"));
    assert_eq!(latest.events[0].status.as_deref(), Some("completed"));
    assert_eq!(latest.events[1].text.as_deref(), Some("Inspect the file"));
    assert_eq!(
        latest.events[1].user_message.as_ref().unwrap().text,
        "Inspect the file"
    );
    let latest_user = latest.events[1].user_message.as_ref().unwrap();
    assert_eq!(latest_user.attachments.len(), 1);
    let latest_attachment = &latest_user.attachments[0];
    assert!(latest_attachment.reason.is_some());
    assert_ne!(latest_attachment.id, previous_attachment.id);
    assert!(latest_user.read_attachment(&latest_attachment.id).is_err());
    assert_eq!(previous_attachment.reason, None);

    let response = serde_json::to_value(&latest).unwrap();
    assert!(response["events"].is_array());
    assert!(response["events"][0].is_object());
    assert_eq!(response["events"][0]["kind"], "tool_call");
    assert_eq!(response["events"][0]["callId"], "call-1");
    assert_eq!(response["events"][0]["text"], "Open file.txt");
    assert_eq!(response["events"][0]["status"], "completed");
    assert!(response["events"][0].get("call_id").is_none());
    assert!(response["events"][1].is_object());
    assert_eq!(response["events"][1]["kind"], "user_message_chunk");
    assert_eq!(
        response["events"][1]["userMessage"]["text"],
        "Inspect the file"
    );
    assert!(response["events"][1]["userMessage"]["attachments"][0]["reason"].is_string());

    fs::remove_dir_all(&paths.home).unwrap();
}

#[test]
fn grok_delete_ignores_changed_content_and_does_not_touch_workspace() {
    let (paths, id, path) = fixture();
    let located = locate_sessions(&paths, &id).unwrap();
    let stale_fp = grok_fingerprint(&located).unwrap();
    fs::write(path.join("updates.jsonl"), "{\"changed\":true}\n").unwrap();
    let cleanup_err = execute_grok_empty_cleanup_batch(
        &paths,
        vec![GrokDeleteRequest {
            id: id.clone(),
            confirmed: true,
            fingerprint: stale_fp.clone(),
        }],
    )
    .remove(0)
    .unwrap_err();
    assert!(
        cleanup_err.to_string().contains("已变化"),
        "{cleanup_err:#}"
    );
    assert!(path.exists());

    let result = execute_grok_delete(
        &paths,
        GrokDeleteRequest {
            id,
            confirmed: true,
            fingerprint: stale_fp,
        },
    )
    .unwrap();
    assert!(result.deleted);
    assert!(!path.exists());
    assert!(paths.sessions().exists());
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_delete_preview_accepts_unterminated_activity_tail_without_modifying_native_files() {
    let (paths, id, path) = fixture();
    let events = path.join("events.jsonl");
    let complete_turn = [
        serde_json::json!({
            "type": "turn_started",
            "session_id": id.clone(),
            "session_relationship": "primary",
            "schema_version": "1.0"
        }),
        serde_json::json!({"type": "turn_ended", "outcome": "completed"}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    let original = format!("{complete_turn}\n{{\"type\":\"turn_started\"");
    fs::write(&events, &original).unwrap();

    // Activity display and deletion are independent.
    let listed = list_grok_sessions(&paths, 10, None).unwrap();
    assert_eq!(listed[0].status, "recent");
    let eligibility = listed[0].deletion_eligibility.as_ref().unwrap();
    assert!(eligibility.allowed);
    assert!(eligibility.reason.is_none());
    let before = directory_snapshot(&path).unwrap();
    assert!(preview_grok_delete(&paths, &id).is_ok());
    assert_eq!(fs::read(&events).unwrap(), original.as_bytes());
    assert_eq!(directory_snapshot(&path).unwrap(), before);

    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_delete_preview_allows_unowned_running_activity_and_preserves_native_files() {
    let (paths, id, path) = fixture();
    let events = path.join("events.jsonl");
    let running = serde_json::json!({
        "type": "turn_started",
        "session_id": id.clone(),
        "session_relationship": "primary",
        "schema_version": "1.0"
    })
    .to_string()
        + "\n";
    fs::write(&events, &running).unwrap();

    let listed = list_grok_sessions(&paths, 10, None).unwrap();
    assert_eq!(listed[0].status, "unknown");
    assert_eq!(
        listed[0].deletion_eligibility,
        Some(GrokDeletionEligibility {
            allowed: true,
            reason: None,
        })
    );
    let before = directory_snapshot(&path).unwrap();
    let preview = preview_grok_delete(&paths, &id).unwrap();
    let sessions = crate::services::sessions::SessionUseCases {
        codex: crate::codex::CodexPaths {
            home: paths.home.join("unused-codex"),
        },
        claude: crate::claude::ClaudePaths {
            config: paths.home.join("unused-claude"),
            projects: paths.home.join("unused-claude-projects"),
        },
        grok: paths.clone(),
        antigravity: crate::antigravity::sessions::AntigravityPaths::offline(
            paths.home.join("unused-antigravity"),
        ),
        dsh: crate::dsh::DshPaths {
            home: paths.home.join("unused-dsh"),
        },
        pi: crate::pi::PiPaths::at(paths.home.join("unused-pi")),
        platform: crate::platform::PlatformPaths::macos("/fixture/home"),
    };
    let batch = sessions
        .bulk_preview(crate::services::sessions::SessionBatchRequest {
            include_descendants: false,
            provider: crate::services::sessions::SessionProvider::Grok,
            operation: crate::services::sessions::SessionOperation::Delete,
            session_keys: vec![id.clone()],
        })
        .unwrap();
    assert!(batch.items[0].allowed);
    assert_eq!(
        batch.items[0].fingerprint.as_deref(),
        Some(preview.fingerprint.as_str())
    );
    assert_eq!(preview.id, id);
    assert_eq!(fs::read(&events).unwrap(), running.as_bytes());
    assert_eq!(directory_snapshot(&path).unwrap(), before);

    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_delete_preview_allows_a_valid_abnormal_terminal_turn() {
    let (paths, id, path) = fixture();
    let events = path.join("events.jsonl");
    let records = [
        serde_json::json!({
            "type": "turn_started",
            "session_id": id.clone(),
            "session_relationship": "primary",
            "schema_version": "1.0"
        }),
        serde_json::json!({"type": "turn_ended", "outcome": "failed"}),
    ];
    let native = records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&events, &native).unwrap();

    let listed = list_grok_sessions(&paths, 10, None).unwrap();
    assert_eq!(listed[0].status, "recent");
    assert_eq!(
        listed[0].deletion_eligibility,
        Some(GrokDeletionEligibility {
            allowed: true,
            reason: None,
        })
    );
    let before = directory_snapshot(&path).unwrap();
    assert!(preview_grok_delete(&paths, &id).is_ok());
    assert_eq!(fs::read(&events).unwrap(), native.as_bytes());
    assert_eq!(directory_snapshot(&path).unwrap(), before);

    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_delete_preview_accepts_corrupt_activity_records() {
    let (paths, id, path) = fixture();
    let events = path.join("events.jsonl");
    let corrupt = b"not-json\n";
    fs::write(&events, corrupt).unwrap();

    let listed = list_grok_sessions(&paths, 10, None).unwrap();
    assert_eq!(listed[0].status, "unknown");
    let eligibility = listed[0].deletion_eligibility.as_ref().unwrap();
    assert!(eligibility.allowed);
    assert!(eligibility.reason.is_none());
    assert!(preview_grok_delete(&paths, &id).is_ok());
    assert_eq!(fs::read(&events).unwrap(), corrupt);

    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_delete_requires_confirmation_and_cleans_active_registrations() {
    let (paths, id, path) = fixture();
    let preview = preview_grok_delete(&paths, &id).unwrap();
    assert!(execute_grok_delete(
        &paths,
        GrokDeleteRequest {
            id: id.clone(),
            confirmed: false,
            fingerprint: preview.fingerprint
        }
    )
    .is_err());
    fs::write(
        paths.home.join("active_sessions.json"),
        serde_json::to_vec(&serde_json::json!({id.clone(): {}})).unwrap(),
    )
    .unwrap();
    assert!(preview_grok_delete(&paths, &id).is_ok());
    let result = execute_grok_delete(
        &paths,
        GrokDeleteRequest {
            id: id.clone(),
            confirmed: true,
            fingerprint: String::new(),
        },
    )
    .unwrap();
    assert!(result.deleted);
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(paths.home.join("active_sessions.json"))
            .unwrap()
            .trim(),
        "{}"
    );
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_storage_write_failures_explain_systemd_remediation() {
    let missing = std::env::temp_dir()
        .join(format!("agenthub-grok-missing-{}", uuid::Uuid::new_v4()))
        .join("sessions");
    let error = ensure_grok_storage_writable(&missing, "preview deletion").unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("Grok session storage is not writable"));
    assert!(message.contains("ReadWritePaths"));
    assert!(message.contains("systemctl daemon-reload"));
    assert!(message.contains(&missing.display().to_string()));
}

#[test]
fn grok_registration_without_process_identity_does_not_prove_running() {
    let (paths, id, _path) = fixture();
    fs::write(
        paths.home.join("active_sessions.json"),
        serde_json::json!([{"session_id": id}]).to_string(),
    )
    .unwrap();
    let sessions = list_grok_sessions(&paths, 10, None).unwrap();
    assert_eq!(sessions[0].status, "unknown");
    fs::remove_dir_all(paths.home).unwrap();
}

#[cfg(unix)]
#[test]
fn grok_delete_unlinks_symlink_in_session() {
    let (paths, id, path) = fixture();
    std::os::unix::fs::symlink("/tmp", path.join("escape")).unwrap();
    assert!(
        execute_grok_delete(
            &paths,
            GrokDeleteRequest {
                id,
                confirmed: true,
                fingerprint: String::new()
            }
        )
        .unwrap()
        .deleted
    );
    assert!(!path.exists());
    assert!(Path::new("/tmp").exists());
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_history_merges_chunks_and_hides_thoughts() {
    let (paths, id, path) = fixture();
    let updates = [
        serde_json::json!({"timestamp":1,"params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"Hello "}}}}),
        serde_json::json!({"timestamp":2,"params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"world"}}}}),
        serde_json::json!({"timestamp":3,"params":{"update":{"sessionUpdate":"agent_thought_chunk","content":{"text":"private"}}}}),
        serde_json::json!({"timestamp":4,"params":{"update":{"sessionUpdate":"tool_call","title":"Read file","toolCallId":"c1"}}}),
    ];
    fs::write(
        path.join("updates.jsonl"),
        updates
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let detail = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(detail.events.len(), 2);
    assert_eq!(detail.events[0].text.as_deref(), Some("Hello world"));
    assert_eq!(detail.events[1].text.as_deref(), Some("Read file"));
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_history_merges_tool_updates_by_call_identity() {
    let (paths, id, path) = fixture();
    let updates = [
        serde_json::json!({"params":{"update":{"sessionUpdate":"tool_call","title":"read_file","toolCallId":"c1"}}}),
        serde_json::json!({"params":{"update":{"sessionUpdate":"tool_call_update","title":"Read README.md","toolCallId":"c1","status":"in_progress"}}}),
        serde_json::json!({"params":{"update":{"sessionUpdate":"tool_call","title":"List files","toolCallId":"c2"}}}),
        serde_json::json!({"params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","content":[{"type":"content","content":{"type":"text","text":"File contents"}}]}}}),
        serde_json::json!({"params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"c2","status":"completed"}}}),
    ];
    fs::write(
        path.join("updates.jsonl"),
        updates
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let detail = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(detail.events.len(), 2);
    assert_eq!(detail.events[0].text.as_deref(), Some("Read README.md"));
    let event = serde_json::to_value(&detail.events[0]).unwrap();
    assert_eq!(event["status"], "completed");
    assert_eq!(event["detail"], "File contents");
    assert_eq!(detail.events[1].text.as_deref(), Some("List files"));
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn user_chunks_keep_images_and_boundaries_with_stable_ids() {
    use serde_json::json;
    let (paths, id, _) = fixture();
    let summary = resolve_session(&paths, &id).unwrap();
    let history = summary.path.join("updates.jsonl");
    let records = [
        json!({"params":{"update":{"sessionUpdate":"user_message_chunk","promptId":"p1","updateId":"u1","content":{"type":"text","text":"First\n"}}}}),
        json!({"params":{"update":{"sessionUpdate":"user_message_chunk","promptId":"p1","updateId":"u1","content":{"type":"text","text":"First\n"}}}}),
        json!({"params":{"update":{"sessionUpdate":"user_message_chunk","promptId":"p1","content":{"type":"image","url":"https://example.com/image.png"}}}}),
        json!({"params":{"update":{"sessionUpdate":"user_message_chunk","promptId":"p2","content":{"type":"text","text":"Second"}}}}),
    ];
    fs::write(
        &history,
        records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\r\n")
            + "\r\n",
    )
    .unwrap();
    let events = read_history(&history).unwrap();
    assert_eq!(events.len(), 2);
    let first = events[0].user_message.as_ref().unwrap();
    assert_eq!(first.text, "First\n");
    assert_eq!(first.attachments.len(), 1);
    assert_ne!(first.id, events[1].user_message.as_ref().unwrap().id);
    assert_eq!(
        first.id,
        read_history(&history).unwrap()[0]
            .user_message
            .as_ref()
            .unwrap()
            .id
    );
    fs::remove_dir_all(paths.home).unwrap();
}

pub(super) fn directory_snapshot(path: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut result = walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            (
                e.path().strip_prefix(path).unwrap().into(),
                fs::read(e.path()).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    result.sort();
    Ok(result)
}

#[test]
fn native_system_only_history_is_empty_and_updates_remain_preferred() {
    let (paths, id, path) = fixture();
    fs::remove_file(path.join("updates.jsonl")).unwrap();
    fs::write(path.join("chat_history.jsonl"), "{\"type\":\"system\",\"content\":\"fixture\"}\n{\"type\":\"user\",\"synthetic_reason\":\"system_reminder\",\"content\":\"fixture\"}\n").unwrap();
    assert!(grok_session_page(&paths, &id, None, None, None, None)
        .unwrap()
        .events
        .is_empty());
    fs::write(
        path.join("chat_history.jsonl"),
        "{\"type\":\"user\",\"content\":\"native fixture\"}\n",
    )
    .unwrap();
    fs::write(path.join("updates.jsonl"),"{\"sessionUpdate\":\"user_message_chunk\",\"content\":{\"text\":\"updates fixture\",\"type\":\"text\"}}\n").unwrap();
    let detail = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(detail.events.len(), 1);
    assert_eq!(detail.events[0].text.as_deref(), Some("updates fixture"));
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn deletion_locates_all_workspaces_with_missing_or_corrupt_summaries() {
    let (paths, id, path) = fixture();
    fs::write(path.join("summary.json"), "{broken").unwrap();
    let other = paths.sessions().join("another-workspace").join(&id);
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("unknown"), "fixture").unwrap();
    fs::write(
        paths.home.join("active_sessions.json"),
        serde_json::json!([{ "session_id":id,"pid":123},{"session_id":"retained","pid":456}])
            .to_string(),
    )
    .unwrap();
    let preview = preview_grok_delete(&paths, &id).unwrap();
    assert_eq!(preview.file_count, 3);
    assert!(
        execute_grok_delete(
            &paths,
            GrokDeleteRequest {
                id: id.clone(),
                confirmed: true,
                fingerprint: preview.fingerprint
            }
        )
        .unwrap()
        .deleted
    );
    assert!(!path.exists());
    assert!(!other.exists());
    assert_eq!(
        serde_json::from_str::<Value>(
            &fs::read_to_string(paths.home.join("active_sessions.json")).unwrap()
        )
        .unwrap(),
        serde_json::json!([{ "session_id":"retained","pid":456 }])
    );
    assert!(
        execute_grok_delete(
            &paths,
            GrokDeleteRequest {
                id,
                confirmed: true,
                fingerprint: String::new()
            }
        )
        .unwrap()
        .deleted
    );
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn native_history_fallback_preserves_messages_tools_and_paging_without_system_context() {
    let (paths, id, path) = fixture();
    fs::remove_file(path.join("updates.jsonl")).unwrap();
    let rows = [
        serde_json::json!({"type":"system","content":"hidden fixture"}),
        serde_json::json!({"type":"user","synthetic_reason":"system_reminder","content":"hidden reminder"}),
        serde_json::json!({"type":"user","content":"question"}),
        serde_json::json!({"type":"assistant","content":"checking","tool_calls":[{"id":"call","name":"Read","arguments":"{}"}]}),
        serde_json::json!({"type":"tool_result","tool_call_id":"call","content":"tool output"}),
        serde_json::json!({"type":"reasoning","encrypted_content":"hidden"}),
        serde_json::json!({"type":"assistant","content":"answer"}),
    ];
    fs::write(
        path.join("chat_history.jsonl"),
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let latest = grok_session_page(&paths, &id, None, Some(2), None, None).unwrap();
    assert!(latest.has_more);
    assert_eq!(latest.total_events, 4);
    let all = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(all.events.len(), 4);
    assert_eq!(all.events[0].text.as_deref(), Some("question"));
    assert_eq!(all.events[2].detail.as_deref(), Some("tool output"));
    assert_eq!(all.events[2].status.as_deref(), Some("completed"));
    let before = latest.before_cursor.clone().unwrap();
    let older = grok_session_page(&paths, &id, None, Some(2), Some(&before), None).unwrap();
    assert_eq!(older.events.len(), 2);
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(path.join("chat_history.jsonl"))
            .unwrap(),
        "{}",
        serde_json::json!({"type":"user","content":"next question"})
    )
    .unwrap();
    assert_eq!(
        grok_session_page(&paths, &id, None, None, None, None)
            .unwrap()
            .events
            .len(),
        5
    );
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn handoff_path_prefers_chat_history_and_reconciles_omitted_initial_cli_user_turn() {
    let (paths, id, path) = fixture();
    // 0. Empty 0B updates.jsonl must not shadow a non-empty events.jsonl handoff file
    fs::write(path.join("updates.jsonl"), "").unwrap();
    fs::write(path.join("events.jsonl"), "{\"type\":\"turn_started\"}\n").unwrap();
    assert_eq!(
        crate::grok::grok_handoff_path(&path),
        path.join("events.jsonl")
    );
    fs::remove_file(path.join("events.jsonl")).unwrap();

    // 1. Only updates.jsonl exists -> handoff_path is updates.jsonl
    let s1 = resolve_session(&paths, &id).unwrap();
    let canonical_dir = s1.path.clone();
    assert_eq!(s1.handoff_path, Some(canonical_dir.join("updates.jsonl")));

    // 2. chat_history.jsonl added -> handoff_path prefers chat_history.jsonl
    fs::write(
        path.join("chat_history.jsonl"),
        concat!(
            "{\"type\":\"system\",\"content\":\"sys\"}\n",
            "{\"type\":\"user\",\"synthetic_reason\":\"system_reminder\",\"content\":\"reminder\"}\n",
            "{\"type\":\"user\",\"timestamp\":\"2026-10-29T01:00:00Z\",\"content\":\"Analyze repo structure\"}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-10-29T01:00:05Z\",\"content\":\"Done.\"}\n"
        ),
    )
    .unwrap();
    let s2 = resolve_session(&paths, &id).unwrap();
    assert_eq!(
        s2.handoff_path,
        Some(canonical_dir.join("chat_history.jsonl"))
    );

    // 3. updates.jsonl begins directly with assistant + follow-up user turn -> turn 1 is prepended to events & timeline
    fs::write(
        path.join("updates.jsonl"),
        concat!(
            "{\"timestamp\":\"2026-10-29T01:00:05Z\",\"sessionUpdate\":\"agent_message_chunk\",\"messageId\":\"a1\",\"content\":{\"text\":\"Done.\"}}\n",
            "{\"timestamp\":\"2026-10-29T01:01:00Z\",\"sessionUpdate\":\"user_message_chunk\",\"messageId\":\"u2\",\"content\":{\"type\":\"text\",\"text\":\"Follow-up question\"}}\n",
            "{\"timestamp\":\"2026-10-29T01:01:05Z\",\"sessionUpdate\":\"agent_message_chunk\",\"messageId\":\"a2\",\"content\":{\"text\":\"Second answer.\"}}\n"
        ),
    )
    .unwrap();
    let detail = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(detail.events.len(), 4);
    assert_eq!(detail.events[0].kind, "user_message_chunk");
    assert_eq!(
        detail.events[0].text.as_deref(),
        Some("Analyze repo structure")
    );
    let timeline = detail.timeline.expect("timeline must be present on page 0");
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline[0].title, "Analyze repo structure");
    assert_eq!(timeline[1].title, "Follow-up question");

    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn execute_grok_delete_keeps_cleanup_activity_check_and_stops_on_partial_failure() {
    let (paths, id, path) = fixture();
    // 1. Out-of-bounds traversal ID is rejected before any filesystem operation.
    assert!(execute_grok_delete(
        &paths,
        GrokDeleteRequest {
            id: "../outside".into(),
            confirmed: true,
            fingerprint: String::new(),
        }
    )
    .is_err());

    // Unified cleanup still rejects a running session with a fingerprint.
    let summary = resolve_session(&paths, &id).unwrap();
    activity::test_owner(Some(&id), &summary.cwd);
    let running_err = execute_grok_empty_cleanup_batch(
        &paths,
        vec![GrokDeleteRequest {
            id: id.clone(),
            confirmed: true,
            fingerprint: grok_fingerprint(std::slice::from_ref(&path)).unwrap(),
        }],
    )
    .remove(0)
    .expect_err("running Grok session must not be deleted by unified cleanup");
    activity::test_owner(None, "");
    assert!(running_err.to_string().contains("正在运行"));
    assert!(path.exists());

    // 3. Partial failure in first workspace stops before deleting second workspace or index.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let second_ws = paths.sessions().join("zzz-second-workspace").join(&id);
        fs::create_dir_all(&second_ws).unwrap();
        fs::write(second_ws.join("updates.jsonl"), "").unwrap();
        fs::write(
            paths.home.join("active_sessions.json"),
            serde_json::json!([{ "session_id": id, "pid": 999999 }]).to_string(),
        )
        .unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o555)).unwrap();
        let partial = execute_grok_delete(
            &paths,
            GrokDeleteRequest {
                id: id.clone(),
                confirmed: true,
                fingerprint: String::new(),
            },
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(!partial.deleted);
        assert!(!partial.residuals.is_empty());
        assert!(
            second_ws.exists(),
            "second workspace directory must remain untouched when first workspace deletion fails"
        );
        assert!(
            fs::read_to_string(paths.home.join("active_sessions.json"))
                .unwrap()
                .contains(&id),
            "active_sessions.json must not be modified after partial deletion failure"
        );
    }

    fs::remove_dir_all(paths.home).unwrap();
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
    let shared_a = crate::native_probe::read_jsonl(&events_path).unwrap();
    let shared_b = crate::native_probe::read_jsonl(&events_path).unwrap();
    assert!(std::sync::Arc::ptr_eq(&shared_a, &shared_b));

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

#[test]
fn ordinary_grok_delete_allows_running_session_and_corrupt_history() {
    let (paths, id, path) = fixture();
    let summary = resolve_session(&paths, &id).unwrap();
    activity::test_owner(Some(&id), &summary.cwd);
    fs::write(path.join("updates.jsonl"), "broken transcript").unwrap();
    let result = execute_grok_delete(
        &paths,
        GrokDeleteRequest {
            id,
            confirmed: true,
            fingerprint: String::new(),
        },
    );
    activity::test_owner(None, "");
    assert!(result.unwrap().deleted);
    assert!(!path.exists());
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn empty_cleanup_rechecks_unknown_ownership_without_blocking_direct_delete() {
    let (paths, id, path) = fixture();
    let fingerprint = grok_fingerprint(&locate_sessions(&paths, &id).unwrap()).unwrap();
    fs::write(paths.home.join("active_sessions.json"), "invalid json").unwrap();
    let error = execute_grok_empty_cleanup_batch(
        &paths,
        vec![GrokDeleteRequest {
            id: id.clone(),
            confirmed: true,
            fingerprint: fingerprint.clone(),
        }],
    )
    .remove(0)
    .unwrap_err();
    assert!(error.to_string().contains("占用状态无法确认"));
    assert!(path.exists());
    // Direct deletion still does not consult activity or legacy fingerprint; repair the shared index
    // so this assertion covers successful deletion rather than index residuals.
    activity::test_owner(Some(&id), "/work");
    fs::write(paths.home.join("active_sessions.json"), "{}").unwrap();
    assert!(
        execute_grok_delete(
            &paths,
            GrokDeleteRequest {
                id,
                confirmed: true,
                fingerprint,
            }
        )
        .unwrap()
        .deleted
    );
    activity::test_owner(None, "");
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn batch_preview_reuses_workspaces_and_execution_finds_new_matching_directories() {
    let (paths, id, original) = fixture();
    let context = DeletionContext::new(&paths);
    let before = context.preview(&id).unwrap();
    let extra = paths.sessions().join("later-workspace").join(&id);
    fs::create_dir_all(&extra).unwrap();
    fs::write(extra.join("native.jsonl"), "fixture").unwrap();
    assert_eq!(context.preview(&id).unwrap().file_count, before.file_count);
    assert_eq!(
        DeletionContext::new(&paths)
            .preview(&id)
            .unwrap()
            .file_count,
        before.file_count + 1
    );
    let result = execute_grok_delete(
        &paths,
        GrokDeleteRequest {
            id,
            confirmed: true,
            fingerprint: String::new(),
        },
    )
    .unwrap();
    assert!(result.deleted);
    assert!(!original.exists() && !extra.exists());
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn idle_cleanup_releases_summary_metadata_cache() {
    let (paths, _, path) = fixture();
    read_summary_metadata(&path).unwrap();
    let file = path.join("summary.json");
    assert!(GROK_SUMMARY_CACHE.cached_weight(&file) > 0);
    evict_idle_detail_cache(Duration::ZERO);
    assert_eq!(GROK_SUMMARY_CACHE.cached_weight(&file), 0);
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn non_primary_subsessions_are_excluded_from_list_and_unicode_query_matches() {
    let (paths, primary_id, primary_dir) = fixture();
    fs::write(
        primary_dir.join("summary.json"),
        serde_json::json!({
            "info": { "id": primary_id, "cwd": "/workspace/中文仓库" },
            "generated_title": "修复状态同步",
            "session_relationship": "primary",
            "num_messages": 2
        })
        .to_string(),
    )
    .unwrap();
    let sub_id = uuid::Uuid::new_v4().to_string();
    let sub_dir = primary_dir.parent().unwrap().join(&sub_id);
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(
        sub_dir.join("summary.json"),
        serde_json::json!({
            "info": { "id": sub_id, "cwd": "/workspace/中文仓库" },
            "generated_title": "后台子任务",
            "session_relationship": "background",
            "num_messages": 1
        })
        .to_string(),
    )
    .unwrap();

    let listed = list_grok_sessions(&paths, 50, Some("中文仓库")).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, primary_id);
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn grok_tool_loop_intermediate_prose_demotes_to_thinking_in_updates_and_native_history() {
    let (paths, id, dir) = fixture();
    let updates = [
        serde_json::json!({"timestamp":"2026-10-30T01:00:00Z","params":{"update":{"sessionUpdate":"user_message_chunk","promptId":"p1","content":{"type":"text","text":"检查构建脚本"}}}}),
        serde_json::json!({"timestamp":"2026-10-30T01:00:01Z","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"正在先读取脚本文件。"}}}}),
        serde_json::json!({"timestamp":"2026-10-30T01:00:02Z","params":{"update":{"sessionUpdate":"tool_call","title":"Read script","toolCallId":"tc-1","status":"completed"}}}),
        serde_json::json!({"timestamp":"2026-10-30T01:00:03Z","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"脚本检查通过，无需额外改动。"}}}}),
    ];
    fs::write(
        dir.join("updates.jsonl"),
        updates
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let detail = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(detail.events.len(), 4);
    assert_eq!(detail.events[0].kind, "user_message_chunk");
    assert_eq!(detail.events[1].kind, "thinking");
    assert_eq!(
        detail.events[1].text.as_deref(),
        Some("正在先读取脚本文件。")
    );
    assert_eq!(detail.events[2].kind, "tool_call");
    assert_eq!(detail.events[3].kind, "agent_message_chunk");
    assert_eq!(
        detail.events[3].text.as_deref(),
        Some("脚本检查通过，无需额外改动。")
    );

    fs::remove_file(dir.join("updates.jsonl")).unwrap();
    let native = [
        serde_json::json!({"type":"user","timestamp":"2026-10-30T02:00:00Z","content":"原生历史回退检查"}),
        serde_json::json!({"type":"assistant","timestamp":"2026-10-30T02:00:01Z","content":"先执行搜索命令。","tool_calls":[{"id":"nc-1","name":"Execute","arguments":"{\"cmd\":\"rg test\"}"}]}),
        serde_json::json!({"type":"tool_result","timestamp":"2026-10-30T02:00:02Z","tool_call_id":"nc-1","content":"matched"}),
        serde_json::json!({"type":"assistant","timestamp":"2026-10-30T02:00:03Z","content":"原生历史核验完成。"}),
    ];
    fs::write(
        dir.join("chat_history.jsonl"),
        native
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let native_detail = grok_session_page(&paths, &id, None, None, None, None).unwrap();
    assert_eq!(native_detail.events.len(), 4);
    assert_eq!(native_detail.events[0].kind, "user_message_chunk");
    assert_eq!(native_detail.events[1].kind, "thinking");
    assert_eq!(
        native_detail.events[1].text.as_deref(),
        Some("先执行搜索命令。")
    );
    assert_eq!(native_detail.events[2].kind, "tool_call");
    assert_eq!(native_detail.events[3].kind, "agent_message_chunk");
    assert_eq!(
        native_detail.events[3].text.as_deref(),
        Some("原生历史核验完成。")
    );
    fs::remove_dir_all(paths.home).unwrap();
}

#[test]
fn empty_cleanup_batch_reverifies_ownership_per_item_while_direct_delete_stays_independent() {
    let (paths, id_a, dir_a) = fixture();
    let id_b = uuid::Uuid::new_v4().to_string();
    let dir_b = dir_a.parent().unwrap().join(&id_b);
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(
        dir_b.join("metadata.json"),
        serde_json::json!({"id": id_b, "cwd": "/work"}).to_string(),
    )
    .unwrap();
    fs::write(dir_b.join("updates.jsonl"), "").unwrap();

    let fp_a = grok_fingerprint(&locate_sessions(&paths, &id_a).unwrap()).unwrap();
    let fp_b = grok_fingerprint(&locate_sessions(&paths, &id_b).unwrap()).unwrap();
    let sum_b = resolve_session(&paths, &id_b).unwrap();

    // Item A is inactive on capture #1, then Item B becomes active on capture #2 with unchanged fingerprint.
    activity::test_owner_sequence(vec![None, Some((id_b.clone(), sum_b.cwd.clone()))]);
    let results = execute_grok_empty_cleanup_batch(
        &paths,
        vec![
            GrokDeleteRequest {
                id: id_a.clone(),
                confirmed: true,
                fingerprint: fp_a,
            },
            GrokDeleteRequest {
                id: id_b.clone(),
                confirmed: true,
                fingerprint: fp_b.clone(),
            },
        ],
    );
    activity::test_owner_sequence(Vec::new());

    assert!(results[0].as_ref().unwrap().deleted);
    assert!(!dir_a.exists());
    let err_b = results[1]
        .as_ref()
        .expect_err("second item becoming active mid-batch must be rejected");
    assert!(err_b.to_string().contains("正在运行"));
    assert!(dir_b.exists());

    // Direct delete remains independent of activity and fingerprint.
    activity::test_owner(Some(&id_b), &sum_b.cwd);
    let direct = execute_grok_delete_batch(
        &paths,
        vec![GrokDeleteRequest {
            id: id_b,
            confirmed: true,
            fingerprint: String::new(),
        }],
    );
    activity::test_owner(None, "");
    assert!(direct[0].as_ref().unwrap().deleted);
    assert!(!dir_b.exists());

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
fn hook_session_settles_only_on_the_records_its_snapshot_was_built_from() {
    let (paths, id, path) = fixture();
    write_turn(&path, &id, true, true);
    let events_path = path.join("events.jsonl");
    let ended = fs::read_to_string(&events_path).unwrap();
    let (started, ending) = ended.split_at(ended.find('\n').unwrap() + 1);
    // The running turn, with another record of the ending's size after it.
    let filler = ending.len() - "{\"type\":\"pad\",\"x\":\"\"}\n".len();
    let running = format!(
        "{started}{{\"type\":\"pad\",\"x\":\"{}\"}}\n",
        "x".repeat(filler)
    );
    assert_eq!(running.len(), ended.len());
    fs::write(&events_path, &running).unwrap();
    let (scan, settled) = notification_for_session(&paths, &id).unwrap();
    assert!(!settled);
    assert!(scan.streams[0].events.is_empty());

    // The ending lands while the snapshot's size and modification time stay
    // the same, so the snapshot is reused while a fresh read of the events
    // would see the ending: the flag must describe the snapshot it comes with.
    let modified = fs::metadata(&events_path).unwrap().modified().unwrap();
    let touch = |at: std::time::SystemTime| {
        fs::File::options()
            .write(true)
            .open(&events_path)
            .unwrap()
            .set_modified(at)
            .unwrap()
    };
    fs::write(&events_path, &ended).unwrap();
    touch(modified);
    let (scan, settled) = notification_for_session(&paths, &id).unwrap();
    assert!(scan.streams[0].events.is_empty());
    assert!(!settled, "settled on a snapshot without the ended turn");

    // Read afresh, the snapshot carries the ended turn and settles.
    touch(modified + std::time::Duration::from_secs(1));
    let (scan, settled) = notification_for_session(&paths, &id).unwrap();
    assert!(settled);
    assert_eq!(scan.streams[0].events.len(), 1);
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

/// Grok writes `timestamp` as whole epoch seconds with the exact time in
/// `_meta.agentTimestampMs`; only older records and hand-made fixtures carry
/// a string.
#[test]
fn numeric_native_timestamps_order_sessions_and_date_their_events() {
    let (paths, first_id, first) = fixture();
    let second_id = uuid::Uuid::new_v4().to_string();
    let second = first.parent().unwrap().join(&second_id);
    fs::create_dir_all(&second).unwrap();
    let row = |seconds: i64, millis: Option<i64>, update: Value| {
        let mut row = serde_json::json!({"timestamp":seconds,"method":"session/update","params":{"update":update}});
        if let Some(millis) = millis {
            row["params"]["_meta"] = serde_json::json!({"agentTimestampMs": millis});
        }
        format!("{row}\n")
    };
    let user = serde_json::json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Fixture request"}});
    let answer = serde_json::json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Fixture answer"}});
    fs::write(
        first.join("updates.jsonl"),
        row(1_790_000_000, Some(1_790_000_000_250), user.clone())
            + &row(1_790_000_009, None, answer),
    )
    .unwrap();
    fs::write(
        second.join("updates.jsonl"),
        row(1_790_000_005, Some(1_790_000_005_000), user),
    )
    .unwrap();

    let listed = list_grok_sessions(&paths, 10, None).unwrap();
    assert_eq!(
        listed.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        [first_id.as_str(), second_id.as_str()]
    );
    assert_eq!(
        listed[0].updated_at.as_deref(),
        Some("2026-09-21T14:13:29Z")
    );
    let page = grok_session_page(&paths, &first_id, None, None, None, None).unwrap();
    assert_eq!(page.summary.updated_at, listed[0].updated_at);
    assert_eq!(
        page.events
            .iter()
            .map(|event| event.timestamp.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("2026-09-21T14:13:20.250Z"),
            Some("2026-09-21T14:13:29Z")
        ]
    );
    fs::remove_dir_all(paths.home).unwrap();
}
