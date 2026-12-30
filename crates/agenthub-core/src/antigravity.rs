//! Pure projection of the native Antigravity App's read-only trajectory API.
pub mod sessions;
pub mod subagents;
mod trajectory;
use crate::native_probe::{
    self, BackgroundWork, NativeProvider, NativeStreamSnapshot, NativeTurnEvent,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use trajectory::evaluate_trajectory;

pub fn identity(id: &str, summary: &Value) -> Result<String> {
    ensure!(
        uuid::Uuid::parse_str(id).is_ok(),
        "invalid Antigravity identity"
    );
    let trajectory = summary["trajectoryId"]
        .as_str()
        .context("missing Antigravity trajectory identity")?;
    let created = summary["createdTime"]
        .as_str()
        .context("missing Antigravity creation time")?;
    let root = summary["trajectoryMetadata"]["rootConversationId"]
        .as_str()
        .context("missing Antigravity conversation origin")?;
    ensure!(
        !trajectory.is_empty() && native_probe::timestamp(&summary["createdTime"]).is_some(),
        "invalid Antigravity source identity"
    );
    ensure!(
        root.is_empty() || root == id,
        "Antigravity subagent is not a main conversation"
    );
    Ok(hex::encode(Sha256::digest(format!(
        "{id}\0{trajectory}\0{created}"
    ))))
}
fn safe_text(value: &Value) -> String {
    crate::security::redact_output(value.as_str().unwrap_or(""))
        .chars()
        .take(1200)
        .collect()
}
fn execution(step: &Value) -> &str {
    step["metadata"]["executionId"].as_str().unwrap_or("")
}
fn settled(step: &Value) -> bool {
    matches!(
        step["status"].as_str(),
        Some(
            "CORTEX_STEP_STATUS_DONE"
                | "CORTEX_STEP_STATUS_ERROR"
                | "CORTEX_STEP_STATUS_CANCELED"
                | "CORTEX_STEP_STATUS_CLEARED"
                | "CORTEX_STEP_STATUS_INTERRUPTED"
                | "CORTEX_STEP_STATUS_HALTED"
        )
    )
}
fn interaction(
    step: &Value,
    index: usize,
    fallback_timestamp_ms: Option<i64>,
) -> Result<Option<NativeTurnEvent>> {
    if step["status"] != "CORTEX_STEP_STATUS_WAITING" {
        return Ok(None);
    }
    let request = step["requestedInteraction"]
        .as_object()
        .filter(|r| !r.is_empty());
    let top_level_questions = (step["type"] == "CORTEX_STEP_TYPE_ASK_QUESTION")
        .then(|| step["askQuestion"]["questions"].as_array())
        .flatten();
    if request.is_none() && top_level_questions.is_none() {
        return Ok(None);
    }
    let (kind, body) = if let Some(questions) = request
        .and_then(|r| r.get("askQuestion"))
        .and_then(|v| v["questions"].as_array())
        .or(top_level_questions)
    {
        let texts = questions
            .iter()
            .filter_map(|q| q["question"].as_str())
            .filter(|q| !q.trim().is_empty())
            .collect::<Vec<_>>();
        let body = if texts.is_empty() {
            "需要回复，请打开 Antigravity 处理。".into()
        } else {
            texts.join("\n")
        };
        ("reply_needed", body)
    } else if request
        .is_some_and(|r| r.contains_key("elicitation") || r.contains_key("interaction"))
    {
        ("reply_needed", "需要回复，请打开 Antigravity 处理。".into())
    } else if request.is_some_and(|r| {
        [
            "permission",
            "filePermission",
            "approvalInteraction",
            "runCommand",
            "sendCommandInput",
            "readUrlContent",
            "openBrowserUrl",
            "confirmBrowserSetup",
            "openBrowserSetup",
            "runExtensionCode",
            "executeBrowserJavascript",
            "captureBrowserScreenshot",
            "clickBrowserPixel",
            "browserAction",
            "mcp",
            "deploy",
        ]
        .iter()
        .any(|k| r.contains_key(*k))
    }) {
        (
            "authorization",
            "操作需要授权，请打开 Antigravity 处理。".into(),
        )
    } else {
        anyhow::bail!("unsupported Antigravity interaction");
    };
    let execution = execution(step);
    ensure!(
        !execution.is_empty(),
        "missing Antigravity execution identity"
    );
    let proof_source = match request {
        Some(req) => serde_json::to_vec(req)?,
        None => serde_json::to_vec(&step["askQuestion"])?,
    };
    let proof = hex::encode(Sha256::digest(proof_source));
    let completed = step["completedInteractions"].as_array().map_or(0, Vec::len);
    Ok(Some(NativeTurnEvent {
        prompt_id: None,
        position: index as u64 + 1,
        turn_id: format!("{execution}:step:{index}:request:{completed}:{proof}"),
        kind: kind.into(),
        body: safe_text(&Value::String(body)),
        timestamp_ms: native_probe::timestamp(&step["metadata"]["createdAt"])
            .or_else(|| native_probe::timestamp(&step["metadata"]["startedAt"]))
            .or_else(|| native_probe::timestamp(&step["metadata"]["viewableAt"]))
            .or(fallback_timestamp_ms)
            .context("missing Antigravity interaction time")?,
        background: false,
    }))
}

fn parse_json_or_value(raw: &Value) -> Value {
    match raw {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    }
}

fn step_tool_name(step: &Value) -> &str {
    step["generic"]["name"]
        .as_str()
        .or_else(|| step["generic"]["toolName"].as_str())
        .or_else(|| step["toolCall"]["name"].as_str())
        .or_else(|| step["metadata"]["toolCall"]["name"].as_str())
        .unwrap_or("")
}

fn step_tool_args(step: &Value) -> Value {
    for candidate in [
        &step["generic"]["arguments"],
        &step["generic"]["argumentsJson"],
        &step["generic"]["args"],
        &step["toolCall"]["arguments"],
        &step["toolCall"]["argumentsJson"],
        &step["toolCall"]["args"],
        &step["metadata"]["toolCall"]["arguments"],
        &step["metadata"]["toolCall"]["argumentsJson"],
    ] {
        if !candidate.is_null() {
            let parsed = parse_json_or_value(candidate);
            if !parsed.is_null() {
                return parsed;
            }
        }
    }
    Value::Null
}

fn step_is_daemon_task(step: &Value, args: &Value) -> bool {
    step["taskDetails"]["isDaemon"].as_bool() == Some(true)
        || step["runCommand"]["isDaemon"].as_bool() == Some(true)
        || step["schedule"]["isDaemon"].as_bool() == Some(true)
        || args_mark_daemon(args)
}

/// Transcripts keep every argument as text, the app's own records do not.
fn args_mark_daemon(args: &Value) -> bool {
    ["IsDaemon", "isDaemon"]
        .iter()
        .any(|key| args[*key] == true || args[*key] == "true")
}

/// A command left running in the background keeps its step open after the turn.
fn step_is_running_task(step: &Value) -> bool {
    step["status"] == "CORTEX_STEP_STATUS_RUNNING"
        && step["taskDetails"]["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
}

/// Whether a message from a task reports its end. The one that says a command
/// is still running has other wording.
fn reports_task_end(task_id: &str, message: &str) -> bool {
    message
        .strip_prefix("Task id \"")
        .and_then(|rest| rest.strip_prefix(task_id))
        .is_some_and(|rest| rest.starts_with("\" "))
}

/// The notice left behind when a restart or a cancellation ended every command.
fn reports_all_tasks_stopped(message: &str) -> bool {
    message
        .strip_prefix("[Notice] All your ")
        .map(|rest| rest.strip_prefix("subagents and ").unwrap_or(rest))
        .is_some_and(|rest| rest.starts_with("background tasks have been stopped"))
}

/// Sender and text of a message as the transcript wraps it for the model.
fn transcript_message(content: &str) -> Option<(&str, &str)> {
    let body = match content.strip_prefix("The following is a <SYSTEM_MESSAGE>") {
        Some(wrapped) => wrapped.split_once("\n<SYSTEM_MESSAGE>\n")?.1,
        None => content,
    };
    let (head, message) = body.strip_prefix("[Message] ")?.split_once("content=")?;
    let sender = head
        .split_whitespace()
        .find_map(|part| part.strip_prefix("sender="))?;
    Some((sender, message))
}

fn system_message_text(step: &Value) -> &str {
    step["systemMessage"]["agentMessage"]["content"]
        .as_str()
        .or_else(|| step["systemMessage"]["message"].as_str())
        .or_else(|| step["systemMessage"]["content"].as_str())
        .unwrap_or("")
}

pub(crate) fn collect_spawned_subagent_ids(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(cid) = map
                .get("conversationId")
                .or_else(|| map.get("conversation_id"))
                .and_then(Value::as_str)
            {
                if uuid::Uuid::parse_str(cid).is_ok() {
                    out.insert(cid.to_owned());
                }
            }
            for child in map.values() {
                collect_spawned_subagent_ids(child, out);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_spawned_subagent_ids(child, out);
            }
        }
        Value::String(raw) => {
            let mut offset = 0usize;
            while offset < raw.len() {
                let Some(rel) = raw[offset..].find(['{', '[']) else {
                    break;
                };
                let start = offset + rel;
                let mut stream =
                    serde_json::Deserializer::from_str(&raw[start..]).into_iter::<Value>();
                if let Some(Ok(parsed)) = stream.next() {
                    let consumed = stream.byte_offset().max(1);
                    collect_spawned_subagent_ids(&parsed, out);
                    offset = start + consumed;
                } else {
                    let step = raw[start..].chars().next().map_or(1, char::len_utf8);
                    offset = start + step;
                }
            }
        }
        _ => {}
    }
}

