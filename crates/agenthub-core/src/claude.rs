//! Native Claude transcripts. Reading never starts the CLI or changes its configuration.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[allow(unused_imports)]
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
};

mod activity;
pub mod hooks;
mod mutations;
mod presentation;
mod reader;
mod subagents;
#[cfg(test)]
mod tests;
pub(crate) use mutations::execute_claude_delete_batch;
pub(crate) use mutations::find_empty_inactive_sessions;
pub(crate) use mutations::DeletionContext;
pub use mutations::{execute_claude_delete, preview_claude_delete, rename_claude_session};
pub(crate) use reader::evict_idle_detail_cache;

#[derive(Debug, Clone)]
pub struct ClaudePaths {
    pub config: PathBuf,
    pub projects: PathBuf,
}
impl ClaudePaths {
    pub fn default_for_user() -> Result<Self> {
        let config = crate::platform::provider_root("CLAUDE_CONFIG_DIR", ".claude")?;
        Ok(Self {
            projects: config.join("projects"),
            config,
        })
    }
    pub fn available(&self) -> bool {
        self.projects.is_dir()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSessionSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_size: Option<crate::session_storage::SessionStorageSize>,
    pub id: String,
    pub session_key: String,
    pub title: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    pub path: PathBuf,
    pub updated_at: Option<String>,
    pub message_count: usize,
    pub last_message: Option<String>,
    pub status: String,
    pub format_version: String,
    pub can_rename: bool,
    pub rename_block_reason: Option<String>,
    pub can_delete: bool,
    pub delete_block_reason: Option<String>,
    pub read_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_warning: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeHistoryEvent {
    pub id: String,
    pub timestamp: Option<String>,
    pub kind: String,
    pub role: Option<String>,
    pub text: Option<String>,
    pub call_id: Option<String>,
    pub turn_id: Option<String>,
    pub status: Option<String>,
    pub detail: Option<String>,
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_message: Option<crate::user_message::UserMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_phase: Option<ClaudeAssistantPhase>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeAssistantPhase {
    Intermediate,
    Final,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSessionDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<crate::codex::subagents::SubagentActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<crate::codex::subagents::SubagentCollection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<crate::history_navigation::Timeline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<crate::jsonl_cache::HistoryMetadata>,
    pub summary: ClaudeSessionSummary,
    pub events: Vec<ClaudeHistoryEvent>,
    pub total_events: usize,
    pub has_more: bool,
    pub before_cursor: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaudeDetailRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub session_key: String,
    pub limit: Option<usize>,
    pub before: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeDeletePreview {
    pub session_key: String,
    pub id: String,
    pub title: String,
    pub path: PathBuf,
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    pub fingerprint: String,
    pub file_count: usize,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeOwnershipProcess {
    pub pid: u32,
    pub role: String,
    pub registration_verified: bool,
    pub mismatched_fields: Vec<String>,
}

/// Local diagnostics deliberately exclude transcript content, paths and argv.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeOwnershipDiagnostics {
    pub ownership: String,
    pub reason_codes: Vec<String>,
    pub processes: Vec<ClaudeOwnershipProcess>,
}

pub fn claude_ownership_diagnostics(
    paths: &ClaudePaths,
    key: &str,
) -> Result<ClaudeOwnershipDiagnostics> {
    let (path, parsed) = resolve(paths, key)
        .map_err(|_| anyhow::anyhow!("Claude 会话定位或内容无法核验 [evidence_conflict]"))?;
    Ok(
        mutations::deletion_assessment(&parsed, &path, &activity::Snapshot::capture(paths))
            .map_err(|_| anyhow::anyhow!("Claude 专属内容无法核验 [evidence_conflict]"))?
            .diagnostics(),
    )
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaudeDeleteRequest {
    pub session_key: String,
    pub confirmed: bool,
    #[serde(default)]
    pub fingerprint: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeDeleteResult {
    pub session_key: String,
    pub deleted: bool,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub residuals: Vec<String>,
}

#[derive(Clone, Default)]
struct Parsed {
    agent_names: HashMap<String, String>,
    timeline: crate::history_navigation::Timeline,
    id: String,
    title: String,
    cwd: String,
    /// Every working directory the session has recorded. A session that moves
    /// keeps the launch directory its native owner registered.
    cwds: Vec<String>,
    version: String,
    updated_at: Option<String>,
    events: Arc<Vec<Arc<ClaudeHistoryEvent>>>,
    message_count: usize,
    last_message: Option<String>,
    history: crate::jsonl_cache::HistoryJournal,
    issues: Vec<String>,
    has_fatal_issues: bool,
    has_partial_tail: bool,
    warnings: Vec<String>,
    last_turn_at: Option<i64>,
    last_terminal_at: Option<i64>,
    turn_open: bool,
    has_open_questions: bool,
    saw_sidechain: bool,
    saw_primary: bool,
    native_events: Arc<Vec<crate::native_probe::NativeTurnEvent>>,
    prompts: HashMap<String, ClaudePrompt>,
    current_turn: Option<String>,
    turn_calls: Arc<Vec<ClaudeToolCall>>,
    background: ClaudeBackground,
    record_count: u64,
}
fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}
/// The questions of an `AskUserQuestion` call's input, each with its
/// options. The transcript and the `PermissionRequest` hook word it alike.
pub fn question_body(input: &Value) -> String {
    input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let question = field(q, "question");
            if question.is_empty() {
                return None;
            }
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(|o| {
                            o.as_str()
                                .or_else(|| o.get("label").and_then(Value::as_str))
                        })
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default();
            Some(format!("{question}\n{options}"))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}
const MAX_LOCATED_SESSIONS: usize = 20_000;
type LocatedSessionKey = (PathBuf, String);
type LocatedSessionsCache = crate::lru::BoundedLruMap<LocatedSessionKey, PathBuf>;

static LOCATED_SESSIONS: std::sync::LazyLock<std::sync::Mutex<LocatedSessionsCache>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LocatedSessionsCache::new(MAX_LOCATED_SESSIONS))
    });
pub(super) fn evict_idle_located_sessions(max_idle: std::time::Duration) {
    if let Ok(mut cache) = LOCATED_SESSIONS.lock() {
        if cache.evict_idle(max_idle) {
            crate::note_cache_eviction();
        }
    }
}
fn key_for(root: &Path, path: &Path) -> String {
    let id = path.file_stem().unwrap_or_default().to_string_lossy();
    let key = format!(
        "claude:{}",
        crate::sha256_hex(format!(
            "{}\0{id}",
            path.strip_prefix(root).unwrap_or(path).to_string_lossy()
        ))
    );
    if let Ok(mut cache) = LOCATED_SESSIONS.lock() {
        // Keep the path scoped by its project root. The same relative
        // filename can exist in several machines or concurrent fixtures.
        cache.insert((root.to_path_buf(), key.clone()), path.into());
    }
    key
}

// A same-name JSONL owns its sibling directory, including when the main
// file is a link that explicit deletion must unlink without following it.
fn excluded_session_directory(path: &Path, depth: usize) -> bool {
    if matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some("subagents" | "tool-results")
    ) {
        return true;
    }
    if depth < 2 {
        return false;
    }
    let Some(name) = path.file_name() else {
        return false;
    };
    let mut main_name = name.to_os_string();
    main_name.push(".jsonl");
    fs::symlink_metadata(path.with_file_name(main_name))
        .is_ok_and(|metadata| metadata.is_file() || metadata.file_type().is_symlink())
}

fn session_entry(entry: &walkdir::DirEntry) -> bool {
    !entry.file_type().is_dir() || !excluded_session_directory(entry.path(), entry.depth())
}

fn main_session_path(root: &Path, path: &Path) -> bool {
    crate::session_delete::within(root, path)
        && path
            .ancestors()
            .skip(1)
            .take_while(|parent| *parent != root)
            .all(|parent| {
                parent.strip_prefix(root).is_ok_and(|relative| {
                    !excluded_session_directory(parent, relative.components().count())
                })
            })
}

fn files(paths: &ClaudePaths) -> Result<Vec<PathBuf>> {
    if !paths.projects.exists() {
        return Ok(vec![]);
    }
    ensure!(
        !fs::symlink_metadata(&paths.projects)?
            .file_type()
            .is_symlink(),
        "Claude 会话根不能是符号链接"
    );
    let root = paths.projects.canonicalize()?;
    ensure!(root.is_dir(), "Claude 会话根不是目录");
    let mut result = Vec::new();
    for entry in walkdir::WalkDir::new(&root)
        .follow_links(false)
        .max_depth(8)
        .into_iter()
        .filter_entry(session_entry)
    {
        let entry = entry.context("无法扫描 Claude 会话")?;
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|x| x == "jsonl") {
            ensure!(result.len() < 20_000, "Claude 会话数量超出读取上限");
            result.push(entry.into_path());
        }
    }
    result.sort();
    Ok(result)
}
fn read_or_warning(path: &Path, summary_only: bool) -> Arc<Parsed> {
    let result = if summary_only {
        reader::summary(path)
    } else {
        reader::read(path)
    };
    result.unwrap_or_else(|_| {
        let id = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Arc::new(Parsed {
            title: id.clone(),
            id,
            version: "unknown".into(),
            issues: vec!["会话无法读取或超出读取上限".into()],
            has_fatal_issues: true,
            ..Default::default()
        })
    })
}
fn delete_file_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_file() || meta.file_type().is_symlink(),
                "Claude 会话不是普通文件或符号链接"
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn check_key(key: &str) -> Result<()> {
    ensure!(
        key.starts_with("claude:")
            && key.len() == 71
            && key[7..].bytes().all(|c| c.is_ascii_hexdigit()),
        "无效的 Claude 会话定位键"
    );
    Ok(())
}

