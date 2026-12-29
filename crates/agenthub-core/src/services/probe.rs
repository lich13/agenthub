use crate::{
    claude::hooks::{self, ClaudeHooksAction, ClaudeHooksRequest, ClaudeHooksStatus, HookProvider},
    codex::{self, CodexPaths, ThreadStatus, ThreadSummary},
    config::Config,
    platform::PlatformPaths,
    probe as probe_core,
    provider_sessions::ProviderSessionSummary,
    services::commands,
};
use anyhow::Result;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

pub const PROBE_REPLY_NEEDED_FRESH_WINDOW_SECONDS: i64 = 10 * 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeStatusRequest {
    pub refresh: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
pub struct ProbeUseCases<'a> {
    platform: &'a PlatformPaths,
}

impl<'a> ProbeUseCases<'a> {
    pub fn new(platform: &'a PlatformPaths) -> Self {
        Self { platform }
    }

    /// The managed hook of `provider` for this host's monitor: its binary and
    /// this instance's config.
    pub fn provider_hooks_status(self, provider: HookProvider) -> Result<ClaudeHooksStatus> {
        hooks::manage_provider(
            provider,
            &self.platform.daemon_binary(),
            &self.platform.config_file,
            ClaudeHooksRequest {
                action: ClaudeHooksAction::Status,
                confirmed: false,
            },
        )
    }

    /// Installs or removes the managed hook of `provider`; only a confirmed
    /// `install` or `remove` is accepted.
    pub fn manage_provider_hooks(
        self,
        provider: HookProvider,
        request: ClaudeHooksRequest,
    ) -> Result<ClaudeHooksStatus> {
        anyhow::ensure!(
            request.action != ClaudeHooksAction::Status,
            "claude.hooks 只支持 install 或 remove"
        );
        anyhow::ensure!(
            request.confirmed,
            "{} hooks 安装或移除需要明确确认",
            provider.label()
        );
        hooks::manage_provider(
            provider,
            &self.platform.daemon_binary(),
            &self.platform.config_file,
            request,
        )
    }

    /// Rewrites this instance's own stale hook entries; see
    /// [`hooks::repair_provider`]. Returns whether the file was rewritten.
    pub fn repair_provider_hooks(self, provider: HookProvider) -> Result<bool> {
        hooks::repair_provider(
            provider,
            &self.platform.daemon_binary(),
            &self.platform.config_file,
        )
    }