/// Pairs a transcript's results with the calls they answer. Native rows carry
/// no call ID, but each result's step follows its planner step in call order.
#[derive(Default)]
pub(crate) struct TranscriptCalls {
    planner_step: Option<u64>,
    /// Calls of the latest planner step; answered ones are taken out.
    open: Vec<Option<Value>>,
}

impl TranscriptCalls {
    /// Whether `row` is a tool result, with the call it answers if known.
    /// Every row of the transcript has to pass through here in order.
    pub(crate) fn answered_by(&mut self, row: &Value) -> Option<Option<Value>> {
        match row["type"].as_str().unwrap_or("") {
            "PLANNER_RESPONSE" => {
                self.planner_step = row["step_index"].as_u64();
                self.open = row["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|call| inline_result(call).is_none().then(|| open_call(call)))
                    .collect();
                None
            }
            "ERROR_MESSAGE" => {
                self.open.clear();
                None
            }
            "USER_INPUT" | "SYSTEM_MESSAGE" | "FINISH" | "CHECKPOINT" | "EPHEMERAL_MESSAGE"
            | "" => None,
            _ => {
                let at = match row["tool_call_id"].as_str() {
                    Some(id) => self
                        .open
                        .iter()
                        .position(|call| call.as_ref().is_some_and(|call| call["id"] == id)),
                    // An invalid call is answered ahead of the calls before
                    // it, so the step index is the better guide.
                    None => row["step_index"]
                        .as_u64()
                        .zip(self.planner_step)
                        .and_then(|(step, planner)| step.checked_sub(planner)?.checked_sub(1))
                        .and_then(|at| usize::try_from(at).ok())
                        .filter(|&at| self.open.get(at).is_some_and(Option::is_some))
                        .or_else(|| self.open.iter().position(Option::is_some)),
                };
                Some(at.and_then(|at| self.open[at].take()))
            }
        }
    }
}

pub(crate) fn transcript_call_name(call: &Value) -> &str {
    let name = call["name"]
        .as_str()
        .or_else(|| call["tool_name"].as_str())
        .unwrap_or("");
    name.rsplit(':').next().unwrap_or(name)
}

/// What is worth keeping of a call until its result arrives.
fn open_call(call: &Value) -> Value {
    match transcript_call_name(call) {
        "run_command" | "manage_task" => call.clone(),
        name => serde_json::json!({"id": call["id"], "name": name}),
    }
}

/// A transcript call's arguments. Native rows encode every value as JSON text
/// of its own.
pub(crate) fn transcript_call_args(call: &Value) -> Value {
    let mut args = call
        .get("arguments")
        .or_else(|| call.get("args"))
        .map_or(Value::Null, parse_json_or_value);
    for value in args
        .as_object_mut()
        .into_iter()
        .flat_map(|map| map.values_mut())
    {
        if let Some(decoded) = value.as_str().and_then(|s| serde_json::from_str(s).ok()) {
            *value = decoded;
        }
    }
    args
}

pub(crate) fn inline_result(call: &Value) -> Option<&Value> {
    call.get("output")
        .or_else(|| call.get("result"))
        .filter(|value| !value.is_null() && value.as_str().is_none_or(|s| !s.trim().is_empty()))
}

/// Tells the conversations an `invoke_subagent` call created from the ones a
/// tool merely printed.
#[derive(Default)]
pub(crate) struct SpawnedByCall(TranscriptCalls);

impl SpawnedByCall {
    pub(crate) fn named_by_row(&mut self, row: &Value) -> BTreeSet<String> {
        let mut spawned = BTreeSet::new();
        let spawns = |call: &Value| transcript_call_name(call) == "invoke_subagent";
        if row["type"] == "PLANNER_RESPONSE" {
            for call in row["tool_calls"].as_array().into_iter().flatten() {
                if let Some(inline) = inline_result(call).filter(|_| spawns(call)) {
                    collect_spawned_subagent_ids(inline, &mut spawned);
                }
            }
        }
        if let Some(call) = self.0.answered_by(row) {
            // Older transcripts hold results without their calls; only the
            // tool's own wording identifies those.
            if call.map_or_else(|| reports_created_subagent(row), |call| spawns(&call)) {
                collect_spawned_subagent_ids(row, &mut spawned);
            }
        }
        spawned
    }
}

fn reports_created_subagent(row: &Value) -> bool {
    row["type"] == "INVOKE_SUBAGENT"
        || row["content"].as_str().is_some_and(|content| {
            content
                .lines()
                .map(str::trim)
                .find(|line| {
                    !line.is_empty()
                        && !line.starts_with("Created At:")
                        && !line.starts_with("Completed At:")
                })
                .is_some_and(|line| line.starts_with("Created ") && line.contains("subagent"))
        })
}

fn cascade_status_is_active(status: Option<&str>) -> bool {
    matches!(
        status,
        Some(
            "CASCADE_RUN_STATUS_RUNNING"
                | "CASCADE_RUN_STATUS_BUSY"
                | "CASCADE_RUN_STATUS_WAITING"
                | "CASCADE_RUN_STATUS_CANCELING"
        )
    )
}

/// How long work that just ended may take to wake its conversation.
pub const BACKGROUND_HANDOFF_GRACE_MS: i64 = 15_000;

#[derive(Debug, Clone, Default)]
pub struct SubagentLiveness {
    pub active: bool,
    pub unsettled_background: bool,
    pub last_modified_ms: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskLiveness {
    pub active: bool,
    pub last_activity_ms: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct TrajectoryLivenessContext {
    pub has_active_subagents: bool,
    pub has_active_child_processes: bool,
    pub now_ms: Option<i64>,
    pub subagents: BTreeMap<String, SubagentLiveness>,
    pub tasks: BTreeMap<String, TaskLiveness>,
    /// Steps of commands that were started before the loaded ones and still run.
    pub earlier_tasks: Vec<Value>,
}

/// A background command to look for among the app's child processes. It started
/// between its step's creation and the moment it moved to the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrackedCommandSpec {
    pub created_ms: i64,
    pub moved_ms: i64,
    pub command_line: String,
}

#[derive(Debug, Clone, Default)]
struct PendingTaskRecord {
    created_ms: Option<i64>,
    moved_ms: Option<i64>,
    expected_deadline_ms: Option<i64>,
    ended_ms: Option<i64>,
    log_uri: Option<String>,
    command_line: Option<String>,
    step_running: bool,
    /// The user has spoken since it started, so no later completion waits for it.
    before_input: bool,
}

/// What the commands moved to the background since the user last spoke are doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskWork {
    /// None were started, or each has reported its end.
    Settled,
    Running,
    /// All have ended, the last one at this time as far as the records tell.
    Ended(Option<i64>),
}

fn step_activity_timestamp_ms(step: &Value) -> Option<i64> {
    native_probe::timestamp(&step["metadata"]["completedAt"])
        .or_else(|| native_probe::timestamp(&step["metadata"]["finishedGeneratingAt"]))
        .or_else(|| native_probe::timestamp(&step["metadata"]["createdAt"]))
}

fn step_is_foreign(id: &str, summary_trajectory_id: &str, step: &Value) -> bool {
    let source = &step["metadata"]["sourceTrajectoryStepInfo"];
    source["trajectoryId"]
        .as_str()
        .is_some_and(|orig| !summary_trajectory_id.is_empty() && orig != summary_trajectory_id)
        || source["cascadeId"]
            .as_str()
            .is_some_and(|orig| !orig.is_empty() && orig != id)
}

#[derive(Debug, Default, Clone)]
pub struct TurnPendingWork {
    last_root_step_ms: Option<i64>,
    pending_tasks: BTreeMap<String, PendingTaskRecord>,
    pending_subagents: BTreeMap<String, Option<i64>>,
}

fn system_message_sender(step: &Value) -> Option<&str> {
    step["systemMessage"]["agentMessage"]["sender"]
        .as_str()
        .or_else(|| step["systemMessage"]["sender"].as_str())
        .filter(|s| !s.is_empty())
}

/// `earlier_tasks` are the steps of commands started before the loaded `steps`.
pub fn collect_turn_pending_work(
    id: &str,
    summary_trajectory_id: &str,
    earlier_tasks: &[Value],
    steps: &[Value],
) -> TurnPendingWork {
    let last_user_input_idx = steps
        .iter()
        .enumerate()
        .rev()
        .find(|(_, step)| {
            !step_is_foreign(id, summary_trajectory_id, step)
                && step["type"] == "CORTEX_STEP_TYPE_USER_INPUT"
        })
        .map(|(idx, _)| idx);

    let parent_sender = if last_user_input_idx.is_none() {
        steps
            .iter()
            .filter(|step| !step_is_foreign(id, summary_trajectory_id, step))
            .take_while(|step| {
                step["taskDetails"]["id"].as_str().is_none_or(str::is_empty)
                    && step_tool_name(step) != "invoke_subagent"
                    && step["invokeSubagent"].is_null()
            })
            .find_map(|step| {
                (step["type"] == "CORTEX_STEP_TYPE_SYSTEM_MESSAGE")
                    .then(|| system_message_sender(step))
                    .flatten()
            })
    } else {
        None
    };

    let turn_start = if let Some(idx) = last_user_input_idx {
        idx + 1
    } else if let Some(parent) = parent_sender {
        steps
            .iter()
            .enumerate()
            .rev()
            .find(|(_, step)| {
                !step_is_foreign(id, summary_trajectory_id, step)
                    && step["type"] == "CORTEX_STEP_TYPE_SYSTEM_MESSAGE"
                    && system_message_sender(step) == Some(parent)
            })
            .map_or(0, |(idx, _)| idx + 1)
    } else {
        0
    };

    let mut work = TurnPendingWork::default();
    for step in earlier_tasks {
        work.note_task_step(step);
    }
    for (index, step) in steps.iter().enumerate() {
        if step_is_foreign(id, summary_trajectory_id, step) {
            continue;
        }
        // Commands outlive the turn that started them; subagents are awaited
        // only by the turn that delegated to them.
        work.note_task_step(step);
        if index < turn_start {
            continue;
        }
        let TurnPendingWork {
            last_root_step_ms,
            pending_subagents,
            ..
        } = &mut work;
        let step_ms = step_activity_timestamp_ms(step);
        *last_root_step_ms = (*last_root_step_ms).max(step_ms);
        if step["type"] == "CORTEX_STEP_TYPE_SYSTEM_MESSAGE" {
            if let Some(sender) = system_message_sender(step) {
                pending_subagents.remove(sender);
            }
            continue;
        }
        let tool_name = step_tool_name(step);
        let args = step_tool_args(step);
        if (tool_name == "invoke_subagent" || !step["invokeSubagent"].is_null()) && settled(step) {
            let mut spawned = BTreeSet::new();
            collect_spawned_subagent_ids(&step["generic"]["result"], &mut spawned);
            collect_spawned_subagent_ids(&step["generic"]["output"], &mut spawned);
            collect_spawned_subagent_ids(&step["invokeSubagent"], &mut spawned);
            collect_spawned_subagent_ids(&step["metadata"]["toolCall"], &mut spawned);
            for cid in spawned {
                pending_subagents.insert(cid, step_ms);
            }
        } else if tool_name == "send_message" && settled(step) {
            if let Some(recipient) = args["Recipient"]
                .as_str()
                .or_else(|| args["recipient"].as_str())
                .filter(|cid| {
                    uuid::Uuid::parse_str(cid).is_ok() && *cid != id && Some(*cid) != parent_sender
                })
            {
                pending_subagents.insert(recipient.to_owned(), step_ms);
            }
        } else if tool_name == "manage_subagents" && settled(step) {
            let action = args["Action"]
                .as_str()
                .or_else(|| args["action"].as_str())
                .unwrap_or("");
            if action == "kill_all" {
                pending_subagents.clear();
            } else if action == "kill" {
                if let Some(ids) = args["ConversationIds"]
                    .as_array()
                    .or_else(|| args["conversationIds"].as_array())
                {
                    for cid in ids.iter().filter_map(Value::as_str) {
                        pending_subagents.remove(cid);
                    }
                }
            }
        }
    }

    work
}

pub(crate) fn step_requests_artifact_feedback(step: &Value) -> bool {
    let meta = &step["codeAction"]["artifactMetadata"];
    if meta["requestFeedback"].as_bool() == Some(true)
        || meta["RequestFeedback"].as_bool() == Some(true)
    {
        return true;
    }
    let args = step_tool_args(step);
    args["ArtifactMetadata"]["RequestFeedback"].as_bool() == Some(true)
        || args["artifactMetadata"]["requestFeedback"].as_bool() == Some(true)
}

fn step_artifact_feedback_summary(step: &Value) -> Option<&str> {
    step["codeAction"]["artifactMetadata"]["summary"]
        .as_str()
        .or_else(|| step["codeAction"]["artifactMetadata"]["Summary"].as_str())
        .filter(|s| !s.trim().is_empty())
}

impl TurnPendingWork {
    pub fn subagent_ids(&self) -> impl Iterator<Item = &str> {
        self.pending_subagents.keys().map(String::as_str)
    }