fn locate(paths: &ClaudePaths, key: &str) -> Result<PathBuf> {
    find_located(paths, key)?.context("Claude 会话定位键不存在，请刷新列表")
}

/// The transcript path behind a key, without reading it. `None` means the
/// whole project tree was listed and no transcript has this key.
fn find_located(paths: &ClaudePaths, key: &str) -> Result<Option<PathBuf>> {
    check_key(key)?;
    let root = paths
        .projects
        .canonicalize()
        .unwrap_or_else(|_| paths.projects.clone());
    if let Some(path) = LOCATED_SESSIONS
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(&(root.clone(), key.to_owned())))
    {
        if main_session_path(&root, &path) {
            delete_file_exists(&path)?;
            return Ok(Some(path));
        }
    }
    for entry in walkdir::WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(session_entry)
    {
        let entry = entry?;
        if (entry.file_type().is_file() || entry.file_type().is_symlink())
            && entry.path().extension().is_some_and(|ext| ext == "jsonl")
            && key_for(&root, entry.path()) == key
        {
            return Ok(Some(entry.into_path()));
        }
    }
    Ok(None)
}

fn resolve(paths: &ClaudePaths, key: &str) -> Result<(PathBuf, Arc<Parsed>)> {
    check_key(key)?;
    ensure!(
        !fs::symlink_metadata(&paths.projects)?
            .file_type()
            .is_symlink(),
        "Claude 会话根不能是符号链接"
    );
    let root = paths
        .projects
        .canonicalize()
        .context("未发现 Claude 会话")?;
    let located = LOCATED_SESSIONS
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(&(root.clone(), key.to_owned())));
    if let Some(path) = located {
        // Revalidate every native identity, including the ancestor chain. The
        // lookup stores only paths discovered by our own bounded directory scan.
        let safe = main_session_path(&root, &path)
            && path
                .ancestors()
                .take_while(|parent| *parent != root)
                .all(|parent| {
                    fs::symlink_metadata(parent).is_ok_and(|m| !m.file_type().is_symlink())
                });
        if safe {
            if let Ok(parsed) = reader::read(&path) {
                if key_for(&root, &path) == key {
                    return Ok((path, parsed));
                }
            }
        }
    }
    // The key is derived from the path alone, so only the located file is parsed.
    for path in files(paths)? {
        if key_for(&root, &path) == key {
            let parsed = read_or_warning(&path, false);
            return Ok((path, parsed));
        }
    }
    anyhow::bail!("Claude 会话已变化或不存在，请刷新列表")
}
fn summary(
    paths: &ClaudePaths,
    path: &Path,
    parsed: &Parsed,
    snapshot: &activity::Snapshot,
) -> Result<ClaudeSessionSummary> {
    let canonical_projects = paths.projects.canonicalize()?;
    summary_with_root(&canonical_projects, path, parsed, snapshot)
}
fn summary_with_root(
    canonical_projects: &Path,
    path: &Path,
    parsed: &Parsed,
    snapshot: &activity::Snapshot,
) -> Result<ClaudeSessionSummary> {
    let assessment = snapshot.assess(parsed, path);
    let owner = assessment.ownership;
    let live_streaming_tail = !parsed.has_fatal_issues
        && parsed.has_partial_tail
        && (matches!(assessment.native_status(), Some("busy" | "waiting"))
            || (owner == activity::Ownership::Open && parsed.turn_open));
    let fatal_reason =
        (!parsed.issues.is_empty() && !live_streaming_tail).then(|| parsed.issues.join("；"));
    let warning_reason = (!parsed.warnings.is_empty()).then(|| parsed.warnings.join("；"));
    let reason = if let Some(reason) = (!parsed.issues.is_empty()).then(|| parsed.issues.join("；"))
    {
        Some(reason)
    } else {
        assessment.block_reason()
    };
    let status = if !parsed.issues.is_empty() && !live_streaming_tail {
        "unknown"
    } else if let Some(native) = assessment.native_status() {
        // The verified owner publishes the live state: main loop or delegated
        // agents/workflows active, a prompt waiting for the user, or idle.
        match native {
            "busy" => {
                if busy_settled_ms(parsed, &assessment).is_some() {
                    if parsed.has_open_questions {
                        "waiting"
                    } else {
                        "recent"
                    }
                } else {
                    "running"
                }
            }
            "waiting" => "waiting",
            _ if parsed.has_open_questions => "waiting",
            _ => "recent",
        }
    } else if parsed.has_open_questions {
        "waiting"
    } else if !parsed.turn_open {
        "recent"
    } else if owner == activity::Ownership::Open {
        "running"
    } else {
        "unknown"
    };
    /*
     * Fatal parse errors remain the read error and force an unknown status.
     * Compatibility warnings are shown separately without blocking mutations,
     * while notification scanning may use their terminal evidence.
     */
    let read_error = fatal_reason;
    let read_warning = warning_reason;
    let rename_reason = reason
        .clone()
        .or_else(|| {
            (!parsed.version.starts_with("2.") || parsed.cwd.is_empty())
                .then(|| "缺少改名所需的工作目录或版本".into())
        })
        .or_else(|| {
            mutations::check_rename_path_with_root(canonical_projects, path)
                .err()
                .map(|e| e.to_string())
        });
    Ok(ClaudeSessionSummary {
        storage_size: None,
        id: parsed.id.clone(),
        session_key: key_for(canonical_projects, path),
        title: parsed.title.clone(),
        cwd: parsed.cwd.clone(),
        workspace_root: crate::workspace_root::resolve_workspace_root(&parsed.cwd),
        path: path.to_owned(),
        updated_at: parsed.updated_at.clone(),
        message_count: parsed.message_count,
        last_message: parsed.last_message.clone(),
        status: status.into(),
        format_version: parsed.version.clone(),
        can_rename: rename_reason.is_none(),
        can_delete: true,
        rename_block_reason: rename_reason,
        delete_block_reason: None,
        read_error,
        read_warning,
    })
}
pub fn list_claude_sessions(
    paths: &ClaudePaths,
    limit: usize,
    query: Option<&str>,
) -> Result<Vec<ClaudeSessionSummary>> {
    let mut items = list_claude_sessions_without_storage(paths, limit, query)?;
    for item in &mut items {
        attach_storage_size(paths, item);
    }
    Ok(items)
}