    pub fn action(self, action: ProbeAction) -> Result<ProbeActionPlan> {
        plan_probe_action(action)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ProbeAction {
    #[serde(rename = "barkTest", alias = "bark-test")]
    BarkTest,
    #[serde(rename = "installHooks", alias = "hooks-install")]
    InstallHooks,
    #[serde(rename = "removeHooks", alias = "hooks-remove")]
    RemoveHooks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeFixedJobSpec {
    pub kind: String,
    pub title: String,
    pub args: Vec<String>,
    pub exclusive_group: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeSnapshotStatus {
    Fresh,
    Cached,
    Initial,
}

impl ProbeSnapshotStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Cached => "cached",
            Self::Initial => "initial",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeThreadNotificationPlan {
    pub body: Option<String>,
    pub body_source: Option<String>,
    pub reason_label: Option<String>,
    pub fresh: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeEventRecordPlan {
    pub event: probe_core::ProbeBuiltEvent,
    pub passive_marker_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeEventRecordWritePlan {
    pub outcome: probe_core::ProbeEventOutcome,
    pub record: Option<ProbeEventRecordWrite>,
    pub passive_marker: Option<ProbePassiveMarkerWrite>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeEventRecordWrite {
    pub kind: String,
    pub thread_id: Option<String>,
    pub title: String,
    pub message: String,
    pub dedupe_key: String,
    pub source: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbePassiveMarkerWrite {
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeActionPlan {
    pub action: ProbeAction,
    pub job: ProbeFixedJobSpec,
}

pub fn probe_status_snapshot_view(
    mut value: Value,
    snapshot_age_seconds: i64,
    is_refreshing: bool,
    snapshot_status: ProbeSnapshotStatus,
) -> Value {
    if let Value::Object(ref mut object) = value {
        object.insert(
            "snapshot_age_seconds".to_string(),
            json!(snapshot_age_seconds),
        );
        object.insert("is_refreshing".to_string(), json!(is_refreshing));
        object.insert(
            "snapshot_status".to_string(),
            json!(snapshot_status.as_str()),
        );
    }
    value
}

pub fn plan_probe_action(action: ProbeAction) -> Result<ProbeActionPlan> {
    Ok(ProbeActionPlan {
        action,
        job: probe_fixed_job_spec(action),
    })
}

fn native_stream_live_bucket(
    stream: &crate::native_probe::NativeStreamSnapshot,
    now_ms: i64,
) -> Option<&'static str> {
    if stream.record_count != stream.settled_count {
        return None;
    }
    let last = stream.events.last()?;
    let fresh_ms = PROBE_REPLY_NEEDED_FRESH_WINDOW_SECONDS.saturating_mul(1000);
    if now_ms.saturating_sub(last.timestamp_ms) > fresh_ms {
        return None;
    }
    match last.kind.as_str() {
        "reply_needed" | "authorization" => Some("reply_needed"),
        "failure" => Some("recoverable"),
        _ => None,
    }
}

fn is_updated_within_fresh_window(updated_at: &Option<String>, now_ms: i64) -> bool {
    let Some(ts) = updated_at
        .as_deref()
        .and_then(|s| (s).parse::<jiff::Timestamp>().ok())
        .map(|dt| dt.as_millisecond())
    else {
        return true;
    };
    let fresh_ms = PROBE_REPLY_NEEDED_FRESH_WINDOW_SECONDS.saturating_mul(1000) + 60_000;
    now_ms.saturating_sub(ts) <= fresh_ms
}

struct ResolvedLiveProviderPaths {
    claude: Option<crate::claude::ClaudePaths>,
    grok: Option<crate::grok::GrokPaths>,
    ag: Option<crate::antigravity::sessions::AntigravityPaths>,
    dsh: Option<crate::dsh::DshPaths>,
    grokbot: Option<crate::grokbot::GrokBotPaths>,
    pi: Option<crate::pi::PiPaths>,
}

impl ResolvedLiveProviderPaths {
    fn default_for_user() -> Self {
        Self {
            claude: crate::claude::ClaudePaths::default_for_user().ok(),
            grok: crate::grok::GrokPaths::default_for_user().ok(),
            ag: crate::antigravity::sessions::AntigravityPaths::default_for_user().ok(),
            dsh: crate::dsh::DshPaths::default_for_user().ok(),
            grokbot: (crate::platform::PlatformKind::current()
                == crate::platform::PlatformKind::Macos)
                .then(|| crate::grokbot::GrokBotPaths::default_for_user().ok())
                .flatten(),
            pi: crate::pi::PiPaths::default_for_user().ok(),
        }
    }

    #[cfg(test)]
    fn from_sandbox_root(root: &Path) -> Self {
        Self {
            claude: Some(crate::claude::ClaudePaths {
                projects: root.join(".claude/projects"),
                config: root.join(".claude"),
            }),
            grok: Some(crate::grok::GrokPaths {
                home: root.join(".grok"),
            }),
            ag: Some(crate::antigravity::sessions::AntigravityPaths::offline_user_home(root)),
            dsh: Some(crate::dsh::DshPaths {
                home: root.join(".dsh"),
            }),
            grokbot: (crate::platform::PlatformKind::current()
                == crate::platform::PlatformKind::Macos)
                .then(|| crate::grokbot::GrokBotPaths {
                    persistence: root
                        .join("Library/Application Support/Grok Bot/sand-client-persistence"),
                }),
            pi: Some(crate::pi::PiPaths::at(root.join(".pi/agent"))),
        }
    }
}

fn live_session(
    provider: &str,
    bucket: &str,
    id: String,
    session_key: String,
    title: String,
    updated_at: Option<String>,
    cwd: Option<String>,
) -> probe_core::ProbeLiveSession {
    probe_core::ProbeLiveSession {
        provider: provider.to_string(),
        title: if title.trim().is_empty() {
            id.clone()
        } else {
            title
        },
        id,
        session_key,
        bucket: bucket.to_string(),
        updated_at,
        cwd: cwd.filter(|c| !c.is_empty()),
    }
}

fn listed_session(
    provider: &str,
    bucket: &str,
    item: ProviderSessionSummary,
) -> probe_core::ProbeLiveSession {
    live_session(
        provider,
        bucket,
        item.id,
        item.session_key,
        item.title,
        item.updated_at,
        Some(item.cwd),
    )
}

/// What the listed status says on its own; `None` leaves it to the session's event stream.
fn status_bucket(status: &str, fresh: bool) -> Option<&'static str> {
    match status {
        "running" => Some("running"),
        "waiting" => Some("reply_needed"),
        "reply_needed" if fresh => Some("reply_needed"),
        "failed" if fresh => Some("recoverable"),
        _ => None,
    }
}

/// Claude and Grok keep reporting an old wait, so theirs also has to be recent.
fn recent_status_bucket(status: &str, fresh: bool) -> Option<&'static str> {
    status_bucket(status, fresh).filter(|bucket| fresh || *bucket == "running")
}

fn stream_live_buckets(
    streams: &[crate::native_probe::NativeStreamSnapshot],
    now_ms: i64,
) -> HashMap<String, &'static str> {
    streams
        .iter()
        .filter_map(|s| native_stream_live_bucket(s, now_ms).map(|b| (s.id.clone(), b)))
        .collect()
}

pub(crate) fn live_sessions(config: &Config) -> Vec<probe_core::ProbeLiveSession> {
    live_sessions_with_paths(config, &ResolvedLiveProviderPaths::default_for_user())
}

fn live_sessions_with_paths(
    config: &Config,
    resolved: &ResolvedLiveProviderPaths,
) -> Vec<probe_core::ProbeLiveSession> {
    let limit = config.probe.recent_limit.clamp(1, 50);
    let now_ms = Timestamp::now().as_millisecond();
    let is_fresh = |updated_at: &Option<String>| is_updated_within_fresh_window(updated_at, now_ms);
    let needs_stream = |item: &ProviderSessionSummary| {
        status_bucket(&item.status, true).is_none()
            && item.read_error.is_none()
            && is_fresh(&item.updated_at)
    };
    let mut sessions = Vec::new();

    let codex_paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
    let (running, reply_needed, recoverable) =
        probe_codex_buckets_with_paths(&codex_paths, limit).unwrap_or_default();
    for (bucket, threads) in [
        ("running", running),
        ("reply_needed", reply_needed),
        ("recoverable", recoverable),
    ] {
        sessions.extend(threads.into_iter().map(|thread| {
            live_session(
                "codex",
                bucket,
                thread.id.clone(),
                thread.id,
                thread.title,
                thread.updated_at,
                thread.cwd,
            )
        }));
    }

    if let Some(paths) = resolved.claude.as_ref().filter(|paths| paths.available()) {
        let items = crate::claude::list_claude_sessions_without_storage(paths, limit, None);
        for item in items.unwrap_or_default() {
            let fresh = is_fresh(&item.updated_at);
            let bucket = recent_status_bucket(&item.status, fresh).or_else(|| {
                if item.read_error.is_some() {
                    return Some("recoverable");
                }
                if !fresh {
                    return None;
                }
                let stream = crate::claude::probe_snapshot_for_path(paths, &item.path).ok()?;
                native_stream_live_bucket(&stream, now_ms)
            });
            if let Some(bucket) = bucket {
                sessions.push(live_session(
                    "claude_code",
                    bucket,
                    item.id,
                    item.session_key,
                    item.title,
                    item.updated_at,
                    Some(item.cwd),
                ));
            }
        }
    }

    if let Some(paths) = resolved.grok.as_ref().filter(|p| p.sessions().is_dir()) {
        if let Ok((items, scan)) = crate::grok::probe_sessions(paths, limit, |item| {
            status_bucket(&item.status, true).is_none() && is_fresh(&item.updated_at)
        }) {
            let streams = stream_live_buckets(&scan.streams, now_ms);
            for item in items {
                let bucket = recent_status_bucket(&item.status, is_fresh(&item.updated_at))
                    .or_else(|| streams.get(&item.id).copied());
                if let Some(bucket) = bucket {
                    sessions.push(live_session(
                        "grok",
                        bucket,
                        item.id.clone(),
                        item.id,
                        item.title,
                        item.updated_at,
                        Some(item.cwd),
                    ));
                }
            }
        }
    }

    let list_req = crate::provider_sessions::ProviderListRequest {
        archived: Some(false),
        q: None,
        limit: Some(limit),
    };
    if let Some(paths) = resolved.ag.as_ref().filter(|paths| paths.available()) {
        use crate::antigravity::sessions as antigravity;
        let items =
            antigravity::list_sessions_without_storage(paths, &list_req).unwrap_or_default();
        let candidates: Vec<_> = items.iter().filter(|item| needs_stream(item)).collect();
        let streams = antigravity::probe_live_stream_snapshots_batch(paths, &candidates, now_ms);
        for item in items {
            let fresh = is_fresh(&item.updated_at);
            let bucket = status_bucket(&item.status, fresh).or_else(|| {
                if !fresh {
                    return None;
                }
                if item.read_error.is_some() {
                    return Some("recoverable");
                }
                let stream = streams.get(&item.id)?;
                if stream.settled_count < stream.record_count {
                    return Some("running");
                }
                native_stream_live_bucket(stream, now_ms)
            });
            if let Some(bucket) = bucket {
                sessions.push(listed_session("antigravity", bucket, item));
            }
        }
    }

    let mut add_with_streams =
        |provider, items: Vec<ProviderSessionSummary>, streams: HashMap<String, &'static str>| {
            for item in items {
                let bucket = status_bucket(&item.status, is_fresh(&item.updated_at))
                    .or_else(|| streams.get(&item.id).copied())
                    .or_else(|| item.read_error.is_some().then_some("recoverable"));
                if let Some(bucket) = bucket {
                    sessions.push(listed_session(provider, bucket, item));
                }
            }
        };
    if let Some(paths) = resolved
        .dsh
        .as_ref()
        .filter(|paths| paths.home.join("sessions").is_dir())
    {
        if let Ok((items, scan)) =
            crate::dsh::sessions::probe_sessions(paths, &list_req, needs_stream)
        {
            add_with_streams("dsh", items, stream_live_buckets(&scan.streams, now_ms));
        }
    }
    if let Some(paths) = resolved.pi.as_ref().filter(|p| p.sessions.is_dir()) {
        let items = crate::pi::sessions::list_sessions_without_storage(paths, &list_req)
            .unwrap_or_default();
        // Only idle sessions need their tail read; the list already reports
        // runs, open dialogs, and failed tails.
        let candidates: HashSet<&str> = items
            .iter()
            .filter(|item| needs_stream(item))
            .map(|item| item.session_key.as_str())
            .collect();
        let streams = if candidates.is_empty() {
            HashMap::new()
        } else {
            crate::pi::notifications::scan_keys(paths, &candidates)
                .map(|scan| stream_live_buckets(&scan.streams, now_ms))
                .unwrap_or_default()
        };
        add_with_streams("pi", items, streams);
    }

    if let Some(paths) = resolved.grokbot.as_ref().filter(|p| p.persistence.is_dir()) {
        let items = crate::grokbot::list_without_storage(paths, &list_req).unwrap_or_default();
        sessions.extend(
            items
                .into_iter()
                .filter(|item| {
                    matches!(item.status.as_str(), "authorization" | "reply_needed")
                        && is_fresh(&item.updated_at)
                })
                .map(|item| probe_core::ProbeLiveSession {
                    cwd: None,
                    ..listed_session("grokbot", "reply_needed", item)
                }),
        );
    }

    sessions
}

fn probe_codex_buckets_with_paths(
    paths: &CodexPaths,
    limit: usize,
) -> Result<(Vec<ThreadSummary>, Vec<ThreadSummary>, Vec<ThreadSummary>)> {
    let limit = limit.clamp(1, 200);
    let threads = crate::codex::list_threads_without_storage(paths, false, None, usize::MAX)?;
    let mut running = Vec::new();
    let mut reply_needed = Vec::new();
    let mut recoverable = Vec::new();
    for row in threads {
        match row.status {
            ThreadStatus::Running if running.len() < limit => running.push(row),
            ThreadStatus::ReplyNeeded
                if reply_needed.len() < limit && probe_reply_needed_thread_is_fresh(&row) =>
            {
                reply_needed.push(row);
            }
            ThreadStatus::Recoverable if recoverable.len() < limit => recoverable.push(row),
            _ => {}
        }
    }
    Ok((running, reply_needed, recoverable))
}

pub fn probe_threads_for_status_with_paths(
    paths: &CodexPaths,
    status: &str,
    limit: usize,
) -> Result<Vec<ThreadSummary>> {
    let limit = limit.clamp(1, 200);
    let mut threads = crate::codex::list_threads_without_storage(paths, false, None, usize::MAX)?;
    if status == "reply-needed" {
        threads.retain(probe_reply_needed_thread_is_fresh);
    }
    threads.retain(|row| {
        matches!(
            (status, &row.status),
            ("running", ThreadStatus::Running)
                | ("reply-needed", ThreadStatus::ReplyNeeded)
                | ("recoverable", ThreadStatus::Recoverable)
                | ("recent", ThreadStatus::Recent)
        )
    });
    threads.truncate(limit);
    Ok(threads)
}

pub fn probe_passive_scan_threads_with_paths(
    paths: &CodexPaths,
    limit: usize,
) -> Result<Vec<(&'static str, Vec<ThreadSummary>)>> {
    let (_running, reply_needed, recoverable) = probe_codex_buckets_with_paths(paths, limit)?;
    Ok(vec![
        ("reply-needed", reply_needed),
        ("recoverable", recoverable),
    ])
}

pub fn probe_passive_thread_notification_plan(
    thread: &ThreadSummary,
    status: &str,
) -> ProbeThreadNotificationPlan {
    let (body, body_source) = probe_thread_notification_body(thread, status);
    let fresh = probe_thread_passive_bark_fresh(thread, status, body_source.as_deref());
    ProbeThreadNotificationPlan {
        body,
        body_source,
        reason_label: probe_passive_reason_label(status).map(str::to_string),
        fresh,
    }
}

fn probe_passive_reason_label(status: &str) -> Option<&'static str> {
    match status {
        "reply-needed" => Some("等待用户确认"),
        "recoverable" => Some("异常/可恢复"),
        _ => None,
    }
}

pub fn probe_event_bark_switch_enabled(config: &Config, kind: &str) -> bool {
    if !config.probe.notifications.notify_codex {
        return false;
    }
    match kind {
        "completion" => config.probe.notifications.notify_completion,
        "reply-needed" => config.probe.notifications.notify_reply_needed,
        "recoverable" => config.probe.notifications.notify_recoverable,
        _ => config.probe.notifications.notify_completion,
    }
}

pub fn probe_bark_status_label(sent: bool, skipped: bool, reason: Option<&str>) -> &'static str {
    if sent {
        "sent"
    } else if skipped && reason == Some("dedupe") {
        "dedupe_hit"
    } else if skipped {
        "skipped"
    } else {
        "failed"
    }
}

pub fn probe_event_record_plan(mut event: probe_core::ProbeBuiltEvent) -> ProbeEventRecordPlan {
    normalize_probe_event_dedupe_key(&mut event);
    let passive_marker_key = probe_passive_unresolved_action_marker_key(&event);
    ProbeEventRecordPlan {
        event,
        passive_marker_key,
    }
}

pub fn probe_event_record_write_plan(
    event: &probe_core::ProbeBuiltEvent,
    claimed: bool,
    bark: &impl Serialize,
    bark_status: &str,
) -> Result<ProbeEventRecordWritePlan> {
    let outcome = probe_core::ProbeEventOutcome::from_claim(event, claimed);
    if !claimed {
        return Ok(ProbeEventRecordWritePlan {
            outcome,
            record: None,
            passive_marker: None,
        });
    }

    let mut payload = event.payload.clone();
    merge_probe_bark_payload(&mut payload, bark)?;
    payload["dedupe"] = json!({
        "namespace": &event.dedupe_namespace,
        "key": &event.dedupe_key,
        "claimed": claimed,
        "duplicate": !claimed,
        "status": "claimed",
    });
    payload["bark_status"] = json!(bark_status);

    let passive_marker =
        probe_passive_unresolved_action_marker_key(event).map(|key| ProbePassiveMarkerWrite {
            key,
            value: json!({
                "dedupe_key": event.dedupe_key,
                "thread_id": event.thread_id,
                "turn_id": event.turn_id,
                "body_source": event.payload.get("body_source").and_then(Value::as_str),
                "body_sha256": event.payload.get("body_sha256").and_then(Value::as_str),
            }),
        });

    Ok(ProbeEventRecordWritePlan {
        outcome,
        record: Some(ProbeEventRecordWrite {
            kind: event.kind.clone(),
            thread_id: event.thread_id.clone(),
            title: event.title.clone(),
            message: event.message.clone(),
            dedupe_key: event.dedupe_key.clone(),
            source: event.source.clone(),
            payload,
        }),
        passive_marker,
    })
}

pub fn normalize_probe_event_dedupe_key(event: &mut probe_core::ProbeBuiltEvent) {
    if event.kind != "reply-needed" {
        return;
    }
    match event.payload.get("body_source").and_then(Value::as_str) {
        Some("proposed_plan") => normalize_proposed_plan_dedupe_key(event),
        Some("request_user_input") => normalize_request_user_input_dedupe_key(event),
        _ => {}
    }
}

fn event_action_keys(
    event: &probe_core::ProbeBuiltEvent,
    is_plan: bool,
    prefer_item_id: bool,
) -> (String, String, String, String) {
    let thread_id = event
        .thread_id
        .as_deref()
        .or_else(|| event.payload.get("thread_id").and_then(Value::as_str))
        .unwrap_or("unknown")
        .to_string();
    let turn_id = event
        .turn_id
        .as_deref()
        .or_else(|| event.payload.get("turn_id").and_then(Value::as_str))
        .unwrap_or("unknown")
        .to_string();
    let (primary, secondary) = if prefer_item_id {
        ("item_id", "call_id")
    } else {
        ("call_id", "item_id")
    };
    let action_id = event
        .payload
        .get(primary)
        .and_then(Value::as_str)
        .or_else(|| event.payload.get(secondary).and_then(Value::as_str))
        .unwrap_or(&turn_id)
        .to_string();
    let content_key = if is_plan {
        proposed_plan_hash_from_text(&event.bark_body)
    } else {
        event.payload["question_content_hash"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| request_user_input_hash_from_text(&event.bark_body))
    }
    .or_else(|| {
        event
            .payload
            .get("body_sha256")
            .and_then(Value::as_str)
            .and_then(|value| value.get(..16))
            .map(str::to_owned)
    })
    .unwrap_or_else(|| "unknown".to_string());
    (thread_id, turn_id, action_id, content_key)
}

pub fn probe_passive_unresolved_action_marker_key(
    event: &probe_core::ProbeBuiltEvent,
) -> Option<String> {
    // An interrupted thread keeps that state until its next turn, which can outlive both the
    // claim and the delivery record. Its last message tells one interruption from the next.
    if event.kind == "recoverable" && event.payload["scan_source"] == "passive-scan" {
        return Some(format!(
            "probe_passive_sent_marker:recoverable:{}:{}:{}",
            dedupe_component(event.thread_id.as_deref()?),
            event.payload["notification_source_ms"]
                .as_i64()
                .unwrap_or(0),
            event.payload["body_sha256"].as_str()?.get(..16)?,
        ));
    }
    if event.kind != "reply-needed" {
        return None;
    }
    if !matches!(
        event.payload.get("scan_source").and_then(Value::as_str),
        Some("passive-scan" | "pre-tool-use-hook")
    ) {
        return None;
    }
    let body_source = event.payload.get("body_source").and_then(Value::as_str)?;
    if !matches!(body_source, "proposed_plan" | "request_user_input") {
        return None;
    }
    let (thread_id, turn_id, action_id, content_key) =
        event_action_keys(event, body_source == "proposed_plan", true);
    Some(format!(
        "probe_passive_sent_marker:{}:{}:{}:{}:{}:{}",
        dedupe_component(body_source),
        dedupe_component(&thread_id),
        dedupe_component(&turn_id),
        dedupe_component(&action_id),
        dedupe_component(&content_key),
        dedupe_component(&event.kind),
    ))
}

pub fn enrich_probe_status_from_db(
    status: &mut crate::probe::ProbeStatus,
    db: &crate::db::PanelDb,
) -> Result<()> {
    if let Some(raw) = db.get_setting("probe_error_monitor_status")? {
        if let Ok(runtime) =
            serde_json::from_str::<crate::probe_error_monitor::ProbeErrorMonitorRuntimeStatus>(&raw)
        {
            status.error_monitor_status = runtime.status;
            status.error_monitor_last_error = runtime.last_error;
            status.error_monitor_incident_count = runtime.incident_count;
        }
    }
    status.provider_notifications = db.native_notification_status()?;
    Ok(())
}

impl ProbeAction {
    pub fn as_rpc_action(self) -> &'static str {
        match self {
            Self::BarkTest => commands::PROBE_BARK_TEST,
            Self::InstallHooks => commands::PROBE_INSTALL_HOOKS,
            Self::RemoveHooks => commands::PROBE_REMOVE_HOOKS,
        }
    }
}

fn merge_probe_bark_payload(payload: &mut Value, bark: &impl Serialize) -> Result<()> {
    let outcome = serde_json::to_value(bark)?;
    if let Some(existing) = payload.get_mut("bark").and_then(Value::as_object_mut) {
        if let Some(outcome_object) = outcome.as_object() {
            for (key, value) in outcome_object {
                existing.insert(key.clone(), value.clone());
            }
        }
    } else {
        payload["bark"] = outcome;
    }
    Ok(())
}

fn probe_thread_notification_body(
    thread: &ThreadSummary,
    status: &str,
) -> (Option<String>, Option<String>) {
    if status == "reply-needed" {
        if let Some(elicitation) = &thread.pending_elicitation {
            if !thread_rollout_still_request_user_input_needed(thread) {
                return (None, None);
            }
            return (
                Some(format_probe_pending_elicitation(elicitation)),
                Some("request_user_input".to_string()),
            );
        }
        if let Some(message) = thread
            .latest_message
            .as_deref()
            .filter(|value| value.contains("<proposed_plan>") && value.contains("</proposed_plan>"))
        {
            if !thread_rollout_still_reply_needed(thread) {
                return (None, None);
            }
            return (
                Some(format_proposed_plan_reply_needed(message)),
                Some("proposed_plan".to_string()),
            );
        }
        if let Some(path) = thread.rollout_path.as_deref() {
            if let Ok(Some(message)) =
                codex::rollout_completion_last_agent_message(path, thread.active_turn_id.as_deref())
            {
                if message.contains("<proposed_plan>") && message.contains("</proposed_plan>") {
                    if !thread_rollout_still_reply_needed(thread) {
                        return (None, None);
                    }
                    return (
                        Some(format_proposed_plan_reply_needed(&message)),
                        Some("proposed_plan".to_string()),
                    );
                }
            }
        }
    }
    if status == "recoverable" {
        if let Some(message) = thread.latest_message.as_deref() {
            return (
                Some(message.to_string()),
                Some("latest_exception".to_string()),
            );
        }
    }
    (
        thread.latest_message.clone(),
        thread
            .latest_message
            .as_ref()
            .map(|_| "latest_message".to_string()),
    )
}

fn probe_thread_passive_bark_fresh(
    thread: &ThreadSummary,
    status: &str,
    body_source: Option<&str>,
) -> bool {
    if status != "reply-needed" {
        return true;
    }
    if !thread_updated_within(thread, PROBE_REPLY_NEEDED_FRESH_WINDOW_SECONDS) {
        return false;
    }
    match body_source {
        Some("request_user_input") => thread_rollout_still_request_user_input_needed(thread),
        Some("proposed_plan") => thread_rollout_still_reply_needed(thread),
        Some(_) | None => false,
    }
}

fn thread_rollout_still_reply_needed(thread: &ThreadSummary) -> bool {
    if thread.rollout_path.is_none() {
        return true;
    }
    let mut refreshed = thread.clone();
    if codex::enrich_thread_from_rollout(&mut refreshed).is_err() {
        return true;
    }
    let reply_needed = matches!(refreshed.status, ThreadStatus::ReplyNeeded);
    let has_plan_message = refreshed.latest_message.as_deref().is_some_and(|value| {
        value.contains("<proposed_plan>") && value.contains("</proposed_plan>")
    });
    let same_turn = refreshed
        .active_turn_id
        .as_deref()
        .is_some_and(|turn_id| Some(turn_id) == thread.active_turn_id.as_deref())
        || (thread.active_turn_id.is_none() && refreshed.active_turn_id.is_none());
    reply_needed && has_plan_message && same_turn
}

fn thread_rollout_still_request_user_input_needed(thread: &ThreadSummary) -> bool {
    if thread.rollout_path.is_none() {
        return thread.pending_elicitation.is_some();
    }
    let mut refreshed = thread.clone();
    if codex::enrich_thread_from_rollout(&mut refreshed).is_err() {
        return false;
    }
    let reply_needed = matches!(refreshed.status, ThreadStatus::ReplyNeeded);
    let has_pending_elicitation = refreshed.pending_elicitation.is_some();
    let same_turn = refreshed
        .active_turn_id
        .as_deref()
        .is_some_and(|turn_id| Some(turn_id) == thread.active_turn_id.as_deref())
        || (thread.active_turn_id.is_none() && refreshed.active_turn_id.is_none());
    reply_needed && has_pending_elicitation && same_turn
}

pub fn format_probe_pending_elicitation(elicitation: &codex::PendingElicitation) -> String {
    let mut lines = Vec::new();
    for (index, question) in elicitation.questions.iter().enumerate() {
        if index > 0 {
            lines.push(String::new());
        }
        let number = index + 1;
        lines.push(format!("问题 {number}：{}", question.question.trim()));
        if let Some(header) = question
            .header
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("标题：{header}"));
        }
        for (option_index, option) in question.options.iter().enumerate() {
            let marker = option_index + 1;
            lines.push(format!("选项 {marker}：{}", option.label.trim()));
            if let Some(description) = option
                .description
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                lines.push(format!("说明：{description}"));
            }
        }
    }
    if lines.is_empty() {
        "Codex 请求用户输入。".to_string()
    } else {
        lines.join("\n")
    }
}