    /// Log files of unfinished commands by task ID.
    pub fn task_logs(&self) -> BTreeMap<String, String> {
        self.pending_tasks
            .iter()
            .filter_map(|(task_id, rec)| Some((task_id.clone(), rec.log_uri.clone()?)))
            .collect()
    }

    /// Commands a completion waits for whose log says nothing about whether
    /// they still run.
    pub fn untracked_commands(
        &self,
        tracked_tasks: &BTreeMap<String, TaskLiveness>,
    ) -> Vec<UntrackedCommandSpec> {
        self.awaited_tasks()
            .filter(|(task_id, rec)| {
                !tracked_tasks.get(*task_id).is_some_and(|t| t.active)
                    && rec.expected_deadline_ms.is_none()
            })
            .filter_map(|(_, rec)| {
                let moved_ms = rec.moved_ms.or(rec.created_ms).filter(|&ms| ms > 0)?;
                Some(UntrackedCommandSpec {
                    created_ms: rec.created_ms.unwrap_or(moved_ms),
                    moved_ms,
                    command_line: rec.command_line.clone()?,
                })
            })
            .collect()
    }

    /// The unfinished commands started since the user last spoke.
    fn awaited_tasks(&self) -> impl Iterator<Item = (&String, &PendingTaskRecord)> {
        self.pending_tasks
            .iter()
            .filter(|(_, rec)| !rec.before_input)
    }