pub(crate) fn list_claude_sessions_without_storage(
    paths: &ClaudePaths,
    limit: usize,
    query: Option<&str>,
) -> Result<Vec<ClaudeSessionSummary>> {
    let snapshot = activity::Snapshot::capture_readonly(paths);
    let needle = query.unwrap_or("").trim().to_lowercase();
    let files = files(paths)?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let canonical_projects = paths.projects.canonicalize()?;
    let mut sessions = Vec::new();
    for path in files {
        if is_agent_filename(&path) {
            continue;
        }
        let parsed = read_or_warning(&path, true);
        if parsed.saw_sidechain && !parsed.saw_primary {
            continue;
        }
        if needle.is_empty()
            || [&parsed.title, &parsed.id, &parsed.cwd]
                .iter()
                .any(|v| crate::services::search::contains_folded_str(v, &needle))
        {
            sessions.push((path, parsed));
        }
    }
    sessions.sort_by_cached_key(|(_, parsed)| {
        std::cmp::Reverse(crate::timestamps::sort_key_nanos(
            parsed.updated_at.as_deref(),
        ))
    });
    // Ownership and rename checks touch the disk, so only listed sessions get them.
    sessions
        .iter()
        .take(limit.clamp(1, 500))
        .map(|(path, parsed)| summary_with_root(&canonical_projects, path, parsed, &snapshot))
        .collect()
}

