//! Existing hooks implementation, split without changing dispatch order.
use super::*;

pub(super) async fn handle_hook_stop_command(
    load_config: &notification_delivery::ConfigLoader<'_>,
    db: &PanelDb,
    thread_id: Option<String>,
    turn_id: Option<String>,
    kind: String,
) -> Result<HookStopResult> {
    let config = &load_config()?;
    let stdin_payload = read_optional_stdin_json()?;
    clear_account_scope(config, stdin_payload.as_ref(), thread_id.as_deref());
    let event_input = hook_stop_event_input(
        config,
        stdin_payload.as_ref(),
        thread_id.as_deref(),
        turn_id.as_deref(),
        &kind,
    )?;
    let event = build_probe_event(config, event_input);
    handle_built_probe_event(load_config, db, event).await
}

/// Runs before the event is built so this turn's delivery proof covers the rewritten header.
fn clear_account_scope(config: &Config, payload: Option<&Value>, cli_thread_id: Option<&str>) {
    if !config.probe.hooks.clear_account_scope {
        return;
    }
    let Some(thread_id) = cli_thread_id.map(str::to_string).or_else(|| {
        payload.and_then(|value| {
            read_string_field(value, &["thread_id", "threadId", "session_id", "sessionId"])
        })
    }) else {
        return;
    };
    let paths = resolve_codex_paths(&config.codex.home).codex_paths();
    if let Err(error) = agenthub_core::codex::account_scope::clear_thread_tree(&paths, &thread_id) {
        tracing::debug!("probe hook-stop account scope diagnostic: {error:#}");
    }
}

pub(super) async fn handle_hook_request_user_input_command(config_path: &Path) -> Result<()> {
    let payload = read_optional_stdin_json()?.context("PreToolUse stdin is required")?;
    let config = Config::load_runtime(config_path)?;
    if hook_question(&config, &payload)?.is_some() {
        schedule_hook_request_user_input_confirmation(config_path, &payload)?;
    }
    Ok(())
}

pub(super) async fn handle_hook_request_user_input_confirm_command(
    config_path: &Path,
) -> Result<()> {
    let payload = read_optional_stdin_json()?.context("PreToolUse stdin is required")?;
    let cache = monitor_start::DaemonMonitorCache::default();
    let load_config = || cache.load_config(config_path);
    let config = load_config()?;
    let Some(question) = hook_question(&config, &payload)? else {
        return Ok(());
    };
    time::sleep(Duration::from_millis(QUESTION_CONFIRMATION_DELAY_MS)).await;
    let Some(transcript_path) = read_string_field(&payload, &["transcript_path", "transcriptPath"])
    else {
        return Ok(());
    };
    let state = rollout_request_user_input_state(
        Path::new(&transcript_path),
        &question.turn_id,
        &question.call_id,
    )
    .unwrap_or(RolloutRequestUserInputState::Missing);
    if state != RolloutRequestUserInputState::Pending {
        return Ok(());
    }
    let title = hook_thread_title(&config, Some(&payload), Some(&question.thread_id));
    let event = question.event(&config, &transcript_path, title.as_deref());
    record_probe_event_with_bark_timeout(
        &load_config,
        &open_panel_db(&config)?,
        event,
        std::time::Duration::from_secs(3),
    )
    .await?;
    Ok(())
}