    pub(crate) fn awaits_tasks(&self) -> bool {
        self.awaited_tasks().next().is_some()
    }

    /// Whether a command from before that still runs, as far as its step and log
    /// tell. The app reports itself busy with it, but no completion waits for it.
    pub(crate) fn runs_earlier_tasks(&self, tasks: &BTreeMap<String, TaskLiveness>) -> bool {
        self.pending_tasks.iter().any(|(task_id, rec)| {
            rec.before_input
                && (rec.step_running || tasks.get(task_id).is_some_and(|log| log.active))
        })
    }

    pub(crate) fn note_user_input(&mut self) {
        for rec in self.pending_tasks.values_mut() {
            rec.before_input = true;
        }
    }

    pub(crate) fn weight(&self) -> u64 {
        self.pending_tasks.len() as u64 * 512
    }

    /// Takes over what the database records of a command already known.
    pub(crate) fn update_task(&mut self, step: &Value) {
        let task_id = step["taskDetails"]["id"].as_str().unwrap_or("");
        let Some(before_input) = self.pending_tasks.get(task_id).map(|rec| rec.before_input) else {
            return;
        };
        self.note_task_step(step);
        if let Some(rec) = self.pending_tasks.get_mut(task_id) {
            rec.before_input = before_input;
        }
    }