fn attach_storage_size(paths: &ClaudePaths, summary: &mut ClaudeSessionSummary) {
    use crate::session_storage::{self, StorageScope, StorageStatus};
    let mut size = session_storage::file_size(&paths.projects, &summary.path);
    if summary.read_error.is_some() {
        summary.storage_size = Some(session_storage::SessionStorageSize::unavailable(
            StorageScope::File,
        ));
        return;
    }
    // A same-ID directory belongs to this transcript only when the native ID,
    // native filename and project all agree. Duplicate IDs in other files do not inherit it.
    if summary.path.file_stem().and_then(|s| s.to_str()) == Some(&summary.id) {
        let directory = summary.path.with_extension("");
        match fs::symlink_metadata(&directory) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                size = session_storage::directory_size(
                    &paths.projects,
                    &directory,
                    Some(&summary.path),
                    &summary.session_key,
                );
            }
            Ok(_) => {
                size.scope = StorageScope::Directory;
                size.status = StorageStatus::Partial;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                size.scope = StorageScope::Directory;
                size.status = StorageStatus::Partial;
            }
        }
    }
    summary.storage_size = Some(size);
}
pub fn claude_session_summary(paths: &ClaudePaths, key: &str) -> Result<ClaudeSessionSummary> {
    let mut summary = claude_session_summary_without_storage(paths, key)?;
    attach_storage_size(paths, &mut summary);
    Ok(summary)
}

pub(crate) fn claude_session_summary_without_storage(
    paths: &ClaudePaths,
    key: &str,
) -> Result<ClaudeSessionSummary> {
    let (path, parsed) = resolve(paths, key)?;
    summary(
        paths,
        &path,
        &parsed,
        &activity::Snapshot::capture_readonly(paths),
    )
}
pub fn claude_session_detail(
    paths: &ClaudePaths,
    request: &ClaudeDetailRequest,
) -> Result<ClaudeSessionDetail> {
    let mut detail = claude_session_detail_without_storage(paths, request)?;
    attach_storage_size(paths, &mut detail.summary);
    Ok(detail)
}

pub(crate) fn claude_session_detail_without_storage(
    paths: &ClaudePaths,
    request: &ClaudeDetailRequest,
) -> Result<ClaudeSessionDetail> {
    if let Some(agent_id) = &request.agent_id {
        return subagents::detail(paths, request, agent_id);
    }
    let (path, parsed) = resolve(paths, &request.session_key)?;
    let page = crate::history_navigation::paginate_window(
        &parsed.events,
        |event| event.id.as_str(),
        request.before.as_deref(),
        request.limit,
        false,
    )?;
    let mut events: Vec<_> = parsed.events[page.start..page.end]
        .iter()
        .map(|event| (**event).clone())
        .collect();
    for event in &mut events {
        if let Some(user) = &mut event.user_message {
            user.refresh_files(Some(&parsed.cwd));
        }
    }
    let summary = summary(
        paths,
        &path,
        &parsed,
        &activity::Snapshot::capture_readonly(paths),
    )?;
    Ok(ClaudeSessionDetail {
        agent: None,
        subagents: Some(subagents::collection(paths, &path, &parsed)),
        timeline: request.before.is_none().then(|| parsed.timeline.clone()),
        after_cursor: page.after_cursor,
        history: Some(parsed.history.metadata(None)),
        summary,
        events,
        total_events: page.total,
        has_more: page.has_more,
        before_cursor: page.before_cursor,
    })
}
/// Visit the same newest-first pages as search without constructing UI detail.
pub(crate) fn visit_search_events(
    paths: &ClaudePaths,
    key: &str,
    max_pages: usize,
    mut visit: impl FnMut(&ClaudeHistoryEvent) -> Result<bool>,
) -> Result<()> {
    let (_, parsed) = resolve(paths, key)?;
    for page in parsed.events.rchunks(500).take(max_pages) {
        for event in page {
            if !visit(event.as_ref())? {
                return Ok(());
            }
        }
    }
    Ok(())
}

pub fn read_attachment(
    paths: &ClaudePaths,
    request: &crate::user_message::SessionAttachmentRequest,
) -> Result<crate::user_message::SessionAttachmentResponse> {
    let (path, parsed) = resolve(paths, &request.session_key)?;
    let before = reader::stamp(&path)?;
    let mut user = parsed
        .events
        .iter()
        .filter_map(|e| e.user_message.as_ref())
        .find(|m| m.id == request.message_id)
        .cloned()
        .context("Claude 附件消息已变化或不存在")?;
    user.refresh_files(Some(&parsed.cwd));
    let result = user.read_attachment(&request.attachment_id)?;
    ensure!(
        before == reader::stamp(&path)?,
        "Claude 会话已变化，请刷新后重试"
    );
    Ok(result)
}
pub(crate) fn notification_snapshots(
    paths: &ClaudePaths,
) -> Result<crate::native_probe::NativeScan> {
    use crate::native_probe::NativeScan;
    let mut scan = NativeScan::default();
    let files = files(paths)?;
    if files.is_empty() {
        return Ok(scan);
    }
    let canonical_root = paths.projects.canonicalize()?;
    for path in files {
        if is_agent_filename(&path) {
            continue;
        }
        match reader::probe_snapshot_if_primary(&path, &canonical_root) {
            Ok(Some(snapshot)) => scan.streams.push(snapshot),
            Ok(None) => {}
            Err(_) => scan.errors += 1,
        }
    }
    Ok(scan)
}

