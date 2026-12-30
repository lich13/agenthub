//! Claude hook ingestion on the desktop and the Linux service. Persist
//! first; the existing monitor owns retries.
use agenthub_core::{
    claude::{self, hooks, ClaudePaths},
    native_probe::BackgroundWork,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct HookEvent {
    pub session_id: String,
    pub prompt_id: Option<String>,
    pub path: PathBuf,
    pub kind: String,
    pub body: String,
    pub idle: bool,
    pub received_ms: i64,
    pub identity: Option<String>,
    /// Whether the turn left background work of its own running; its
    /// completion is then held until [`background_work`] says otherwise.
    /// `None` until the transcript was read.
    #[serde(default)]
    pub background: Option<bool>,
    /// IDs of the background tasks a Stop saw running. `None` when the
    /// payload does not list them.
    #[serde(default)]
    pub tasks: Option<Vec<String>>,
    /// The tool a reply or permission notice is about, as far as it names one.
    #[serde(default)]
    pub tool: Option<String>,
}

impl HookEvent {
    /// Whether the event still describes its turn. `observed_records` is the
    /// transcript's length when the hook ran.
    pub fn state(
        &self,
        context: &claude::ClaudeNotificationContext,
        observed_records: Option<u64>,
    ) -> claude::ClaudeNotificationState {
        let prompt = self.prompt_id.as_deref().unwrap_or("");
        // The reminder comes a minute after its turn, so an API error that
        // nothing followed is that turn's end and no completion will appear.
        if self.idle && context.ended_by_api_error(prompt) {
            return claude::ClaudeNotificationState::Obsolete;
        }
        context.hook_state(
            prompt,
            &self.kind,
            self.tool.as_deref(),
            self.received_ms,
            observed_records,
        )
    }
}

/// The background work behind a held completion this hook reported.
pub(super) fn background_work(hook: &HookEvent) -> Result<BackgroundWork> {
    if !hook.path.try_exists()? {
        return Ok(BackgroundWork::Superseded);
    }
    let context = context(hook)?;
    let prompt = &context.prompts[hook.prompt_id.as_deref().unwrap_or("")];
    Ok(context.background_work(
        &prompt.turn_id,
        hook.received_ms,
        jiff::Timestamp::now().as_millisecond(),
        hook.tasks.as_deref(),
    ))
}

static CONFIG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Records the config file this process runs with: the instance its hooks
/// must name.
pub(super) fn bind_config_path(path: &Path) {
    let _ = CONFIG_PATH.set(path.to_path_buf());
}

/// The config file bound at startup, for code that only has a config loader.
pub(super) fn config_path() -> Option<&'static Path> {
    CONFIG_PATH.get().map(PathBuf::as_path)
}

/// Whether the managed Claude hook runs this binary with `config_path`, in
/// this release's format, and is not disabled by `disableAllHooks`.
pub(super) fn installed(config_path: &Path) -> bool {
    std::env::current_exe().is_ok_and(|binary| {
        ClaudePaths::default_for_user()
            .is_ok_and(|paths| hooks::installed(&paths, &binary, config_path))
    })
}

/// The plan or questions a `PermissionRequest` waits on. Other tools keep
/// their permission notification.
fn permission_request(value: &Value) -> Option<String> {
    let input = &value["tool_input"];
    match value["tool_name"].as_str()? {
        "ExitPlanMode" => Some(
            input["plan"]
                .as_str()
                .map(str::trim)
                .filter(|plan| !plan.is_empty())
                .unwrap_or("计划已完成，等待确认")
                .to_owned(),
        ),
        // Without readable questions the permission notification still reports it.
        "AskUserQuestion" => {
            Some(claude::question_body(input)).filter(|body| !body.trim().is_empty())
        }
        _ => None,
    }
}

/// The Stop payload lists in-flight background work so a hook can tell a
/// finished session from one paused until background work wakes it.
/// Delegated agents and workflows continue this thread, so the turn is not
/// its end; other work, such as a shell, merely runs on.
enum StopWork {
    Continues,
    Listed(Vec<String>),
    Unlisted,
}