    /// Follows commands through a transcript, whose rows never change: a
    /// command starts with its result still running and ends with a message.
    pub(crate) fn note_transcript_row(&mut self, calls: &mut TranscriptCalls, row: &Value) {
        let content = row["content"].as_str().unwrap_or("");
        if row["type"] == "SYSTEM_MESSAGE" {
            if let Some((sender, message)) = transcript_message(content) {
                self.note_message(sender, message);
            }
        }
        let Some(call) = calls.answered_by(row) else {
            return;
        };
        let call = call.unwrap_or(Value::Null);
        let name = transcript_call_name(&call);
        if !matches!(name, "" | "run_command" | "manage_task") {
            return;
        }
        let running = row["status"] == "RUNNING";
        let task_id = running
            .then(|| content.split_once("background task with task id: "))
            .flatten()
            .and_then(|(_, rest)| rest.split_whitespace().next());
        self.note_task_step(&serde_json::json!({
            "status": if running { "CORTEX_STEP_STATUS_RUNNING" } else { "CORTEX_STEP_STATUS_DONE" },
            "taskDetails": {"id": task_id},
            "generic": {"name": name, "arguments": transcript_call_args(&call)},
            "metadata": {"createdAt": row["created_at"]},
        }));
    }

    fn note_message(&mut self, sender: &str, message: &str) {
        if reports_all_tasks_stopped(message) {
            self.pending_tasks.clear();
        } else if reports_task_end(sender, message) {
            self.pending_tasks.remove(sender);
        }
    }