/// The main transcripts, and the registrations of the running processes:
/// their status says when a finished turn may be delivered.
pub(crate) fn notification_watch(paths: &ClaudePaths) -> crate::watch::WatchList {
    let mut list = crate::watch::WatchList::default();
    let root = list.root(&paths.projects);
    let registrations = paths.config.join("sessions");
    list.depends_on(&registrations);
    for entry in fs::read_dir(&registrations).into_iter().flatten().flatten() {
        if entry.path().extension().is_some_and(|x| x == "json") {
            list.index(entry.path());
        }
    }
    let mut transcripts = Vec::new();
    for entry in walkdir::WalkDir::new(&root)
        .follow_links(false)
        .max_depth(8)
        .into_iter()
        .filter_entry(session_entry)
        .flatten()
    {
        if entry.file_type().is_dir() {
            list.depends_on(entry.path());
        } else if entry.path().extension().is_some_and(|x| x == "jsonl")
            && !is_agent_filename(entry.path())
        {
            transcripts.push(vec![entry.into_path()]);
        }
    }
    list.sessions(transcripts);
    list
}

/// [`notification_snapshots`] of the changed files alone.
pub(crate) fn notification_changes(
    paths: &ClaudePaths,
    changed: &[PathBuf],
) -> Result<crate::native_probe::NativeScan> {
    let mut scan = crate::native_probe::NativeScan::default();
    let transcripts: Vec<_> = changed
        .iter()
        .filter(|path| path.extension().is_some_and(|x| x == "jsonl") && path.exists())
        .collect();
    if transcripts.is_empty() {
        return Ok(scan);
    }
    let root = paths.projects.canonicalize()?;
    for path in transcripts {
        match reader::probe_snapshot_if_primary(path, &root) {
            Ok(snapshot) => scan.streams.extend(snapshot),
            Err(_) => scan.errors += 1,
        }
    }
    Ok(scan)
}

pub(crate) fn probe_snapshot_for_path(
    paths: &ClaudePaths,
    path: &Path,
) -> Result<crate::native_probe::NativeStreamSnapshot> {
    let canonical_root = paths.projects.canonicalize()?;
    let parsed = reader::scanned(path)?;
    reader::probe_snapshot(path, &canonical_root, &parsed)
}

#[derive(Debug, Clone)]
pub struct ClaudePrompt {
    pub turn_id: String,
    pub timestamp_ms: i64,
    pub ambiguous: bool,
    pub cancelled: bool,
    pub last_activity_position: u64,
    pub last_activity_ms: Option<i64>,
    pub last_api_error_position: Option<u64>,
}
/// A tool call of the current turn, in the order the transcript records
/// them. Kept after its answer so a permission notification read late can
/// still tell which call it was about.
#[derive(Debug, Clone)]
pub(crate) struct ClaudeToolCall {
    call_id: String,
    name: String,
    /// Records up to and including its result or permission response.
    settled: Option<u64>,
    /// The plan or questions of an ExitPlanMode or AskUserQuestion call.
    question: Option<crate::native_probe::NativeTurnEvent>,
}
impl ClaudeToolCall {
    /// Approximate cache weight, in bytes.
    fn weight(&self) -> usize {
        88 + self.call_id.capacity()
            + self.name.capacity()
            + self
                .question
                .as_ref()
                .map_or(0, |q| 160 + q.turn_id.capacity() + q.body.capacity())
    }
}
/// The shells and monitors of the session, as far as its transcript tells.
/// Every start is recorded, but a task stopped from the UI, a monitor that
/// timed out, and a process that exited leave no end behind.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClaudeBackground {
    tasks: HashMap<String, ClaudeTask>,
    /// Records up to and including the last message a person sent. A
    /// completion only waits for tasks started since: an older one, such as a
    /// server, was already running when they asked.
    asked: u64,
    /// When the last of those tasks ended.
    last_end_ms: Option<i64>,
}
#[derive(Debug, Clone, Copy)]
struct ClaudeTask {
    /// Records up to and including its start; `None` when only its end is in
    /// the transcript.
    started: Option<u64>,
    state: ClaudeTaskState,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeTaskState {
    Shell,
    /// `until_ms` is when it gives up by itself.
    Monitor {
        until_ms: Option<i64>,
    },
    Ended,
}
impl ClaudeTask {
    fn running(&self, now_ms: i64) -> bool {
        match self.state {
            ClaudeTaskState::Shell => true,
            ClaudeTaskState::Monitor { until_ms } => until_ms.is_none_or(|until| until > now_ms),
            ClaudeTaskState::Ended => false,
        }
    }
}
impl ClaudeBackground {
    /// Whether the task is known to have started before the person last wrote.
    fn older(&self, task: &str) -> bool {
        self.tasks
            .get(task)
            .and_then(|task| task.started)
            .is_some_and(|started| started <= self.asked)
    }
    /// The tasks a completion waits for that still run. Those a Stop hook did
    /// not list had already ended without a record.
    fn awaited<'a>(
        &'a self,
        now_ms: i64,
        listed: Option<&'a [String]>,
    ) -> impl Iterator<Item = &'a ClaudeTask> {
        self.tasks.iter().filter_map(move |(id, task)| {
            (task.running(now_ms)
                && !self.older(id)
                && listed.is_none_or(|listed| listed.contains(id)))
            .then_some(task)
        })
    }
    fn older_running(&self, now_ms: i64) -> bool {
        self.tasks
            .iter()
            .any(|(id, task)| task.running(now_ms) && self.older(id))
    }
    fn start(&mut self, task: &str, position: usize, state: ClaudeTaskState) {
        let started = Some(position as u64 + 1);
        self.tasks
            .insert(task.into(), ClaudeTask { started, state });
    }
    fn end(&mut self, id: &str, at_ms: Option<i64>) {
        if id.is_empty() {
            return;
        }
        let ended = ClaudeTask {
            started: self.tasks.get(id).and_then(|task| task.started),
            state: ClaudeTaskState::Ended,
        };
        let before = self.tasks.insert(id.into(), ended);
        // The transcript may repeat a notification when it is delivered.
        let repeated = before.is_some_and(|task| task.state == ClaudeTaskState::Ended);
        if !repeated && !self.older(id) {
            self.last_end_ms = self.last_end_ms.max(at_ms);
        }
    }
}
/// What the native registration says about work behind a finished turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeOwnerWork {
    /// No process owns the session any more.
    Exited,
    /// The session itself is active, or waits for the user.
    Running,
    /// Only shells of the session run, without telling which.
    Shell,
    /// Idle since this time, with no shell of its own left.
    Idle(Option<i64>),
    /// Not registered, not verified, or not updated since the turn ended.
    Unknown,
}
/// How a finished turn may be handed to the delivery queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeHandover {
    Send,
    /// Background work of the session itself still runs.
    Hold,
    /// The owner still runs delegated work or the Stop hooks of the turn, or
    /// has not yet reported its state since the turn ended a moment ago.
    Wait,
    /// The turn waited for background work and another turn took over.
    Superseded,
}
/// Longest time an owner that was not busy takes to report its state after a
/// turn: under a second in practice, plus the age of a cached registration.
const OWNER_SETTLE_MS: i64 = 3_000;