fn stop_work(value: &Value) -> StopWork {
    let Some(tasks) = value["background_tasks"].as_array() else {
        return StopWork::Unlisted;
    };
    let delegated =
        |task: &Value| matches!(task["type"].as_str().unwrap_or(""), "subagent" | "workflow");
    if tasks.iter().any(delegated) {
        return StopWork::Continues;
    }
    // A task without an ID stays in the list, as one no transcript knows.
    let id = |task: &Value| task["id"].as_str().unwrap_or("").to_owned();
    StopWork::Listed(tasks.iter().map(id).collect())
}

pub(super) fn parse(value: &Value) -> Result<Option<HookEvent>> {
    let get = |key| value[key].as_str().unwrap_or("");
    let notification = get("notification_type");
    // A hook fired inside a subagent describes that subagent's transcript, not
    // this session's turn.
    if !get("agent_id").is_empty() && matches!(get("hook_event_name"), "Stop" | "StopFailure") {
        return Ok(None);
    }
    let (kind, body, idle) = match (get("hook_event_name"), notification) {
        ("Stop", _) => (
            "completion",
            get("last_assistant_message").to_string(),
            false,
        ),
        ("Notification", "permission_prompt") => {
            ("authorization", get("message").to_string(), false)
        }
        ("Notification", "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input") => {
            ("reply_needed", get("message").to_string(), false)
        }
        ("Notification", "idle_prompt") => ("completion", String::new(), true),
        // Observed only: the hook prints no decision, so Claude Code still asks.
        ("PermissionRequest", _) => match permission_request(value) {
            Some(body) => ("reply_needed", body, false),
            None => return Ok(None),
        },
        ("StopFailure", _) => (
            "failure",
            format!(
                "{}，请打开线程查看详情。",
                match get("error") {
                    "rate_limit" => "请求达到速率限制",
                    "overloaded" => "服务暂时繁忙",
                    "authentication_failed"
                    | "oauth_org_not_allowed"
                    | "cloud_credential_error" => "身份验证失败",
                    "billing_error" | "account_on_hold" => "账户暂时不可用",
                    "invalid_request" => "请求未被接受",
                    "model_not_found" => "模型不可用",
                    "server_error" => "服务出现错误",
                    "max_output_tokens" => "输出达到上限",
                    _ => "回合因 API 错误结束",
                }
            ),
            false,
        ),
        _ => return Ok(None),
    };
    let tasks = if get("hook_event_name") == "Stop" {
        match stop_work(value) {
            StopWork::Continues => return Ok(None),
            StopWork::Listed(tasks) => Some(tasks),
            StopWork::Unlisted => None,
        }
    } else {
        None
    };
    ensure!(
        !get("session_id").is_empty() && get("session_id").len() <= 256,
        "invalid hook identity"
    );
    let path = PathBuf::from(get("transcript_path"));
    let root = ClaudePaths::default_for_user()?.projects;
    let canonical_root = root.canonicalize().ok();
    ensure!(
        path.is_absolute()
            && std::iter::once(root.as_path())
                .chain(canonical_root.as_deref())
                .any(|root| path
                    .strip_prefix(root)
                    .is_ok_and(|p| p.components().count() == 2
                        && p.components()
                            .all(|c| matches!(c, std::path::Component::Normal(_)))))
            && path.extension().is_some_and(|e| e == "jsonl"),
        "invalid hook source"
    );
    let tool = match get("hook_event_name") {
        "PermissionRequest" => get("tool_name"),
        "Notification" => get("message")
            .split_once("permission to use ")
            .map_or("", |(_, name)| name.trim().trim_end_matches('.')),
        _ => "",
    };
    let prompt = get("prompt_id");
    ensure!(prompt.len() <= 256, "invalid prompt identity");
    Ok(Some(HookEvent {
        session_id: get("session_id").into(),
        prompt_id: (!prompt.is_empty()).then(|| prompt.into()),
        identity: agenthub_core::native_probe::file_identity(&path).ok(),
        path,
        kind: kind.into(),
        body: super::notification_format::summary(&body),
        idle,
        received_ms: jiff::Timestamp::now().as_millisecond(),
        background: None,
        tasks,
        tool: (!tool.is_empty() && tool.len() <= 256).then(|| tool.into()),
    }))
}