    /// A kill may name the task without its conversation.
    fn forget_killed(&mut self, killed: &str) {
        self.pending_tasks.retain(|id, _| {
            id != killed
                && id
                    .strip_suffix(killed)
                    .is_none_or(|rest| !rest.ends_with('/'))
        });
    }

    fn note_task_step(&mut self, step: &Value) {
        if step["type"] == "CORTEX_STEP_TYPE_USER_INPUT" {
            self.note_user_input();
            return;
        }
        if step["type"] == "CORTEX_STEP_TYPE_SYSTEM_MESSAGE" {
            self.note_message(
                system_message_sender(step).unwrap_or(""),
                system_message_text(step),
            );
            return;
        }
        let args = step_tool_args(step);
        if step_tool_name(step) == "manage_task" && settled(step) {
            let action = args["Action"].as_str().or_else(|| args["action"].as_str());
            if action == Some("kill") {
                if let Some(tid) = args["TaskId"].as_str().or_else(|| args["taskId"].as_str()) {
                    self.forget_killed(tid);
                }
            }
        }
        let details = &step["taskDetails"];
        let Some(task_id) = details["id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let moved_ms = native_probe::timestamp(&details["movedToBackgroundAt"]);
        let step_running = !settled(step);
        if step_is_daemon_task(step, &args) {
            self.pending_tasks.remove(task_id);
            return;
        }
        if moved_ms.is_none() && !step_running {
            return;
        }
        let created_ms = native_probe::timestamp(&step["metadata"]["createdAt"])
            .or_else(|| step_activity_timestamp_ms(step));
        let duration_ms = args["DurationSeconds"]
            .as_i64()
            .or_else(|| args["durationSeconds"].as_i64())
            .or_else(|| step["schedule"]["durationSeconds"].as_i64())
            .filter(|&secs| secs > 0)
            .map(|secs| secs.saturating_mul(1000));
        self.pending_tasks.insert(
            task_id.to_owned(),
            PendingTaskRecord {
                created_ms,
                moved_ms,
                expected_deadline_ms: moved_ms
                    .or(created_ms)
                    .zip(duration_ms)
                    .map(|(start, duration)| start.saturating_add(duration)),
                ended_ms: (!step_running)
                    .then(|| native_probe::timestamp(&step["metadata"]["completedAt"]))
                    .flatten(),
                log_uri: details["logUri"]
                    .as_str()
                    .or_else(|| details["logAbsoluteUri"].as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                command_line: args["CommandLine"]
                    .as_str()
                    .or_else(|| args["commandLine"].as_str())
                    .or_else(|| step["runCommand"]["commandLine"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                step_running,
                before_input: false,
            },
        );
    }

    /// Subagents this turn delegated to that have not reported back.
    pub(crate) fn awaits_subagents(
        &self,
        id: &str,
        subagents: &BTreeMap<String, SubagentLiveness>,
        now_ms: Option<i64>,
    ) -> bool {
        if self.pending_subagents.is_empty() {
            return false;
        }
        let Some(now_ms) = now_ms else {
            return true;
        };
        let max_subagent_modified_ms = subagents
            .iter()
            .filter(|(k, _)| k.as_str() != id)
            .filter_map(|(_, s)| s.last_modified_ms)
            .max();
        self.pending_subagents.iter().any(|(cid, spawn_ms)| {
            let sub = subagents.get(cid);
            if sub.is_some_and(|s| s.active || s.unsettled_background) {
                return true;
            }
            let anchor_ms = [
                self.last_root_step_ms,
                *spawn_ms,
                sub.and_then(|s| s.last_modified_ms),
                max_subagent_modified_ms,
            ]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(now_ms);
            now_ms.saturating_sub(anchor_ms) < BACKGROUND_HANDOFF_GRACE_MS
        })
    }

    /// `as_of_ms` is when an open step is judged: now, or the end of the turn
    /// a held completion belongs to, whose wait has a limit of its own.
    pub(crate) fn task_work(
        &self,
        tasks: &BTreeMap<String, TaskLiveness>,
        has_active_child_processes: bool,
        now_ms: Option<i64>,
        as_of_ms: Option<i64>,
    ) -> TaskWork {
        if !self.awaits_tasks() {
            return TaskWork::Settled;
        }
        let Some(now_ms) = now_ms else {
            return TaskWork::Running;
        };
        if has_active_child_processes {
            return TaskWork::Running;
        }
        let mut last_end_ms = None;
        for (task_id, rec) in self.awaited_tasks() {
            let log = tasks.get(task_id);
            let log_ms = log.and_then(|t| t.last_activity_ms);
            // A step the app never got to close stays open for good, so on its
            // own it counts for a limited time only.
            let started_ms = rec.moved_ms.max(rec.created_ms).max(log_ms);
            let open_step = rec.step_running
                && started_ms.is_none_or(|ms| {
                    as_of_ms.unwrap_or(now_ms).saturating_sub(ms)
                        < native_probe::BACKGROUND_HOLD_CAP_MS
                });
            if open_step
                || log.is_some_and(|t| t.active)
                || rec.expected_deadline_ms.is_some_and(|ms| now_ms < ms)
            {
                return TaskWork::Running;
            }
            last_end_ms = last_end_ms
                .max(rec.ended_ms.or(log_ms))
                .max(rec.expected_deadline_ms);
        }
        TaskWork::Ended(last_end_ms.or(self.last_root_step_ms))
    }

    /// Whether a subagent's own turn still waits for work it started.
    pub fn is_unsettled(
        &self,
        id: &str,
        subagents: &BTreeMap<String, SubagentLiveness>,
        tasks: &BTreeMap<String, TaskLiveness>,
        has_active_child_processes: bool,
        now_ms: Option<i64>,
    ) -> bool {
        self.awaits_subagents(id, subagents, now_ms)
            || self
                .task_work(tasks, has_active_child_processes, now_ms, None)
                .may_wake(now_ms)
    }
}

impl TaskWork {
    /// Still running, or ended so recently that its notice may be on the way.
    pub(crate) fn may_wake(self, now_ms: Option<i64>) -> bool {
        match self {
            Self::Settled => false,
            Self::Running => true,
            Self::Ended(end_ms) => end_ms
                .zip(now_ms)
                .is_some_and(|(end, now)| now.saturating_sub(end) < BACKGROUND_HANDOFF_GRACE_MS),
        }
    }

    /// Whether it was still running at `at_ms`, when a later turn replaced it.
    pub(crate) fn outlived(self, at_ms: i64) -> bool {
        match self {
            Self::Settled => false,
            Self::Running => true,
            Self::Ended(end_ms) => end_ms.is_some_and(|end| end > at_ms),
        }
    }
}

pub fn snapshot(id: &str, summary: &Value, response: &Value) -> Result<NativeStreamSnapshot> {
    snapshot_with_context(id, summary, response, &TrajectoryLivenessContext::default())
}

pub fn snapshot_with_context(
    id: &str,
    summary: &Value,
    response: &Value,
    ctx: &TrajectoryLivenessContext,
) -> Result<NativeStreamSnapshot> {
    Ok(evaluate_trajectory(id, summary, response, ctx, None, false)?.0)
}

/// What the running app says about the turn behind a held completion.
pub fn background_work(
    id: &str,
    summary: &Value,
    response: &Value,
    ctx: &TrajectoryLivenessContext,
    held: &NativeTurnEvent,
) -> Result<BackgroundWork> {
    let snapshot = snapshot_with_context(id, summary, response, ctx)?;
    let trajectory_id = summary["trajectoryId"].as_str().unwrap_or("");
    let steps = response["trajectory"]["steps"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let loaded_after = held
        .position
        .saturating_sub(response["stepOffset"].as_u64().unwrap_or(0));
    let moved_on = steps
        .iter()
        .skip(usize::try_from(loaded_after)?)
        .filter(|step| !step_is_foreign(id, trajectory_id, step))
        .any(|step| {
            matches!(
                step["type"].as_str(),
                Some("CORTEX_STEP_TYPE_USER_INPUT" | "CORTEX_STEP_TYPE_SYSTEM_MESSAGE")
            ) || (!execution(step).is_empty() && execution(step) != held.turn_id)
        });
    if moved_on {
        return Ok(BackgroundWork::Superseded);
    }
    let pending = collect_turn_pending_work(id, trajectory_id, &ctx.earlier_tasks, steps);
    let work = pending.task_work(
        &ctx.tasks,
        ctx.has_active_child_processes,
        ctx.now_ms,
        Some(held.timestamp_ms),
    );
    // An event withheld for now means the turn is busy again without a new step.
    if work == TaskWork::Running
        || (summary["notFullyIdle"] == true && !pending.runs_earlier_tasks(&ctx.tasks))
        || !snapshot
            .events
            .iter()
            .any(|event| native_probe::same_event(event, held))
    {
        return Ok(BackgroundWork::Running);
    }
    let ended_ms = match work {
        TaskWork::Ended(end_ms) => end_ms,
        _ => native_probe::timestamp(&summary["lastModifiedTime"]),
    };
    Ok(BackgroundWork::Finished {
        at_ms: ended_ms.unwrap_or(held.timestamp_ms),
    })
}

pub fn diagnose_trajectory(
    id: &str,
    summary: &Value,
    response: &Value,
    ctx: &TrajectoryLivenessContext,
    db_cursor: Option<u64>,
) -> Result<Value> {
    Ok(evaluate_trajectory(id, summary, response, ctx, db_cursor, true)?.1)
}

#[cfg(test)]
mod tests;