/// The call a permission notification is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudePermissionTarget<'a> {
    /// A plan or question call of this tool: the event whose category and
    /// text it takes.
    Question {
        tool: &'a str,
        event: &'a crate::native_probe::NativeTurnEvent,
    },
    /// Any other tool call, or a prompt whose calls are no longer read.
    Tool,
    /// The transcript does not show the call yet.
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeNotificationState {
    Current,
    Pending,
    Obsolete,
}
#[derive(Debug, Clone)]
pub struct ClaudeNotificationContext {
    pub stream: crate::native_probe::NativeStreamSnapshot,
    pub prompts: HashMap<String, ClaudePrompt>,
    pub path: PathBuf,
    pub project: String,
    pub current_turn: Option<String>,
    pub(crate) turn_calls: Arc<Vec<ClaudeToolCall>>,
    /// Until when the verified native owner counts as busy with the current
    /// turn: with delegated agents or workflows, or with its Stop hooks, one
    /// of which may still continue it. A registration left busy from before
    /// the turn's answer is trusted for as long as a delivery waits for its
    /// source.
    busy_until_ms: Option<i64>,
    owner_work: ClaudeOwnerWork,
    /// End of the current turn, while the owner's state predates it.
    unreported_end_ms: Option<i64>,
    background: ClaudeBackground,
}
impl ClaudeNotificationContext {
    /// What the shells and monitors a finished turn waits for did since: those
    /// started after the last message a person sent. `listed` are the tasks
    /// the turn's Stop hook saw running, if one reported it. The verified
    /// registration decides whether any shell runs, but not which; the
    /// transcript answers that, and for a monitor, which the registration may
    /// not report, and for a session without a current registration.
    pub fn background_work(
        &self,
        turn_id: &str,
        ended_ms: i64,
        now_ms: i64,
        listed: Option<&[String]>,
    ) -> crate::native_probe::BackgroundWork {
        use crate::native_probe::BackgroundWork::*;
        if self.current_turn.as_deref() != Some(turn_id) {
            return Superseded;
        }
        let ended = |at_ms: Option<i64>| Finished {
            at_ms: at_ms.max(self.background.last_end_ms).unwrap_or(ended_ms),
        };
        let mut awaited = self.background.awaited(now_ms, listed);
        // A listed task the transcript does not know belongs to this turn.
        let unknown = listed.is_some_and(|listed| {
            listed
                .iter()
                .any(|id| !self.background.tasks.contains_key(id))
        });
        match self.owner_work {
            ClaudeOwnerWork::Exited => Exited,
            ClaudeOwnerWork::Running => Running,
            ClaudeOwnerWork::Idle(at_ms) => {
                if awaited.any(|task| matches!(task.state, ClaudeTaskState::Monitor { .. })) {
                    Running
                } else {
                    ended(at_ms)
                }
            }
            _ if unknown || awaited.next().is_some() => Running,
            // Some shell runs; only an older one the transcript shows running
            // accounts for it.
            ClaudeOwnerWork::Shell if !self.background.older_running(now_ms) => Running,
            ClaudeOwnerWork::Unknown if listed.is_none() && !self.waited(turn_id) => Unknown,
            ClaudeOwnerWork::Shell | ClaudeOwnerWork::Unknown => ended(None),
        }
    }

    /// Whether the transcript shows background work this turn waits for
    /// running when it ended.
    fn waited(&self, turn_id: &str) -> bool {
        self.stream
            .events
            .iter()
            .any(|event| event.background && event.turn_id == turn_id)
    }