fn format_proposed_plan_reply_needed(raw: &str) -> String {
    let plan_text =
        codex::extract_proposed_plan_text(raw).unwrap_or_else(|| raw.trim().to_string());
    plan_text.trim().to_string()
}

fn normalize_proposed_plan_dedupe_key(event: &mut probe_core::ProbeBuiltEvent) {
    let (thread_id, turn_id, item_or_call_id, plan_hash) = event_action_keys(event, true, true);
    event.dedupe_key = format!(
        "{}:{}:{}:{}:{}",
        dedupe_component(&event.kind),
        dedupe_component(&thread_id),
        dedupe_component(&turn_id),
        dedupe_component(&item_or_call_id),
        dedupe_component(&format!("plan_hash:{plan_hash}")),
    );
    event.payload["dedupe_plan_hash"] = json!(plan_hash);
    event.payload["dedupe_item_or_call_id"] = json!(item_or_call_id);
}

fn normalize_request_user_input_dedupe_key(event: &mut probe_core::ProbeBuiltEvent) {
    let (thread_id, turn_id, call_id, input_hash) = event_action_keys(event, false, false);
    event.dedupe_key = format!(
        "{}:{}:{}:{}:{}",
        dedupe_component(&event.kind),
        dedupe_component(&thread_id),
        dedupe_component(&turn_id),
        dedupe_component(&call_id),
        dedupe_component(&format!("input_hash:{input_hash}")),
    );
    event.payload["dedupe_input_hash"] = json!(input_hash);
    event.payload["dedupe_item_or_call_id"] = json!(call_id);
}