pub(super) fn schedule_hook_request_user_input_confirmation(
    config_path: &Path,
    payload: &Value,
) -> Result<()> {
    let executable = env::current_exe().context("resolve current helper executable")?;
    let mut child = ProcessCommand::new(executable)
        .args([
            "--config",
            config_path
                .to_str()
                .context("config path is not valid UTF-8")?,
            "probe",
            "hook-request-user-input-confirm",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start question confirmation helper")?;
    let payload = serde_json::to_vec(payload).context("serialize PreToolUse payload")?;
    let mut stdin = child
        .stdin
        .take()
        .context("open question confirmation stdin")?;
    if let Err(err) = stdin.write_all(&payload) {
        if err.kind() != std::io::ErrorKind::BrokenPipe {
            return Err(err).context("send PreToolUse payload to confirmation helper");
        }
    }
    Ok(())
}

/// A native question taken from a PreToolUse hook.
pub(super) struct HookQuestion {
    thread_id: String,
    turn_id: String,
    call_id: String,
    tool: String,
    body: String,
}

/// None when the question belongs to an internal task, whose input is never read.
pub(super) fn hook_question(config: &Config, payload: &Value) -> Result<Option<HookQuestion>> {
    let required =
        |name: &str| read_string_field(payload, &[name]).with_context(|| format!("missing {name}"));
    anyhow::ensure!(
        required("hook_event_name")? == "PreToolUse",
        "unexpected hook_event_name"
    );
    let tool = required("tool_name")?;
    anyhow::ensure!(
        agenthub_core::codex::is_question_tool(&tool),
        "unexpected tool_name"
    );
    if hook_context_suppression_reason(config, payload).is_some() {
        return Ok(None);
    }
    let turn_id = required("turn_id")?;
    let call_id = required("tool_use_id")?;
    let elicitation = PendingElicitation {
        turn_id: Some(turn_id.clone()),
        item_id: Some(call_id.clone()),
        questions: agenthub_core::codex::normalize_user_input_questions(&payload["tool_input"])
            .context("invalid native questions")?,
    };
    Ok(Some(HookQuestion {
        thread_id: required("session_id")?,
        turn_id,
        call_id,
        tool,
        body: probe_service::format_probe_pending_elicitation(&elicitation),
    }))
}

impl HookQuestion {
    fn event(
        &self,
        config: &Config,
        transcript_path: &str,
        title: Option<&str>,
    ) -> agenthub_core::probe::ProbeBuiltEvent {
        let input = ProbeEventInput::hook_stop_with_context(
            Some(&self.thread_id),
            Some(&self.turn_id),
            Some(&self.thread_id),
            Some(transcript_path),
            Some(&self.body),
            "reply-needed",
        )
        .with_body_source(Some("request_user_input"))
        .with_pre_tool_use_scan_source()
        .with_call_id(Some(&self.call_id))
        .with_thread_title(title);
        let mut event = build_probe_event(config, input);
        event.payload["question_tool"] = json!(self.tool);
        event
    }
}

pub(super) fn hook_thread_title(
    config: &Config,
    payload: Option<&Value>,
    thread_id: Option<&str>,
) -> Option<String> {
    payload
        .and_then(|value| read_string_field(value, &["thread_title", "threadTitle", "title"]))
        .or_else(|| {
            thread_id.and_then(|thread_id| local_thread_title(config, thread_id).ok().flatten())
        })
}

pub(super) fn hook_stop_event_input(
    config: &Config,
    stdin_payload: Option<&Value>,
    cli_thread_id: Option<&str>,
    cli_turn_id: Option<&str>,
    kind: &str,
) -> Result<ProbeEventInput> {
    let payload_thread_id = stdin_payload.as_ref().and_then(|value| {
        read_string_field(value, &["thread_id", "threadId", "session_id", "sessionId"])
    });
    let payload_turn_id = stdin_payload
        .as_ref()
        .and_then(|value| read_string_field(value, &["turn_id", "turnId"]));
    let payload_session_id = stdin_payload
        .as_ref()
        .and_then(|value| read_string_field(value, &["session_id", "sessionId"]));
    let payload_transcript_path = stdin_payload
        .as_ref()
        .and_then(|value| read_string_field(value, &["transcript_path", "transcriptPath"]));
    let payload_last_assistant_message = stdin_payload.as_ref().and_then(|value| {
        read_string_field(value, &["last_assistant_message", "lastAssistantMessage"])
    });
    let event_thread_id = cli_thread_id
        .map(str::to_string)
        .or(payload_thread_id.clone())
        .or(payload_session_id.clone());
    let event_turn_id = cli_turn_id.map(str::to_string).or(payload_turn_id.clone());
    let event_kind = stdin_payload
        .as_ref()
        .and_then(|value| read_string_field(value, &["kind", "event_kind", "eventKind"]))
        .unwrap_or_else(|| kind.to_string());
    if let Some(reason) = stdin_payload
        .and_then(|payload| hook_memory_suppression_reason(config, payload))
        .or_else(|| task_notification_suppression_reason(config, event_thread_id.as_deref()))
    {
        return Ok(ProbeEventInput::hook_stop_with_context(
            event_thread_id.as_deref(),
            event_turn_id.as_deref(),
            payload_session_id.as_deref(),
            None,
            None,
            &event_kind,
        )
        .with_suppression_reason(Some(reason)));
    }
    let Some(selection) = hook_stop_last_assistant_message(
        payload_transcript_path.as_deref(),
        event_turn_id.as_deref(),
        payload_last_assistant_message.as_deref(),
    )?
    else {
        return Ok(ProbeEventInput::hook_stop_with_context(
            event_thread_id.as_deref(),
            event_turn_id.as_deref(),
            payload_session_id.as_deref(),
            None,
            None,
            &event_kind,
        )
        .with_suppression_reason(Some("unconfirmed_final_body")));
    };
    let thread_title = hook_thread_title(config, stdin_payload, event_thread_id.as_deref());
    Ok(ProbeEventInput::hook_stop_with_context(
        event_thread_id.as_deref(),
        event_turn_id.or(selection.selected_turn_id).as_deref(),
        payload_session_id.as_deref(),
        payload_transcript_path.as_deref(),
        Some(&selection.message),
        &event_kind,
    )
    .with_body_source(Some(&selection.source))
    .with_thread_title(thread_title.as_deref()))
}

pub(super) fn hook_stop_last_assistant_message(
    transcript_path: Option<&str>,
    turn_id: Option<&str>,
    stdin_message: Option<&str>,
) -> Result<Option<RolloutMessageSelection>> {
    if let Some(message) = stdin_message
        .filter(|message| agenthub_core::probe::is_probe_machine_control_payload(message))
    {
        return Ok(Some(RolloutMessageSelection {
            message: message.to_string(),
            source: "internal_control_payload".to_string(),
            selected_turn_id: None,
        }));
    }
    transcript_path
        .filter(|path| !path.trim().is_empty())
        .map_or(Ok(None), |path| {
            stable_transcript_selection(Path::new(path), turn_id)
        })
}

/// Codex may still be writing the turn's last records when its hook runs.
fn stable_transcript_selection(
    path: &Path,
    turn_id: Option<&str>,
) -> Result<Option<RolloutMessageSelection>> {
    let size = || fs::metadata(path).ok().map(|metadata| metadata.len());
    let mut last_size = size();
    let mut stable_reads = 0;
    let mut selection = rollout_hook_stop_message_selection(path, turn_id)?;
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(50));
        let current_size = size();
        if current_size == last_size {
            stable_reads += 1;
        } else {
            stable_reads = 0;
            last_size = current_size;
            selection = rollout_hook_stop_message_selection(path, turn_id)?;
        }
        if stable_reads >= 2 && selection.is_some() {
            break;
        }
    }
    Ok(selection)
}