pub(super) fn context(hook: &HookEvent) -> Result<claude::ClaudeNotificationContext> {
    let context = claude::notification_context(&ClaudePaths::default_for_user()?, &hook.path)?;
    ensure!(
        context.stream.id == hook.session_id
            && hook
                .identity
                .as_ref()
                .is_none_or(|id| id == &context.stream.identity),
        "hook source identity changed"
    );
    let prompt = hook
        .prompt_id
        .as_ref()
        .and_then(|id| context.prompts.get(id));
    ensure!(
        prompt.is_some_and(|p| !p.ambiguous),
        "hook prompt identity is not yet verified"
    );
    Ok(context)
}

/// Leaves time to record the outcome within the 4.8 seconds `main` allows.
const BUDGET: Duration = Duration::from_millis(4_500);

pub(super) async fn run(config_path: &Path) -> Result<()> {
    let started = Instant::now();
    let cache = super::monitor_start::DaemonMonitorCache::default();
    let load_config = || cache.load_config(config_path);
    let config = load_config()?;
    ensure!(installed(config_path), "managed hook is not installed");
    let db = super::open_panel_db(&config)?;
    let bytes = agenthub_core::read_tasks::spawn_blocking(|| {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    })
    .await??;
    ensure!(bytes.len() <= 1024 * 1024, "hook input exceeds limit");
    let Some(hook) = parse(&serde_json::from_slice(&bytes)?)? else {
        return Ok(());
    };
    let timeout = BUDGET.saturating_sub(started.elapsed());
    super::notification_delivery::claude_hook(&load_config, &db, hook, timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failure_categories_never_include_raw_api_errors() {
        let _env_guard = crate::api::test_support::CONFIG_ENV_LOCK.blocking_lock();
        let root = ClaudePaths::default_for_user().unwrap().projects;
        let value = serde_json::json!({"hook_event_name":"StopFailure", "error":"rate_limit", "error_details":"private fixture detail", "last_assistant_message":"private fixture error", "session_id":"fixture", "prompt_id":"prompt-fixture", "transcript_path":root.join("fixture/session.jsonl")});
        let event = parse(&value).unwrap().unwrap();
        assert_eq!(event.kind, "failure");
        assert_eq!(event.body, "请求达到速率限制，请打开线程查看详情。");
    }

    #[test]
    fn subagent_stops_and_pauses_for_delegated_work_are_not_session_terminals() {
        let _env_guard = crate::api::test_support::CONFIG_ENV_LOCK.blocking_lock();
        let root = ClaudePaths::default_for_user().unwrap().projects;
        let base = |event: &str| serde_json::json!({"hook_event_name":event, "error":"rate_limit", "last_assistant_message":"Fixture answer", "session_id":"fixture", "prompt_id":"prompt-fixture", "transcript_path":root.join("fixture/session.jsonl")});
        for event in ["Stop", "StopFailure"] {
            assert!(parse(&base(event)).unwrap().is_some(), "{event}");
            let mut subagent = base(event);
            subagent["agent_id"] = "agent-fixture".into();
            assert!(parse(&subagent).unwrap().is_none(), "{event}");
        }
        let task = |kind: &str| serde_json::json!({"id":"t1","type":kind,"status":"running","description":"Fixture task"});
        let stop = |tasks: Option<&[&str]>| {
            let mut stop = base("Stop");
            if let Some(tasks) = tasks {
                stop["background_tasks"] = tasks.iter().map(|kind| task(kind)).collect();
            }
            parse(&stop).unwrap().map(|event| event.tasks)
        };
        // Delegated work continues the thread. Other work may only delay the
        // completion, which its ID and the transcript tell later.
        assert_eq!(stop(None), Some(None));
        assert_eq!(stop(Some(&[])), Some(Some(vec![])));
        for kind in ["shell", "monitor", "MCP task", "future-kind"] {
            assert_eq!(stop(Some(&[kind])), Some(Some(vec!["t1".into()])), "{kind}");
        }
        let mut unnamed = base("Stop");
        unnamed["background_tasks"] = serde_json::json!([{"type":"shell"}]);
        let unnamed = parse(&unnamed).unwrap().unwrap();
        assert_eq!(unnamed.tasks, Some(vec![String::new()]));
        for tasks in [&["subagent"][..], &["shell", "workflow"]] {
            assert_eq!(stop(Some(tasks)), None, "{tasks:?}");
        }
        // Only Stop carries the in-flight list; a failure stays a failure.
        let mut failure = base("StopFailure");
        failure["background_tasks"] = serde_json::json!([{"id":"a1","type":"subagent","status":"running","description":"Fixture agent"}]);
        assert_eq!(parse(&failure).unwrap().unwrap().kind, "failure");
    }

    #[test]
    fn permission_requests_report_plans_and_questions_and_ignore_other_tools() {
        let _env_guard = crate::api::test_support::CONFIG_ENV_LOCK.blocking_lock();
        let root = ClaudePaths::default_for_user().unwrap().projects;
        let request = |tool: &str, input: Value| serde_json::json!({"hook_event_name":"PermissionRequest", "tool_name":tool, "tool_input":input, "session_id":"fixture", "prompt_id":"prompt-fixture", "transcript_path":root.join("fixture/session.jsonl")});
        let plan = parse(&request(
            "ExitPlanMode",
            serde_json::json!({"plan":"Fixture plan\nShip the change"}),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(plan.kind, "reply_needed");
        assert!(plan.body.contains("Fixture plan") && !plan.idle);
        assert_eq!(plan.prompt_id.as_deref(), Some("prompt-fixture"));
        for empty in [serde_json::json!({}), serde_json::json!({"plan":"  "})] {
            let event = parse(&request("ExitPlanMode", empty)).unwrap().unwrap();
            assert_eq!(event.body, "计划已完成，等待确认");
        }
        let question = parse(&request(
            "AskUserQuestion",
            serde_json::json!({"questions":[{"question":"Which fixture option?","header":"Fixture","options":[{"label":"One","description":"First"},{"label":"Two","description":"Second"}],"multiSelect":false}]}),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(question.kind, "reply_needed");
        assert!(question.body.contains("Which fixture option?") && question.body.contains("One"));
        // Other tools, and a question payload without questions, keep the
        // permission notification instead.
        for (tool, input) in [
            ("Bash", serde_json::json!({})),
            ("Edit", serde_json::json!({})),
            ("", serde_json::json!({})),
            ("AskUserQuestion", serde_json::json!({"questions":[]})),
        ] {
            assert!(parse(&request(tool, input)).unwrap().is_none(), "{tool}");
        }
        // Grok runs Claude's hooks in its compatibility mode; a transcript
        // outside Claude's projects is refused, and the CLI still exits 0.
        let mut foreign = request("ExitPlanMode", serde_json::json!({"plan":"Fixture plan"}));
        foreign["transcript_path"] = "/home/example/.grok/sessions/fixture/updates.jsonl".into();
        assert!(parse(&foreign).is_err());
        let mut stop = foreign.clone();
        stop["hook_event_name"] = "Stop".into();
        assert!(parse(&stop).is_err());
    }

    #[tokio::test]
    async fn plan_permission_request_shares_one_claim_with_its_notice_and_polling() {
        use agenthub_core::native_probe::{NativeProvider, NativeScan};
        let server = crate::tests::TestHttpServer::start_n(
            1,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"code\":200}",
        );
        let (mut config, sandbox_root) = crate::api::test_support::sandboxed_test_config();
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = server.url();
        config.probe.notifications.notify_claude = true;
        config.probe.notifications.notify_claude_reply_needed = true;
        let db = agenthub_core::db::PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        let claude_config_dir = sandbox_root.join("claude");
        let _env_guard = crate::api::test_support::AsyncEnvGuard::set_many(&[(
            "CLAUDE_CONFIG_DIR",
            &claude_config_dir,
        )])
        .await;
        let load = || Ok(config.clone());
        db.sync_notification_channels_from_config(&load).unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Claude,
            &NativeScan::default(),
            &load,
            false,
            true,
        )
        .unwrap();

        let projects = ClaudePaths::default_for_user().unwrap().projects;
        std::fs::create_dir_all(projects.join("fixture")).unwrap();
        let session = "00000000-0000-4000-8000-000000000021";
        let path = projects.join("fixture/plan.jsonl");
        let at = |offset: i64| {
            jiff::Timestamp::from_millisecond(
                jiff::Timestamp::now().as_millisecond() + 1_000 + offset,
            )
            .unwrap()
            .to_string()
        };
        let prompt = serde_json::json!({"type":"user","uuid":"request","parentUuid":null,"promptId":"prompt-plan","sessionId":session,"version":"2.1.322","cwd":"/fixture/project","timestamp":at(0),"message":{"role":"user","content":"Plan fixture"}});
        let call = serde_json::json!({"type":"assistant","uuid":"plan","parentUuid":"request","sessionId":session,"version":"2.1.322","cwd":"/fixture/project","timestamp":at(1),"message":{"role":"assistant","content":[{"type":"tool_use","id":"plan-call","name":"ExitPlanMode","input":{"plan":"Fixture plan\nShip the change"}}],"stop_reason":"tool_use"}});
        std::fs::write(&path, format!("{prompt}\n{call}\n")).unwrap();
        let hook = |event: &str, extra: Value| {
            let mut value = serde_json::json!({"session_id":session, "prompt_id":"prompt-plan", "transcript_path":path, "hook_event_name":event});
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parse(&value).unwrap().unwrap()
        };
        let request = hook(
            "PermissionRequest",
            serde_json::json!({"tool_name":"ExitPlanMode","tool_input":{"plan":"Fixture plan\nShip the change"}}),
        );
        assert_eq!(request.kind, "reply_needed");
        crate::notification_delivery::claude_hook(&load, &db, request, Duration::from_secs(3))
            .await
            .unwrap();
        // The idle permission notice of the same prompt claims the same
        // prompt-level key and sends nothing more.
        let notice = hook(
            "Notification",
            serde_json::json!({"notification_type":"permission_prompt","message":"Claude needs your permission"}),
        );
        assert_eq!(notice.kind, "authorization");
        crate::notification_delivery::claude_hook(&load, &db, notice, Duration::from_secs(3))
            .await
            .unwrap();
        // Polling finds the plan in the transcript and is claimed already.
        let scan = agenthub_core::native_probe::scan(NativeProvider::Claude).unwrap();
        assert_eq!(scan.errors, 0);
        db.stage_native_notifications_from_config(NativeProvider::Claude, &scan, &load, true, true)
            .unwrap();
        crate::provider_monitor::deliver_pending(&load, &db, None, None)
            .await
            .unwrap();
        assert!(server.request().contains("Fixture plan"));
        // Every report of the plan shares the event of the claim the hook sent.
        let events = db.list_probe_events(20).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "reply_needed");
        assert_eq!(
            events[0].payload["bark_status"], "sent",
            "a second claim would reach the closed Bark fixture and fail"
        );
        let _ = std::fs::remove_dir_all(sandbox_root);
    }

    #[tokio::test]
    async fn polling_after_the_hook_is_removed_joins_its_claims_and_keeps_turn_keys_otherwise() {
        use agenthub_core::native_probe::{NativeProvider, NativeScan};
        let server = crate::tests::TestHttpServer::start_n(
            2,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"code\":200}",
        );
        let (mut config, sandbox_root) = crate::api::test_support::sandboxed_test_config();
        config.probe.enabled = true;
        config.probe.notifications.enabled = true;
        config.probe.notifications.server_url = server.url();
        config.probe.notifications.notify_claude = true;
        config.probe.notifications.notify_claude_completion = true;
        let db = agenthub_core::db::PanelDb::open_with_secret_box(
            ":memory:",
            agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
        )
        .unwrap();
        db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
            .unwrap();
        let claude_config_dir = sandbox_root.join("claude");
        let _env_guard = crate::api::test_support::AsyncEnvGuard::set_many(&[(
            "CLAUDE_CONFIG_DIR",
            &claude_config_dir,
        )])
        .await;
        let load = || Ok(config.clone());
        db.sync_notification_channels_from_config(&load).unwrap();
        db.stage_native_notifications_from_config(
            NativeProvider::Claude,
            &NativeScan::default(),
            &load,
            false,
            true,
        )
        .unwrap();

        let projects = ClaudePaths::default_for_user().unwrap().projects;
        std::fs::create_dir_all(projects.join("fixture")).unwrap();
        let at = |offset: i64| {
            jiff::Timestamp::from_millisecond(
                jiff::Timestamp::now().as_millisecond() + 1_000 + offset,
            )
            .unwrap()
            .to_string()
        };
        let finished = |name: &str, session: &str, prompt: &str, answer: &str| {
            let path = projects.join(format!("fixture/{name}.jsonl"));
            let request = serde_json::json!({"type":"user","uuid":"request","parentUuid":null,"promptId":prompt,"sessionId":session,"version":"2.1.322","cwd":"/fixture/project","timestamp":at(0),"message":{"role":"user","content":"Fixture request"}});
            let reply = serde_json::json!({"type":"assistant","uuid":"reply","parentUuid":"request","sessionId":session,"version":"2.1.322","cwd":"/fixture/project","timestamp":at(1),"message":{"role":"assistant","content":answer,"stop_reason":"end_turn"}});
            std::fs::write(&path, format!("{request}\n{reply}\n")).unwrap();
            path
        };
        let hooked_session = "00000000-0000-4000-8000-000000000031";
        let hooked = finished(
            "hooked",
            hooked_session,
            "prompt-hooked",
            "Hooked fixture answer",
        );
        let stop = parse(&serde_json::json!({"hook_event_name":"Stop", "session_id":hooked_session, "prompt_id":"prompt-hooked", "transcript_path":hooked, "last_assistant_message":"Hooked fixture answer", "background_tasks":[]}))
            .unwrap()
            .unwrap();
        crate::notification_delivery::claude_hook(&load, &db, stop, Duration::from_secs(3))
            .await
            .unwrap();

        // The hook is removed before the reconciliation scan, which stages
        // without hook keys. A session no hook reported keeps its turn key.
        finished(
            "unhooked",
            "00000000-0000-4000-8000-000000000032",
            "prompt-unhooked",
            "Polled fixture answer",
        );
        let scan = agenthub_core::native_probe::scan(NativeProvider::Claude).unwrap();
        assert_eq!(scan.errors, 0);
        db.stage_native_notifications_from_config(
            NativeProvider::Claude,
            &scan,
            &load,
            false,
            true,
        )
        .unwrap();
        crate::provider_monitor::deliver_pending(&load, &db, None, None)
            .await
            .unwrap();

        let instance = db.notification_instance_id().unwrap();
        let expected: std::collections::BTreeSet<_> = scan
            .streams
            .iter()
            .map(|stream| {
                assert_eq!(stream.events.len(), 1);
                if stream.id == hooked_session {
                    format!(
                        "native:{}",
                        stream.prompt_event_key("prompt-hooked", "completion", &instance)
                    )
                } else {
                    format!("native:{}", stream.event_key(&stream.events[0]))
                }
            })
            .collect();
        let events = db.list_probe_events(20).unwrap();
        // Polling joins the event the hook recorded for its prompt and adds
        // one for the other session.
        assert_eq!(events.len(), 2);
        let keys: std::collections::BTreeSet<_> = events
            .iter()
            .map(|event| {
                assert_eq!(
                    event.payload["bark_status"], "sent",
                    "a third request would reach the closed Bark fixture and fail"
                );
                event.payload["notification_event_key"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(keys, expected);
        assert!(server.request().contains("Hooked fixture answer"));
        let _ = std::fs::remove_dir_all(sandbox_root);
    }
}