    /// How a finished turn found by polling or reported by a hook may be
    /// handed over. `listed` is as for [`Self::background_work`].
    pub fn completion_handover(
        &self,
        turn_id: &str,
        ended_ms: i64,
        now_ms: i64,
        listed: Option<&[String]>,
    ) -> ClaudeHandover {
        use crate::native_probe::{BackgroundWork, HoldDecision};
        let current = self.current_turn.as_deref() == Some(turn_id);
        let waited = match listed {
            Some([]) => false,
            Some(listed) if current => listed.iter().any(|id| !self.background.older(id)),
            _ => self.waited(turn_id),
        };
        if !current {
            return if waited {
                ClaudeHandover::Superseded
            } else {
                ClaudeHandover::Send
            };
        }
        if self.completion_deferred(turn_id, now_ms) {
            return ClaudeHandover::Wait;
        }
        let work = self.background_work(turn_id, ended_ms, now_ms, listed);
        if waited || work == BackgroundWork::Running {
            return match work.decide(ended_ms, now_ms) {
                HoldDecision::Release => ClaudeHandover::Send,
                HoldDecision::Keep | HoldDecision::Drop => ClaudeHandover::Hold,
            };
        }
        if self
            .unreported_end_ms
            .is_some_and(|end_ms| now_ms.saturating_sub(end_ms) < OWNER_SETTLE_MS)
        {
            return ClaudeHandover::Wait;
        }
        ClaudeHandover::Send
    }

    /// A terminal turn is not the thread's end while the verified native owner
    /// is still busy: delegated work will wake the session, or a Stop hook may
    /// send Claude back to work.
    pub fn completion_deferred(&self, turn_id: &str, now_ms: i64) -> bool {
        self.busy_until_ms.is_some_and(|until| now_ms < until)
            && self.current_turn.as_deref() == Some(turn_id)
    }
    /// Calls that waited for the user when a notice arrived, answered since or
    /// not. `observed_records` is the transcript's length then; a call
    /// settled within it no longer waited.
    fn waiting_calls(
        &self,
        observed_records: Option<u64>,
    ) -> impl Iterator<Item = &ClaudeToolCall> {
        self.turn_calls.iter().filter(move |call| {
            call.settled
                .is_none_or(|settled| observed_records.is_some_and(|n| settled > n))
        })
    }

    /// The call a permission notification of the prompt is about: the one of
    /// the tool it names, else a waiting plan or question, else any other
    /// waiting tool. A plan or question owns the notification, which then
    /// shares its claim with the PermissionRequest and with polling; any
    /// other tool keeps the permission category.
    pub fn permission_target(
        &self,
        prompt_id: &str,
        tool: Option<&str>,
        observed_records: Option<u64>,
    ) -> ClaudePermissionTarget<'_> {
        use ClaudePermissionTarget::*;
        let Some(prompt) = self.prompts.get(prompt_id).filter(|p| !p.ambiguous) else {
            return Tool;
        };
        // Calls are kept for the current turn only, and an explicit
        // permission request in the transcript names its own tool call.
        if self.current_turn.as_ref() != Some(&prompt.turn_id)
            || self.stream.events.iter().any(|event| {
                event.prompt_id.as_deref() == Some(prompt_id)
                    && crate::native_probe::event_category(event) == "authorization"
            })
        {
            return Tool;
        }
        let waiting = || self.waiting_calls(observed_records);
        let named = waiting().find(|call| Some(call.name.as_str()) == tool);
        let Some(call) = named
            .or_else(|| waiting().find(|call| call.question.is_some()))
            .or_else(|| waiting().next())
        else {
            return Unknown;
        };
        match &call.question {
            Some(event) => Question {
                tool: &call.name,
                event,
            },
            None => Tool,
        }
    }

    /// Whether the user already dealt with what a reply or permission notice
    /// asked for: its own call has a result, or a later turn began. Another
    /// call still waiting does not keep the notice alive.
    fn wait_ended(
        &self,
        prompt: &ClaudePrompt,
        kind: &str,
        tool: Option<&str>,
        received_ms: i64,
        observed_records: Option<u64>,
    ) -> bool {
        if self.current_turn.as_ref() != Some(&prompt.turn_id) {
            return self.prompts.values().any(|later| {
                Some(&later.turn_id) == self.current_turn.as_ref()
                    && later.timestamp_ms > received_ms
            });
        }
        let waiting = || self.waiting_calls(observed_records);
        waiting()
            .find(|call| Some(call.name.as_str()) == tool)
            // The notice may use a display name instead of the tool's own.
            .or_else(|| {
                (kind == "authorization")
                    .then(|| waiting().find(|call| call.question.is_none()))
                    .flatten()
            })
            .is_some_and(|call| call.settled.is_some())
    }

    /// Whether an API error is the last thing the prompt's turn did.
    pub fn ended_by_api_error(&self, prompt_id: &str) -> bool {
        self.prompts.get(prompt_id).is_some_and(|prompt| {
            prompt
                .last_api_error_position
                .is_some_and(|error| error > prompt.last_activity_position)
        })
    }

    /// A hook is terminal evidence for its own prompt, not for the whole process.
    /// Successful historical turns remain deliverable; failures must still be
    /// current, and a reply or permission notice must still be unanswered.
    /// `tool` is the tool such a notice names.
    pub fn hook_state(
        &self,
        prompt_id: &str,
        kind: &str,
        tool: Option<&str>,
        received_ms: i64,
        observed_records: Option<u64>,
    ) -> ClaudeNotificationState {
        use ClaudeNotificationState::*;
        let Some(prompt) = self.prompts.get(prompt_id).filter(|p| !p.ambiguous) else {
            return Pending;
        };
        if prompt.cancelled {
            return Obsolete;
        }
        if !matches!(kind, "completion" | "failure") {
            return if self.wait_ended(prompt, kind, tool, received_ms, observed_records) {
                Obsolete
            } else {
                Current
            };
        }
        let terminal = self.stream.events.iter().find(|e| {
            e.turn_id == prompt.turn_id && matches!(e.kind.as_str(), "completion" | "failure")
        });
        if kind == "completion" {
            if let Some(event) = terminal {
                return if event.kind == "completion" {
                    Current
                } else {
                    Obsolete
                };
            }
            return if self.current_turn.as_ref() != Some(&prompt.turn_id)
                || prompt.last_activity_ms.is_some_and(|ms| ms > received_ms)
            {
                Obsolete
            } else {
                Pending
            };
        }
        if self.current_turn.as_ref() != Some(&prompt.turn_id)
            || terminal.is_some_and(|e| e.kind == "completion")
            || observed_records.is_some_and(|n| prompt.last_activity_position > n)
            || prompt.last_activity_ms.is_some_and(|ms| ms > received_ms)
            || prompt
                .last_api_error_position
                .is_some_and(|n| prompt.last_activity_position > n)
        {
            Obsolete
        } else {
            Current
        }
    }
}
/// The background work the turn behind a held completion left running.
pub fn background_work(
    session_key: &str,
    event: &crate::native_probe::NativeTurnEvent,
) -> Result<crate::native_probe::BackgroundWork> {
    let Some(context) =
        notification_context_for_key(&ClaudePaths::default_for_user()?, session_key)?
    else {
        return Ok(crate::native_probe::BackgroundWork::Superseded);
    };
    Ok(context.background_work(
        &event.turn_id,
        event.timestamp_ms,
        jiff::Timestamp::now().as_millisecond(),
        None,
    ))
}