pub(super) fn read_optional_stdin_json() -> Result<Option<Value>> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Ok(None);
    }
    let mut buffer = String::new();
    let mut lock = stdin.lock();
    lock.read_to_string(&mut buffer)
        .context("read hook stop stdin")?;
    if buffer.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&buffer)
        .map(Some)
        .context("parse stdin json")
}

pub(super) fn read_string_field(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    })
}

pub(super) fn hook_context_suppression_reason(
    config: &Config,
    payload: &Value,
) -> Option<&'static str> {
    hook_memory_suppression_reason(config, payload).or_else(|| {
        let id = read_string_field(
            payload,
            &["thread_id", "threadId", "session_id", "sessionId"],
        );
        task_notification_suppression_reason(config, id.as_deref())
    })
}

pub(super) fn hook_memory_suppression_reason(
    config: &Config,
    payload: &Value,
) -> Option<&'static str> {
    let transcript_path = hook_transcript_path_for_identity(payload).flatten();
    let cwd = read_string_field(payload, &["cwd"]);
    ProbeRuntime::suppression_reason_for_config(config, cwd.as_deref(), transcript_path.as_deref())
        .filter(|_| hook_transcript_path_for_identity(payload).is_some())
}

pub(super) fn task_notification_suppression_reason(
    config: &Config,
    thread_id: Option<&str>,
) -> Option<&'static str> {
    let Some(id) = thread_id else {
        return Some("unconfirmed_task_identity");
    };
    let paths = resolve_codex_paths(&config.codex.home).codex_paths();
    let identity = match agenthub_core::codex::codex_task_identity(&paths, id) {
        Ok(identity) => identity,
        Err(_) => return Some("unconfirmed_task_identity"),
    };
    identity.suppression_reason()
}

pub(super) fn hook_transcript_path_for_identity(payload: &Value) -> Option<Option<String>> {
    let mut transcript_path = None;
    for key in ["transcript_path", "transcriptPath"] {
        let Some(value) = payload.get(key) else {
            continue;
        };
        match value {
            Value::Null => {}
            Value::String(path) if path.trim().is_empty() => {}
            Value::String(path) => transcript_path = Some(path.trim().to_string()),
            _ => return None,
        }
    }
    Some(transcript_path)
}

pub(super) fn local_thread_title(config: &Config, thread_id: &str) -> Result<Option<String>> {
    let paths = resolve_codex_paths(&config.codex.home).codex_paths();
    Ok(
        agenthub_core::codex::local_thread_summary(&paths, thread_id)?
            .map(|thread| thread.title)
            .filter(|title| !title.trim().is_empty() && title.trim() != "未命名线程"),
    )
}