fn proposed_plan_hash_from_text(value: &str) -> Option<String> {
    let plan = codex::extract_proposed_plan_text(value)
        .or_else(|| {
            value
                .split_once("Plan 摘要:")
                .map(|(_, plan)| plan.trim().to_string())
                .filter(|plan| !plan.is_empty())
        })
        .or_else(|| {
            value
                .split_once("待回复内容：")
                .map(|(_, plan)| plan.trim().to_string())
                .filter(|plan| !plan.is_empty())
        })?;
    Some(stable_hash64_hex(plan.trim()))
}

fn request_user_input_hash_from_text(value: &str) -> Option<String> {
    let body = value
        .split_once("待回复内容：")
        .map(|(_, body)| body)
        .unwrap_or(value);
    let normalized = body
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.starts_with("时间：")
                && !line.starts_with("时间:")
                && !line.starts_with("事件时间：")
                && !line.starts_with("事件时间:")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let normalized = normalized.trim();
    (!normalized.is_empty()).then(|| stable_hash64_hex(normalized))
}

fn stable_hash64_hex(value: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

pub(crate) fn dedupe_component(value: &str) -> String {
    let normalized = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if normalized.is_empty() {
        "unknown".to_string()
    } else {
        normalized
    }
}

fn probe_fixed_job_spec(action: ProbeAction) -> ProbeFixedJobSpec {
    let (kind, title, args, exclusive_group) = match action {
        ProbeAction::BarkTest => (
            "probe_bark_test",
            "AgentHub 推送测试",
            vec!["probe", "bark-test"],
            "probe_bark",
        ),
        ProbeAction::InstallHooks => (
            "probe_hooks_install",
            "探针 Hook 安装",
            vec!["probe", "hooks-install"],
            "probe_hooks",
        ),
        ProbeAction::RemoveHooks => (
            "probe_hooks_remove",
            "探针 Hook 移除",
            vec!["probe", "hooks-remove"],
            "probe_hooks",
        ),
    };
    ProbeFixedJobSpec {
        kind: kind.to_string(),
        title: title.to_string(),
        args: args.into_iter().map(str::to_string).collect(),
        exclusive_group: exclusive_group.to_string(),
    }
}

pub fn probe_process_command(
    platform: &PlatformPaths,
    config_path: &Path,
    action: ProbeAction,
) -> crate::jobs::ProcessCommand {
    let subcommand = match action {
        ProbeAction::BarkTest => "bark-test",
        ProbeAction::InstallHooks => "hooks-install",
        ProbeAction::RemoveHooks => "hooks-remove",
    };
    crate::jobs::ProcessCommand::new(
        platform.daemon_binary(),
        [
            std::ffi::OsString::from("--config"),
            config_path.as_os_str().to_owned(),
            "probe".into(),
            subcommand.into(),
        ],
    )
}

fn probe_reply_needed_thread_is_fresh(thread: &ThreadSummary) -> bool {
    if !matches!(thread.status, ThreadStatus::ReplyNeeded) {
        return false;
    }
    if !thread_updated_within(thread, PROBE_REPLY_NEEDED_FRESH_WINDOW_SECONDS) {
        return false;
    }
    thread.pending_elicitation.is_some()
        || thread.latest_message.as_deref().is_some_and(|value| {
            value.contains("<proposed_plan>")
                || value.contains("</proposed_plan>")
                || !value.trim().is_empty()
        })
}

fn thread_updated_within(thread: &ThreadSummary, max_age_seconds: i64) -> bool {
    let Some(updated_at) = thread
        .activity_updated_at
        .as_deref()
        .or(thread.updated_at.as_deref())
    else {
        return false;
    };
    let Ok(updated_at) = (updated_at).parse::<jiff::Timestamp>() else {
        return false;
    };
    let age_seconds = Timestamp::now().duration_since(updated_at).as_secs();
    (0..=max_age_seconds).contains(&age_seconds)
}

#[cfg(test)]
mod tests {
    use super::{
        plan_probe_action, probe_bark_status_label, probe_event_bark_switch_enabled,
        probe_passive_thread_notification_plan, ProbeAction,
    };
    use crate::{
        codex::{ThreadStatus, ThreadSummary},
        config::Config,
    };

    #[test]
    fn probe_action_plans_are_platform_scoped_and_include_execution_contracts() {
        let bark = plan_probe_action(ProbeAction::BarkTest).expect("fixed Probe jobs");

        assert_eq!(bark.job.kind, "probe_bark_test");
    }

    #[test]
    fn bark_delivery_and_status_labels_are_core_defined() {
        let mut config = Config::linux_defaults();
        config.probe.notifications.enabled = true;
        config.probe.notifications.notify_reply_needed = false;

        assert!(!probe_event_bark_switch_enabled(&config, "reply-needed"));
        assert_eq!(
            probe_bark_status_label(false, true, Some("dedupe")),
            "dedupe_hit"
        );
        assert_eq!(
            probe_bark_status_label(false, true, Some("sent_marker")),
            "skipped"
        );
        assert_eq!(
            probe_bark_status_label(false, false, Some("http_status")),
            "failed"
        );

        config.probe.notifications.notify_reply_needed = true;
        assert!(probe_event_bark_switch_enabled(&config, "reply-needed"));
    }

    #[test]
    fn passive_notification_plans_are_core_defined() {
        let thread = ThreadSummary {
            activity_updated_at: None,
            storage_size: None,
            id: "thread-a".to_string(),
            title: "Thread A".to_string(),
            status: ThreadStatus::Recoverable,
            updated_at: None,
            archived_at: None,
            message_count: 1,
            latest_message: Some("failed".to_string()),
            cwd: None,
            workspace_root: None,
            model: None,
            rollout_path: None,
            active_turn_id: None,
            active_job_id: None,
            pending_elicitation: None,
            last_event_kind: None,
        };
        let plan = probe_passive_thread_notification_plan(&thread, "recoverable");
        assert_eq!(plan.reason_label.as_deref(), Some("异常/可恢复"));
    }

    #[test]
    fn live_sessions_cover_every_provider_and_resolve_their_own_roots() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("agenthub-probe-agg-{unique}"));
        let codex_home = root.join(".codex");
        let grok_session_id = "11111111-2222-4333-8444-555555555555";
        let grok_dir = root
            .join(".grok/sessions/workspace-a")
            .join(grok_session_id);
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::create_dir_all(&grok_dir).unwrap();
        let now_rfc3339 = jiff::Timestamp::now().to_string();
        let now_ms = jiff::Timestamp::now().as_millisecond();
        std::fs::write(
            grok_dir.join("summary.json"),
            serde_json::json!({
                "info": {
                    "id": grok_session_id,
                    "title": "Grok Question Session",
                    "cwd": "/workspace/demo",
                    "updatedAt": now_rfc3339
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            grok_dir.join("events.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "turn_started",
                    "ts": now_ms - 500,
                    "session_id": grok_session_id,
                    "session_relationship": "primary",
                    "turn_number": 1
                }),
                serde_json::json!({
                    "type": "turn_ended",
                    "ts": now_ms,
                    "outcome": "completed"
                })
            ),
        )
        .unwrap();
        std::fs::write(
            grok_dir.join("updates.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "timestamp": now_ms - 200,
                    "params": {
                        "sessionId": grok_session_id,
                        "_meta": { "promptId": "turn-1", "chunkId": "chunk-1" },
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "请选择需要部署的目标环境：测试环境还是预发环境？" }
                        }
                    }
                }),
                serde_json::json!({
                    "timestamp": now_ms,
                    "params": {
                        "sessionId": grok_session_id,
                        "update": {
                            "sessionUpdate": "turn_completed",
                            "prompt_id": "turn-1",
                            "stop_reason": "end_turn"
                        }
                    }
                })
            ),
        )
        .unwrap();

        // Pi: a failed tail is listed as failed, and a reply cut off at its
        // length limit only shows as a failure through the notification scan.
        let pi_project = root.join(".pi/agent/sessions/--Users-example-project--");
        std::fs::create_dir_all(&pi_project).unwrap();
        let pi_iso = jiff::Timestamp::from_millisecond(now_ms)
            .unwrap()
            .to_string();
        for (id, stop) in [("pi-failed", "error"), ("pi-length", "length")] {
            let lines = [
                serde_json::json!({"type": "session", "version": 3, "id": id, "timestamp": pi_iso, "cwd": "/Users/example/project"}),
                serde_json::json!({"type": "message", "id": "u1", "parentId": null, "timestamp": pi_iso,
                    "message": {"role": "user", "content": "Fixture request", "timestamp": now_ms - 1_000}}),
                serde_json::json!({"type": "message", "id": "a1", "parentId": "u1", "timestamp": pi_iso,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "partial"}], "stopReason": stop, "timestamp": now_ms}}),
            ];
            std::fs::write(
                pi_project.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl")),
                lines
                    .iter()
                    .map(|line| format!("{line}\n"))
                    .collect::<String>(),
            )
            .unwrap();
        }

        let mut config = Config::current_defaults().unwrap();
        config.codex.home = codex_home;
        let resolved = super::ResolvedLiveProviderPaths::from_sandbox_root(&root);
        let sessions = super::live_sessions_with_paths(&config, &resolved);
        assert!(
            sessions.iter().any(|s| s.provider == "grok"
                && s.id == grok_session_id
                && s.bucket == "reply_needed"),
            "expected grok reply_needed in active_sessions, got {:?}",
            sessions
        );
        for id in ["pi-failed", "pi-length"] {
            assert!(
                sessions
                    .iter()
                    .any(|s| s.provider == "pi" && s.id == id && s.bucket == "recoverable"),
                "expected Pi {id} recoverable in active_sessions, got {:?}",
                sessions
            );
        }

        // Production path resolution must reuse each Provider's own default_for_user()
        // rather than deriving .claude / .grok / .dsh / Grok Bot from custom codex.home.
        let mut custom_codex_cfg = Config::current_defaults().unwrap();
        custom_codex_cfg.codex.home = root.join("isolated-custom-codex-storage");
        let prod_resolved = super::ResolvedLiveProviderPaths::default_for_user();
        assert_eq!(
            prod_resolved.dsh.as_ref().map(|p| &p.home),
            crate::dsh::DshPaths::default_for_user()
                .ok()
                .as_ref()
                .map(|p| &p.home)
        );
        assert_eq!(
            prod_resolved.pi.as_ref().map(|p| &p.sessions),
            crate::pi::PiPaths::default_for_user()
                .ok()
                .as_ref()
                .map(|p| &p.sessions)
        );
        assert_eq!(
            prod_resolved.grok.as_ref().map(|p| &p.home),
            crate::grok::GrokPaths::default_for_user()
                .ok()
                .as_ref()
                .map(|p| &p.home)
        );
        assert_eq!(
            prod_resolved.claude.as_ref().map(|p| &p.projects),
            crate::claude::ClaudePaths::default_for_user()
                .ok()
                .as_ref()
                .map(|p| &p.projects)
        );
        assert!(
            !prod_resolved
                .dsh
                .as_ref()
                .is_some_and(|p| p.home.starts_with(&custom_codex_cfg.codex.home)),
            "custom codex.home must never redirect DSH path resolution"
        );
        if cfg!(target_os = "macos") {
            assert_eq!(
                prod_resolved.grokbot.as_ref().map(|p| &p.persistence),
                crate::grokbot::GrokBotPaths::default_for_user()
                    .ok()
                    .as_ref()
                    .map(|p| &p.persistence)
            );
        }

        let remove_plan = plan_probe_action(ProbeAction::RemoveHooks).unwrap();
        assert_eq!(remove_plan.action, ProbeAction::RemoveHooks);
        assert_eq!(
            Some(remove_plan.job.kind.as_str()),
            Some("probe_hooks_remove")
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