/// `None` once the transcript is gone, which no later read can change.
pub fn notification_context_for_key(
    paths: &ClaudePaths,
    key: &str,
) -> Result<Option<ClaudeNotificationContext>> {
    match find_located(paths, key)? {
        Some(path) if delete_file_exists(&path)? => notification_context(paths, &path).map(Some),
        _ => Ok(None),
    }
}
/// Drops the cached registrations, so that the next [`notification_context`]
/// sees a state the owner reported a moment ago.
pub fn refresh_notification_owner() {
    activity::evict_idle_cache(std::time::Duration::ZERO);
}

/// Targeted read for hook correlation and delivery verification; no full-provider scan.
pub fn notification_context(paths: &ClaudePaths, path: &Path) -> Result<ClaudeNotificationContext> {
    let root = paths.projects.canonicalize()?;
    let relative = path
        .strip_prefix(&paths.projects)
        .or_else(|_| path.strip_prefix(&root))
        .context("Claude notification path is outside session storage")?;
    ensure!(
        relative.components().count() == 2 && path.extension().is_some_and(|e| e == "jsonl"),
        "Claude notification source must be a main transcript"
    );
    let canonical_path = root.join(relative);
    let path = canonical_path.as_path();
    let mut component = root.clone();
    for part in relative.components() {
        component.push(part);
        ensure!(
            !fs::symlink_metadata(&component)?.file_type().is_symlink(),
            "Claude notification source contains a link"
        );
    }
    let before = reader::stamp(path)?;
    let parsed = reader::read_light(path)?;
    let stream = reader::probe_snapshot(path, &root, &parsed)?;
    ensure!(
        before == reader::stamp(path)?,
        "Claude notification source changed during read"
    );
    let assessment = activity::Snapshot::capture_readonly(paths).assess(&parsed, path);
    let busy_until_ms = (assessment.native_status() == Some("busy")).then(|| {
        busy_settled_ms(&parsed, &assessment).map_or(i64::MAX, |settled_ms| {
            settled_ms.saturating_add(crate::db::NOTIFICATION_SOURCE_WAIT_MS)
        })
    });
    let status_ms = assessment.native_status_updated_at();
    // A shell outlives turns without a new status, so its time says nothing.
    let unreported_end_ms = parsed.last_terminal_at.filter(|end_ms| {
        assessment.native_status() != Some("shell") && status_ms.is_some_and(|ms| ms < *end_ms)
    });
    let owner_work = match assessment.native_status() {
        _ if assessment.ownership == activity::Ownership::Inactive => ClaudeOwnerWork::Exited,
        Some("shell") => ClaudeOwnerWork::Shell,
        _ if unreported_end_ms.is_some() => ClaudeOwnerWork::Unknown,
        Some("busy" | "waiting") => ClaudeOwnerWork::Running,
        Some("idle") => ClaudeOwnerWork::Idle(status_ms),
        _ => ClaudeOwnerWork::Unknown,
    };
    Ok(ClaudeNotificationContext {
        stream,
        prompts: parsed.prompts.clone(),
        current_turn: parsed.current_turn.clone(),
        turn_calls: parsed.turn_calls.clone(),
        busy_until_ms,
        owner_work,
        unreported_end_ms,
        background: parsed.background.clone(),
        path: path.into(),
        project: Path::new(&parsed.cwd)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
    })
}

fn is_agent_filename(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("agent-"))
}

/// When the transcript settled, if that is later than the owner's busy report.
fn busy_settled_ms(parsed: &Parsed, assessment: &activity::Assessment) -> Option<i64> {
    if parsed.turn_open {
        return None;
    }
    let settled_ms = parsed
        .last_terminal_at
        .or_else(|| parsed.updated_at.as_deref().and_then(reader::millis))
        .or(parsed.last_turn_at);
    assessment
        .native_status_updated_at()
        .zip(settled_ms)
        .filter(|(status_ms, settled_ms)| settled_ms > status_ms)
        .map(|(_, settled_ms)| settled_ms)
}
fn prompt_for_turn(parsed: &Parsed, turn: &str) -> Option<String> {
    parsed
        .prompts
        .iter()
        .find(|(_, p)| !p.ambiguous && p.turn_id == turn)
        .map(|(id, _)| id.clone())
}
