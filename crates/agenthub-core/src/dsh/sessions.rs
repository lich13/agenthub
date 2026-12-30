//! DeepSeek Harness (DSH) native session listing, reading, and 5-action mutations.
//! Backed by `$DSH_HOME/storages/workspace.json`, `storages/session_projcache`,
//! and `sessions/<project>/<session>/session.v{1..4}.jsonl[.zstd]`.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{
    archived, archived_for_change, directory, ensure_no_running_dsh_process, file_stamp,
    first_line, leaf_first, log_reader, origin, read_bounded, registry, regular_file, remove_cache,
    remove_references, remove_session, save_registry, valid_id, Archived, DshPaths, Origin,
    HEADER_LIMIT, RESUME_PINS,
};

/// How long one session list serves the items of a batch.
const SESSION_LIST_TTL: std::time::Duration = std::time::Duration::from_secs(1);
use crate::{
    provider_sessions::{
        matches_query, newest_first, paginate_provider_detail, ProviderDetailRequest,
        ProviderHistoryEvent, ProviderHistorySnapshot, ProviderListRequest, ProviderSessionDetail,
        ProviderSessionSummary,
    },
    services::sessions::{SessionBatchItem, SessionBatchItemResult, SessionOperation},
    session_delete::{self, Outcome},
    session_storage,
};

const LOG_FILE_LIMIT: u64 = 128 * 1024 * 1024;
const PROJCACHE_LIMIT: u64 = 4 * 1024 * 1024;
pub const MAX_DSH_TITLE_BYTES: usize = 80;

#[derive(Debug, Clone)]
struct DiscoveredSession {
    id: String,
    project_key: String,
    dir: PathBuf,
    log_path: PathBuf,
    version: u32,
    compressed: bool,
    header: Value,
    origin: Origin,
}

impl DiscoveredSession {
    fn is_child(&self) -> bool {
        matches!(self.origin, Origin::Child(_))
    }

    fn parent(&self) -> Option<&str> {
        match &self.origin {
            Origin::Child(parent) => parent.as_deref(),
            _ => None,
        }
    }

    fn is_internal_no_cwd(&self) -> bool {
        self.project_key == "_no-cwd" && self.header.get("cwd").and_then(Value::as_str).is_none()
    }
}

fn check_host_dsh_stopped_for(paths: &DshPaths) -> Result<()> {
    let default_home = DshPaths::default_for_user()?.home;
    if !crate::platform::same_canonical_dir(&paths.home, &default_home) {
        return Ok(());
    }
    ensure_no_running_dsh_process(
        "无法核验 DeepSeek Harness 运行状态",
        "DeepSeek Harness 正在运行，请先退出后再执行归档、恢复或删除操作",
    )
}

struct ExclusiveSessionLease {
    file: File,
}

impl Drop for ExclusiveSessionLease {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // SAFETY: The File still owns the descriptor whose advisory lock is being released.
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn try_acquire_session_lease(session_dir: &Path) -> Result<Option<ExclusiveSessionLease>> {
    let lock_path = session_dir.join("session.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NOFOLLOW);
    let file = options
        .open(&lock_path)
        .context("无法打开 DSH 会话锁文件")?;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;
    // SAFETY: The File owns this live descriptor throughout the advisory lock operation.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
        ) {
            return Ok(None);
        }
        return Err(err).context("无法校验 DSH 会话锁状态");
    }
    // Verify inode stability after acquiring flock (matches DSH SessionWriteLease)
    let fd_meta = file.metadata()?;
    let path_meta = fs::symlink_metadata(&lock_path)?;
    if (fd_meta.dev(), fd_meta.ino()) != (path_meta.dev(), path_meta.ino()) {
        // SAFETY: The File still owns the descriptor whose advisory lock is being released.
        unsafe {
            let _ = libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
        return Ok(None);
    }
    Ok(Some(ExclusiveSessionLease { file }))
}

fn probe_session_locked_readonly(session_dir: &Path) -> std::io::Result<bool> {
    crate::file_stamp::probe_advisory_lock(&session_dir.join("session.lock"), libc::LOCK_EX)
}

fn pick_generation(session_dir: &Path) -> Result<Option<(u32, bool, PathBuf)>> {
    let mut generations = Vec::new();
    for entry in fs::read_dir(session_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(version) = name
            .strip_prefix("session.v")
            .and_then(|n| n.split('.').next())
            .and_then(|v| v.parse::<u32>().ok())
        {
            if name == format!("session.v{version}.jsonl")
                || name == format!("session.v{version}.jsonl.zstd")
            {
                generations.push((version, name.ends_with(".zstd"), entry.path()));
            }
        }
    }
    generations.sort_by_key(|g| (g.0, !g.1));
    Ok(generations.pop().filter(|(v, _, _)| (1..=4).contains(v)))
}

fn read_header_json(path: &Path, compressed: bool, expected_id: &str) -> Result<Value> {
    let line = first_line(path, compressed)?;
    ensure!(
        !line.is_empty() && line.len() as u64 <= HEADER_LIMIT,
        "DSH 会话头不完整或过大"
    );
    let value: Value = serde_json::from_slice(&line).context("DSH 会话头损坏")?;
    ensure!(
        value["type"] == "session" && value["id"].as_str() == Some(expected_id),
        "不匹配的 DSH 会话头身份"
    );
    Ok(value)
}

fn discover_all_sessions(paths: &DshPaths) -> Result<Vec<DiscoveredSession>> {
    let (dirs, _) = super::notifications::session_directories(paths)?;
    Ok(discover_directories(&dirs))
}

fn discover_directories(dirs: &[super::notifications::SessionDirectory]) -> Vec<DiscoveredSession> {
    dirs.iter()
        .filter_map(|dir| {
            discover_session(dir.path.clone(), dir.project.clone(), &dir.id)
                .ok()
                .flatten()
        })
        .collect()
}

fn discover_session(
    dir: PathBuf,
    project_key: String,
    id: &str,
) -> Result<Option<DiscoveredSession>> {
    let Some((version, compressed, log_path)) = pick_generation(&dir)? else {
        return Ok(None);
    };
    let header = read_header_json(&log_path, compressed, id)?;
    Ok(Some(DiscoveredSession {
        id: id.into(),
        project_key,
        dir,
        log_path,
        version,
        compressed,
        origin: origin(&header),
        header,
    }))
}

fn decode_log_lines(
    path: &Path,
    compressed: bool,
    on_line: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    decode_log_lines_checked(path, compressed, false, on_line).map(|_| ())
}

// Append requires a complete source. Readers may still show already completed
// frames while DSH is writing its next frame.
fn decode_log_lines_checked(
    path: &Path,
    compressed: bool,
    for_append: bool,
    mut on_line: impl FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    let file = regular_file(path)?;
    ensure!(
        file.metadata()?.len() <= LOG_FILE_LIMIT,
        "DSH 会话日志超出读取上限"
    );
    let mut reader = BufReader::with_capacity(
        64 * 1024,
        log_reader(file, compressed)?.take(LOG_FILE_LIMIT + 1),
    );
    let mut line = Vec::new();
    let mut total = 0;
    let mut needs_newline = false;
    loop {
        line.clear();
        let frame_open = match reader.read_until(b'\n', &mut line) {
            Ok(_) => false,
            Err(error) if compressed && error.kind() == ErrorKind::UnexpectedEof => {
                ensure!(!for_append, "DSH Zstandard 尾帧不完整，已拒绝改名");
                true
            }
            Err(error) if compressed && error.kind() == ErrorKind::Other => {
                bail!("DSH Zstandard 帧损坏")
            }
            Err(error) => return Err(error.into()),
        };
        if line.is_empty() {
            break;
        }
        total += line.len() as u64;
        ensure!(total <= LOG_FILE_LIMIT, "DSH 会话日志超出读取上限");
        needs_newline = !line.ends_with(b"\n");
        if !line.iter().all(u8::is_ascii_whitespace) {
            if for_append {
                serde_json::from_slice::<serde::de::IgnoredAny>(&line)
                    .context("DSH 会话日志记录损坏，已拒绝改名")?;
            }
            on_line(&line)?;
        }
        if frame_open {
            break;
        }
    }
    Ok(needs_newline)
}

fn epoch_ms_to_rfc3339(ms: i64) -> Option<String> {
    jiff::Timestamp::from_millisecond(ms)
        .ok()
        .map(|ts| crate::timestamps::format_utc(ts, false))
}

fn value_timestamp_rfc3339(val: &Value) -> Option<String> {
    if let Some(ms) = val.as_i64() {
        return epoch_ms_to_rfc3339(ms);
    }
    if let Some(s) = val.as_str().filter(|s| !s.trim().is_empty()) {
        return Some(s.to_owned());
    }
    None
}

#[derive(Default, Clone)]
struct FoldedMetadata {
    title: Option<String>,
    first_prompt: Option<String>,
    last_message: Option<String>,
    cwd: Option<String>,
    updated_at_ms: Option<i64>,
    message_count: usize,
    open_turn: bool,
    last_turn_failed: bool,
    waiting_approval: bool,
    waiting_question: bool,
}

static DSH_FOLD_CACHE: crate::read_cache::ReadCache<FoldedMetadata> =
    crate::read_cache::ReadCache::new(crate::resource_limits::DSH_SUMMARY_CACHE_BYTES)
        .with_entry_limit(crate::resource_limits::DSH_SUMMARY_ENTRIES)
        .with_native_metadata();

pub(crate) fn evict_idle_fold_cache(max_idle: std::time::Duration) {
    DSH_FOLD_CACHE.evict_idle(max_idle);
}

fn extract_content_plain_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = content.as_array() {
        let mut chunks = Vec::new();
        for item in arr {
            if item["type"].as_str() == Some("text") {
                if let Some(t) = item["text"].as_str().filter(|s| !s.is_empty()) {
                    chunks.push(t);
                }
            }
        }
        return chunks.join("\n");
    }
    String::new()
}

fn try_read_projcache(paths: &DshPaths, session: &DiscoveredSession) -> Option<FoldedMetadata> {
    let cache_path = paths
        .home
        .join("storages/session_projcache/sessions")
        .join(format!("{}.json", session.id));
    let cache_meta = fs::symlink_metadata(&cache_path).ok()?;
    if !cache_meta.is_file() || cache_meta.file_type().is_symlink() {
        return None;
    }
    let log_meta = fs::symlink_metadata(&session.log_path).ok()?;
    if cache_meta.modified().ok()? < log_meta.modified().ok()? {
        return None;
    }
    let bytes = read_bounded(&cache_path, PROJCACHE_LIMIT).ok()?;
    let json: Value = serde_json::from_slice(&bytes).ok()?;
    let ver = json["version"].as_u64()?;
    if !(3..=7).contains(&ver) {
        return None;
    }
    let record = json.get("record")?;
    if record["identity"]["createdAt"] != session.header["createdAt"] {
        return None;
    }
    let rows = record.get("rows")?;
    let title = rows["title"]["val"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let cwd = rows["workingDirectory"]["val"]
        .as_str()
        .or_else(|| record["identity"]["cwd"].as_str())
        .map(str::to_owned);
    let updated_at_ms = rows["sessionListMetadata"]["val"]["lastPromptAt"]
        .as_i64()
        .or_else(|| session.header["createdAt"].as_i64());
    let outline = &rows["turnOutline"]["val"];
    let outline = outline.as_array().or_else(|| outline["turns"].as_array());
    let message_count = outline.map_or(0, |arr| arr.len() * 2);
    let prompt = |item: &Value, limit: usize| {
        item["prompt"]
            .as_str()
            .or_else(|| item["title"].as_str())
            .or_else(|| item["summary"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().chars().take(limit).collect::<String>())
    };
    let first_prompt = outline
        .and_then(|arr| arr.first())
        .and_then(|item| prompt(item, 120));
    let last_message = outline
        .and_then(|arr| arr.last())
        .and_then(|item| prompt(item, 200));
    Some(FoldedMetadata {
        title,
        first_prompt,
        last_message,
        cwd,
        updated_at_ms,
        message_count,
        ..Default::default()
    })
}

fn fold_log_metadata(session: &DiscoveredSession) -> Result<std::sync::Arc<FoldedMetadata>> {
    DSH_FOLD_CACHE.read(
        &session.log_path,
        |meta, _| {
            (std::mem::size_of::<FoldedMetadata>()
                + [
                    &meta.title,
                    &meta.first_prompt,
                    &meta.last_message,
                    &meta.cwd,
                ]
                .iter()
                .map(|value| value.as_ref().map_or(0, String::capacity))
                .sum::<usize>()) as u64
        },
        || fold_log_metadata_uncached(session),
    )
}

fn fold_log_metadata_uncached(session: &DiscoveredSession) -> Result<FoldedMetadata> {
    let inherited_count = if session.header["isSeeded"] == true {
        session.header["inheritedEventCount"].as_u64().unwrap_or(0)
    } else {
        0
    };
    let mut meta = FoldedMetadata {
        cwd: session.header["cwd"].as_str().map(str::to_owned),
        updated_at_ms: session.header["createdAt"].as_i64(),
        ..Default::default()
    };
    let mut timed_question_tool = false;
    let mut pending_approvals: BTreeSet<String> = BTreeSet::new();
    let mut pending_questions: BTreeMap<String, bool> = BTreeMap::new();
    let mut line_index = 0usize;
    decode_log_lines(&session.log_path, session.compressed, |line| {
        if line_index == 0 {
            line_index += 1;
            return Ok(());
        }
        line_index += 1;
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            return Ok(());
        };
        let seq = row["seq"].as_u64();
        let is_inherited = seq.is_some_and(|s| s < inherited_count);
        if let Some(ts) = row["time"].as_i64() {
            meta.updated_at_ms = Some(meta.updated_at_ms.map_or(ts, |prev| prev.max(ts)));
        }
        let kind = row["type"].as_str().unwrap_or("");
        let data = &row["data"];
        match kind {
            "session/title" => {
                if let Some(t) = data["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    meta.title = Some(t.to_owned());
                }
            }
            "working-directory/change" => {
                if let Some(c) = data["cwd"].as_str().filter(|s| !s.is_empty()) {
                    meta.cwd = Some(c.to_owned());
                }
            }
            "request/header" if !is_inherited => {
                timed_question_tool = data["header"]["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| {
                        t["name"] == "ask_user_question"
                            && t["parameters"]["properties"].get("timeout").is_some()
                    });
            }
            "session/end-seed" => {
                meta.open_turn = false;
                meta.last_turn_failed = false;
                pending_approvals.clear();
                pending_questions.clear();
            }
            "turn/start" if !is_inherited => {
                meta.open_turn = true;
                meta.last_turn_failed = false;
            }
            "turn/end" if !is_inherited => {
                meta.open_turn = false;
                meta.last_turn_failed = matches!(
                    data["reason"]["kind"].as_str(),
                    Some("error" | "max-tokens")
                );
                pending_approvals.clear();
                pending_questions.retain(|_, continued| *continued);
            }
            "tool/call" if !is_inherited && data["name"] == "ask_user_question" => {
                if let Some(id) = data["callId"].as_str().filter(|s| !s.is_empty()) {
                    pending_questions.insert(id.to_owned(), false);
                }
            }
            "tool/result" if !is_inherited => {
                if let Some(id) = data["message"]["toolCallId"].as_str() {
                    let continued = timed_question_tool
                        && (dsh_pending_result(&data["message"]["content"])
                            || data["error"]["code"] == "TOOL_OUTCOME_UNKNOWN");
                    if continued {
                        if let Some(slot) = pending_questions.get_mut(id) {
                            *slot = true;
                        }
                    } else {
                        pending_questions.remove(id);
                    }
                }
            }
            "tool/ptc-dispatch"
                if !is_inherited
                    && data["name"] == "ask_user_question"
                    && data["isError"] != true
                    && dsh_pending_result(&data["content"]) =>
            {
                if let Some(id) = data["subCallId"].as_str().filter(|s| !s.is_empty()) {
                    pending_questions.insert(id.to_owned(), true);
                }
            }
            "approval/asked" if !is_inherited => {
                if let Some(id) = data["id"].as_str().filter(|s| !s.is_empty()) {
                    pending_approvals.insert(id.to_owned());
                }
            }
            "approval/decided" if !is_inherited => {
                if let Some(id) = data["id"].as_str() {
                    pending_approvals.remove(id);
                }
            }
            "user/message" => {
                let src = data["source"]["kind"].as_str().unwrap_or("user");
                if src == "user-question-reply" {
                    // The answer to a question whose tool call returned early.
                    if let Some(id) = data["source"]["callId"].as_str() {
                        pending_questions.remove(id);
                    }
                }
                if src == "user" {
                    if !is_inherited {
                        meta.last_turn_failed = false;
                        pending_approvals.clear();
                        pending_questions.clear();
                    }
                    let txt = extract_content_plain_text(&data["content"]);
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        meta.message_count += 1;
                        if meta.first_prompt.is_none() {
                            meta.first_prompt = Some(trimmed.chars().take(120).collect());
                        }
                        meta.last_message = Some(trimmed.chars().take(200).collect());
                    }
                }
            }
            "assistant/message" => {
                let txt = extract_content_plain_text(&data["message"]["content"]);
                let trimmed = txt.trim();
                if !trimmed.is_empty() {
                    meta.message_count += 1;
                    meta.last_message = Some(trimmed.chars().take(200).collect());
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    meta.waiting_approval = !pending_approvals.is_empty();
    meta.waiting_question = !pending_questions.is_empty();
    Ok(meta)
}

fn dsh_pending_result(content: &Value) -> bool {
    let txt = extract_content_plain_text(content);
    let trimmed = txt.trim();
    trimmed.eq_ignore_ascii_case("pending")
        || serde_json::from_str::<Value>(trimmed)
            .ok()
            .is_some_and(|v| v["status"] == "pending" || v["pending"] == true)
}

fn build_summary(
    paths: &DshPaths,
    session: &DiscoveredSession,
    archive: &Archived,
) -> ProviderSessionSummary {
    let locked = probe_session_locked_readonly(&session.dir).unwrap_or(false);
    let folded = fold_log_metadata(session).unwrap_or_else(|_| {
        // DSH's own projection still names a session whose log is too long
        // or too damaged to read.
        std::sync::Arc::new(try_read_projcache(paths, session).unwrap_or_default())
    });
    let archived = archive.ids.contains(&session.id);
    let running = !archived && locked && folded.open_turn;
    let title = folded
        .title
        .clone()
        .or_else(|| {
            folded
                .first_prompt
                .as_deref()
                .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(60).collect())
        })
        .unwrap_or_else(|| "未命名会话".into());
    let cwd = folded
        .cwd
        .clone()
        .or_else(|| session.header["cwd"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let updated_at = folded
        .updated_at_ms
        .and_then(epoch_ms_to_rfc3339)
        .or_else(|| {
            fs::symlink_metadata(&session.log_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| jiff::Timestamp::try_from(t).ok())
                .map(|ts| crate::timestamps::format_utc(ts, false))
        });
    let status = if archived {
        "archived"
    } else if locked && (folded.waiting_approval || folded.waiting_question) {
        "waiting"
    } else if !locked && folded.waiting_question {
        "reply_needed"
    } else if running {
        "running"
    } else if folded.last_turn_failed {
        "failed"
    } else {
        "idle"
    };
    let can_rename = session.version == 4 && !locked;
    let rename_block_reason = if session.version != 4 {
        Some("旧版 DSH 会话格式（v1-v3）为只读，不支持改名".into())
    } else if locked {
        Some("该会话正在 DeepSeek Harness 中打开，请先关闭或切换会话后再改名".into())
    } else {
        None
    };
    let workspace_root = crate::workspace_root::resolve_workspace_root(&cwd);
    ProviderSessionSummary {
        storage_size: None,
        id: session.id.clone(),
        session_key: session.id.clone(),
        title,
        cwd,
        workspace_root,
        path: session.log_path.clone(),
        archived,
        updated_at,
        message_count: folded.message_count,
        last_message: folded.last_message.clone(),
        status: status.into(),
        format_version: format!("dsh-v{}", session.version),
        can_rename,
        rename_block_reason,
        can_archive: true,
        archive_block_reason: None,
        can_delete: !locked,
        delete_block_reason: locked
            .then(|| "该会话正在 DeepSeek Harness 中运行，请先退出后再删除".into()),
        read_error: None,
        read_warning: archive.warning.map(str::to_owned),
    }
}

fn attach_storage_size(paths: &DshPaths, summary: &mut ProviderSessionSummary) {
    let dir = summary
        .path
        .parent()
        .expect("DSH log has a session directory");
    summary.storage_size = Some(session_storage::directory_size(
        &paths.home,
        dir,
        Some(&summary.path),
        &format!("dsh:{}", summary.id),
    ));
}

fn summary_with_storage(
    paths: &DshPaths,
    session: &DiscoveredSession,
    archive: &Archived,
) -> ProviderSessionSummary {
    let mut summary = build_summary(paths, session, archive);
    attach_storage_size(paths, &mut summary);
    summary
}

fn list_discovered(
    paths: &DshPaths,
    request: &ProviderListRequest,
    discovered: &[DiscoveredSession],
    archive: &Archived,
) -> Vec<ProviderSessionSummary> {
    let mut items: Vec<ProviderSessionSummary> = discovered
        .iter()
        .filter(|s| !s.is_child() && !s.is_internal_no_cwd())
        .filter(|s| match request.archived {
            Some(flag) => archive.ids.contains(&s.id) == flag,
            None => true,
        })
        .map(|s| build_summary(paths, s, archive))
        .filter(|item| matches_query(item, request.q.as_deref()))
        .collect();

    newest_first(&mut items, request.limit);
    items
}

pub fn list_sessions(
    paths: &DshPaths,
    request: &ProviderListRequest,
) -> Result<Vec<ProviderSessionSummary>> {
    let mut items = list_sessions_without_storage(paths, request)?;
    for item in &mut items {
        attach_storage_size(paths, item);
    }
    Ok(items)
}

pub(crate) fn list_sessions_without_storage(
    paths: &DshPaths,
    request: &ProviderListRequest,
) -> Result<Vec<ProviderSessionSummary>> {
    Ok(list_discovered(
        paths,
        request,
        &discover_all_sessions(paths)?,
        &archived(paths),
    ))
}

pub(crate) fn probe_sessions(
    paths: &DshPaths,
    request: &ProviderListRequest,
    candidate: impl Fn(&ProviderSessionSummary) -> bool,
) -> Result<(Vec<ProviderSessionSummary>, crate::native_probe::NativeScan)> {
    let archive = archived(paths);
    let (dirs, count) = super::notifications::session_directories(paths)?;
    let items = list_discovered(paths, request, &discover_directories(&dirs), &archive);
    let selected: BTreeSet<_> = items
        .iter()
        .filter(|s| candidate(s))
        .map(|s| s.id.as_str())
        .collect();
    let scan = if count <= 10_000 && !selected.is_empty() {
        super::notifications::scan_directories(&dirs, &archive.ids, |id| selected.contains(id))
    } else {
        crate::native_probe::NativeScan::default()
    };
    Ok((items, scan))
}

fn find_root_session(paths: &DshPaths, id: &str) -> Result<DiscoveredSession> {
    valid_id(id)?;
    ensure!(paths.home.is_absolute(), "DSH_HOME 必须是绝对路径");
    if directory(&paths.home)? {
        let root = paths.home.join("sessions");
        if directory(&root)? {
            for project in fs::read_dir(root)? {
                let project = project?;
                let kind = project.file_type()?;
                let key = project.file_name().to_string_lossy().into_owned();
                if !kind.is_dir() || kind.is_symlink() || key == RESUME_PINS {
                    continue;
                }
                let dir = project.path().join(id);
                let Ok(metadata) = fs::symlink_metadata(&dir) else {
                    continue;
                };
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    continue;
                }
                if let Ok(Some(session)) = discover_session(dir, key, id) {
                    if !session.is_child() {
                        return Ok(session);
                    }
                }
            }
        }
    }
    bail!("未找到 DeepSeek Harness 会话：{id}")
}

pub fn session_summary(paths: &DshPaths, id: &str) -> Result<ProviderSessionSummary> {
    let mut summary = session_summary_without_storage(paths, id)?;
    attach_storage_size(paths, &mut summary);
    Ok(summary)
}

pub(crate) fn session_summary_without_storage(
    paths: &DshPaths,
    id: &str,
) -> Result<ProviderSessionSummary> {
    let found = find_root_session(paths, id)?;
    Ok(build_summary(paths, &found, &archived(paths)))
}

/// The stored object of an image reference. Files DSH keeps verbatim live in
/// a tree of their own and are never read as images.
fn stored_image(paths: &DshPaths, part: &Value) -> Option<PathBuf> {
    let digest = part["attachment"]["attachmentId"]
        .as_str()
        .filter(|_| part["type"] == "image")?
        .strip_prefix("sha256:")?;
    let valid = digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    valid.then(|| {
        paths
            .home
            .join("attachments/v1/objects")
            .join(&digest[..2])
            .join(digest)
    })
}

/// Stored objects are named after their digest; the message knows the name
/// the user gave them.
fn name_stored_images(message: &mut crate::user_message::UserMessage, content: &Value) {
    for attachment in &mut message.attachments {
        let digest = attachment
            .path
            .as_deref()
            .and_then(|p| p.rsplit('/').next());
        let name = content.as_array().into_iter().flatten().find_map(|part| {
            let image = &part["attachment"];
            let id = image["attachmentId"].as_str()?;
            (id.strip_prefix("sha256:") == digest)
                .then(|| image["name"].as_str())
                .flatten()
        });
        if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
            attachment.name = name.chars().filter(|c| !c.is_control()).take(160).collect();
        }
    }
}

fn resolve_dsh_attachment_parts(paths: &DshPaths, content: &Value) -> Value {
    let Some(arr) = content.as_array() else {
        return content.clone();
    };
    let mut out = Vec::new();
    for part in arr {
        let ptype = part["type"].as_str().unwrap_or("");
        if ptype == "image" || ptype == "attachment" || ptype == "file" {
            let older = || {
                part["path"]
                    .as_str()
                    .map(PathBuf::from)
                    .or_else(|| {
                        let hash = part["sha256"].as_str().filter(|hash| {
                            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                        })?;
                        let request = paths
                            .home
                            .join("cache/attachments/request-images")
                            .join(&hash[..2])
                            .join(hash);
                        Some(if request.is_file() {
                            request
                        } else {
                            paths.home.join("attachments").join(hash)
                        })
                    })
                    .filter(|path| path.is_file())
            };
            if let Some(resolved) = stored_image(paths, part).or_else(older) {
                let pstr = resolved.to_string_lossy().into_owned();
                out.push(json!({"type": "text", "text": format!("<image path=\"{pstr}\">")}));
                out.push(json!({
                    "type": "image",
                    "url": pstr,
                    "mimeType": part["mimeType"].as_str().unwrap_or("image/png")
                }));
                out.push(json!({"type": "text", "text": "</image>"}));
                continue;
            }
        }
        out.push(part.clone());
    }
    Value::Array(out)
}

pub fn load_all_events(
    paths: &DshPaths,
    id: &str,
) -> Result<std::sync::Arc<Vec<ProviderHistoryEvent>>> {
    let session = find_root_session(paths, id)?;
    Ok(cached_events(paths, &session)?.events.clone())
}

fn cached_events(
    paths: &DshPaths,
    session: &DiscoveredSession,
) -> Result<std::sync::Arc<ProviderHistorySnapshot>> {
    crate::provider_sessions::HISTORY_CACHE.read(
        &session.log_path,
        crate::provider_sessions::history_weight,
        || parse_events(paths, session).map(ProviderHistorySnapshot::new),
    )
}

fn parse_events(
    paths: &DshPaths,
    session: &DiscoveredSession,
) -> Result<Vec<ProviderHistoryEvent>> {
    let mut events: Vec<ProviderHistoryEvent> = Vec::new();
    let mut open_tool_indices: Vec<usize> = Vec::new();
    let mut open_tool_by_id: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut turn_assistant_indices: Vec<(usize, u64)> = Vec::new();
    let mut line_index = 0usize;
    let mut current_turn: Option<String> = None;

    let demote_turn_assistants =
        |events: &mut [ProviderHistoryEvent], indices: &mut Vec<(usize, u64)>| {
            for (prev_idx, prev_seq) in indices.drain(..) {
                if let Some(ev) = events.get_mut(prev_idx) {
                    ev.kind = "thinking".into();
                    ev.id = format!("seq-{prev_seq}-commentary");
                }
            }
        };

    decode_log_lines(&session.log_path, session.compressed, |line| {
        if line_index == 0 {
            line_index += 1;
            return Ok(());
        }
        let idx = line_index;
        line_index += 1;
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            return Ok(());
        };
        let seq = row["seq"].as_u64().unwrap_or(idx as u64);
        let timestamp = value_timestamp_rfc3339(&row["time"]);
        let kind = row["type"].as_str().unwrap_or("");
        let data = &row["data"];
        if let Some(t) = data["turn"].as_u64() {
            let next_turn = format!("turn-{t}");
            if current_turn.as_deref() != Some(next_turn.as_str()) {
                turn_assistant_indices.clear();
                current_turn = Some(next_turn);
            }
        }

        match kind {
            "turn/start" => {
                turn_assistant_indices.clear();
                if let Some(t) = data["turn"].as_u64() {
                    current_turn = Some(format!("turn-{t}"));
                }
            }
            // A fork inside a turn: the results DSH adds for its open calls
            // and the end of that turn follow the marker.
            "session/end-seed" if data["inherited"] == true => {
                turn_assistant_indices.clear();
            }
            "turn/end" | "session/end-seed" => {
                turn_assistant_indices.clear();
                let reason = data["reason"]["kind"].as_str().unwrap_or("completed");
                let settled = if kind == "session/end-seed" || reason == "completed" {
                    "completed"
                } else {
                    "failed"
                };
                open_tool_by_id.clear();
                for call_idx in open_tool_indices.drain(..) {
                    if let Some(ev) = events.get_mut(call_idx) {
                        if ev.status.as_deref() == Some("running") {
                            ev.status = Some(settled.into());
                        }
                    }
                }
            }
            "user/message" => {
                let source_kind = data["source"]["kind"].as_str().unwrap_or("user");
                if !matches!(source_kind, "user" | "user-question-reply") {
                    return Ok(());
                }
                let event_id = format!("seq-{seq}-user");
                let normalized_content = resolve_dsh_attachment_parts(paths, &data["content"]);
                let mut user_msg =
                    crate::user_message::parse_user_message(&event_id, &normalized_content);
                name_stored_images(&mut user_msg, &data["content"]);
                if user_msg.text.trim().is_empty() && user_msg.attachments.is_empty() {
                    return Ok(());
                }
                turn_assistant_indices.clear();
                let mut ev = make_dsh_event(
                    event_id,
                    timestamp,
                    "user_message",
                    "user",
                    Some(user_msg.text.clone()),
                    current_turn.clone(),
                    "completed",
                );
                ev.user_message = Some(user_msg);
                events.push(ev);
            }
            "assistant/message" => {
                let msg = &data["message"];
                let reasoning = msg["reasoning_content"]
                    .as_str()
                    .or_else(|| msg["reasoningContent"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                if reasoning.is_some() {
                    demote_turn_assistants(&mut events, &mut turn_assistant_indices);
                }
                if let Some(reasoning) = reasoning {
                    events.push(make_dsh_event(
                        format!("seq-{seq}-thinking"),
                        timestamp.clone(),
                        "thinking",
                        "assistant",
                        Some(reasoning),
                        current_turn.clone(),
                        "completed",
                    ));
                }
                if let Some(blocks) = msg["content"].as_array() {
                    let mut text_parts = Vec::new();
                    for (bi, block) in blocks.iter().enumerate() {
                        match block["type"].as_str().unwrap_or("") {
                            "thinking" | "reasoning" => {
                                if let Some(t) = block["thinking"]
                                    .as_str()
                                    .or_else(|| block["text"].as_str())
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    demote_turn_assistants(
                                        &mut events,
                                        &mut turn_assistant_indices,
                                    );
                                    events.push(make_dsh_event(
                                        format!("seq-{seq}-thinking-{bi}"),
                                        timestamp.clone(),
                                        "thinking",
                                        "assistant",
                                        Some(t.to_owned()),
                                        current_turn.clone(),
                                        "completed",
                                    ));
                                }
                            }
                            "text" => {
                                if let Some(t) = block["text"].as_str().filter(|s| !s.is_empty()) {
                                    text_parts.push(t);
                                }
                            }
                            _ => {}
                        }
                    }
                    let joined = text_parts.join("\n");
                    if !joined.trim().is_empty() {
                        demote_turn_assistants(&mut events, &mut turn_assistant_indices);
                        let event_idx = events.len();
                        events.push(make_dsh_event(
                            format!("seq-{seq}-assistant"),
                            timestamp,
                            "assistant_message",
                            "assistant",
                            Some(joined),
                            current_turn.clone(),
                            "completed",
                        ));
                        turn_assistant_indices.push((event_idx, seq));
                    }
                } else if let Some(text) = msg["content"].as_str().filter(|s| !s.trim().is_empty())
                {
                    demote_turn_assistants(&mut events, &mut turn_assistant_indices);
                    let event_idx = events.len();
                    events.push(make_dsh_event(
                        format!("seq-{seq}-assistant"),
                        timestamp,
                        "assistant_message",
                        "assistant",
                        Some(text.to_owned()),
                        current_turn.clone(),
                        "completed",
                    ));
                    turn_assistant_indices.push((event_idx, seq));
                }
            }
            "tool/call" => {
                demote_turn_assistants(&mut events, &mut turn_assistant_indices);
                let name = data["name"].as_str().unwrap_or("tool");
                let call_id = data["callId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let args = if let Some(s) = data["arguments"].as_str() {
                    s.to_owned()
                } else if !data["arguments"].is_null() {
                    format!("{:#}", data["arguments"])
                } else {
                    String::new()
                };
                let call_idx = events.len();
                open_tool_indices.push(call_idx);
                if let Some(ref cid) = call_id {
                    open_tool_by_id.insert(cid.clone(), call_idx);
                }
                let mut ev = make_dsh_event(
                    format!("seq-{seq}-toolcall"),
                    timestamp,
                    "tool_call",
                    name,
                    Some(name.to_owned()),
                    current_turn.clone(),
                    "running",
                );
                ev.call_id = call_id;
                ev.detail = (!args.trim().is_empty()).then_some(args);
                events.push(ev);
            }
            "tool/result" => {
                let call_id = data["callId"]
                    .as_str()
                    .or_else(|| data["message"]["toolCallId"].as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let name = data["name"]
                    .as_str()
                    .or_else(|| data["message"]["name"].as_str())
                    .unwrap_or("tool");
                let output = extract_content_plain_text(&data["message"]["content"]);
                let is_error = data["isError"].as_bool() == Some(true)
                    || data["message"]["isError"].as_bool() == Some(true)
                    || data.get("error").is_some_and(|e| !e.is_null());
                let status_str = if is_error { "failed" } else { "completed" };
                if let Some(ref cid) = call_id {
                    if let Some(call_idx) = open_tool_by_id.remove(cid) {
                        if let Some(ev) = events.get_mut(call_idx) {
                            ev.status = Some(status_str.into());
                        }
                    }
                }
                let result_text = if !output.trim().is_empty() {
                    Some(output)
                } else {
                    data["error"]["message"].as_str().map(str::to_owned)
                };
                let mut ev = make_dsh_event(
                    format!("seq-{seq}-toolresult"),
                    timestamp,
                    "tool_result",
                    name,
                    Some(name.to_owned()),
                    current_turn.clone(),
                    status_str,
                );
                ev.call_id = call_id;
                ev.result = result_text;
                events.push(ev);
            }
            "command/run" => {
                if let Some(cmd) = data["command"]
                    .as_str()
                    .or_else(|| data["name"].as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    events.push(make_dsh_event(
                        format!("seq-{seq}-command"),
                        timestamp,
                        "system",
                        "command",
                        Some(format!("/{cmd}")),
                        current_turn.clone(),
                        "completed",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(events)
}

fn make_dsh_event(
    id: String,
    timestamp: Option<String>,
    kind: &str,
    role: &str,
    text: Option<String>,
    turn_id: Option<String>,
    status: &str,
) -> ProviderHistoryEvent {
    ProviderHistoryEvent {
        id,
        timestamp,
        kind: kind.into(),
        role: Some(role.into()),
        text,
        call_id: None,
        turn_id,
        status: Some(status.into()),
        detail: None,
        result: None,
        user_message: None,
        subagent: None,
    }
}

pub fn session_detail(
    paths: &DshPaths,
    request: &ProviderDetailRequest,
) -> Result<ProviderSessionDetail> {
    ensure!(
        request.agent_id.is_none(),
        "DeepSeek Harness 暂不支持子智能体详情读取"
    );
    let session = find_root_session(paths, &request.session_key)?;
    let summary = summary_with_storage(paths, &session, &archived(paths));
    let events = cached_events(paths, &session)?;
    paginate_provider_detail(summary, &events, request)
}

pub fn read_attachment(
    paths: &DshPaths,
    request: &crate::user_message::SessionAttachmentRequest,
) -> Result<crate::user_message::SessionAttachmentResponse> {
    let session = find_root_session(paths, &request.session_key)?;
    let summary = build_summary(paths, &session, &archived(paths));
    cached_events(paths, &session)?.read_attachment(&summary.cwd, request)
}

/// Exact `@deepseek-ai/dsh-session-title` normalization:
/// strips ANSI escape sequences, C0/C1 controls, zero-width/bidi controls,
/// collapses whitespace runs to single ASCII space, and truncates to 80 UTF-8 bytes.
pub fn normalize_dsh_title(raw: &str) -> Result<String> {
    let mut stripped = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\x1b' {
            i += 1;
            if i < chars.len() && chars[i] == '[' {
                i += 1;
                while i < chars.len() && !('@'..='~').contains(&chars[i]) {
                    i += 1;
                }
                i += 1;
                continue;
            } else if i < chars.len() && chars[i] == ']' {
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\x07' {
                        i += 1;
                        break;
                    }
                    if chars[i] == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            continue;
        }
        let code = ch as u32;
        let is_zero_width_or_bidi = matches!(
            code,
            0x200B
                | 0x200E
                | 0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x2064
                | 0x2066..=0x206F
                | 0xFEFF
        );
        if is_zero_width_or_bidi {
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            stripped.push(' ');
        } else if !ch.is_control() {
            stripped.push(ch);
        }
        i += 1;
    }

    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut utf8_len = 0usize;
    let mut truncated = String::with_capacity(collapsed.len().min(MAX_DSH_TITLE_BYTES));
    for ch in collapsed.chars() {
        let clen = ch.len_utf8();
        if utf8_len + clen > MAX_DSH_TITLE_BYTES {
            break;
        }
        utf8_len += clen;
        truncated.push(ch);
    }
    let final_title = truncated.trim().to_owned();
    ensure!(!final_title.is_empty(), "会话名称不能为空");
    Ok(final_title)
}

pub fn rename_session(
    paths: &DshPaths,
    id: &str,
    raw_title: &str,
) -> Result<ProviderSessionSummary> {
    let title = normalize_dsh_title(raw_title)?;
    let session = find_root_session(paths, id)?;
    ensure!(
        session.version == 4,
        "旧版 DSH 会话格式（v1-v3）为只读，不支持改名"
    );
    // A layout or index this version does not know is refused before the log
    // changes; nothing after the append can fail on it any more.
    let archive = archived_for_change(paths)?;
    let Some(_lease) = try_acquire_session_lease(&session.dir)? else {
        bail!("该会话正在 DeepSeek Harness 中打开，请先关闭或切换会话后再改名");
    };

    // Re-read log under exclusive lease to obtain exact next monotonic seq
    let before_stamp = crate::file_stamp::FileStamp::read_regular_nofollow(
        &session.log_path,
        "DSH 会话日志必须是普通文件",
    )?;
    let mut expected_next_seq = 0u64;
    let mut saw_header = false;
    let needs_newline =
        decode_log_lines_checked(&session.log_path, session.compressed, true, |line| {
            let row: Value =
                serde_json::from_slice(line).context("DSH 会话日志记录损坏，已拒绝改名")?;
            if !saw_header {
                ensure!(
                    row["type"] == "session"
                        && row["version"] == 4
                        && row["id"].as_str() == Some(id),
                    "DSH 会话头校验失败"
                );
                saw_header = true;
                return Ok(());
            }
            let seq = row["seq"].as_u64().context("DSH 事件缺少序号")?;
            ensure!(seq == expected_next_seq, "DSH 事件序号不连续，已拒绝改名");
            expected_next_seq = seq.checked_add(1).context("DSH 事件序号溢出")?;
            Ok(())
        })?;
    ensure!(saw_header, "DSH 会话日志缺少头部记录");

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    // Strict invariant in @deepseek-ai/dsh-session-title:
    // (messageSeqs.length === 0) === (source.kind === "user")
    let event = json!({
        "type": "session/title",
        "seq": expected_next_seq,
        "time": now_ms,
        "data": {
            "title": title,
            "messageSeqs": [],
            "source": { "kind": "user" }
        }
    });
    let mut event_line = Vec::new();
    if needs_newline {
        event_line.push(b'\n');
    }
    serde_json::to_writer(&mut event_line, &event)?;
    event_line.push(b'\n');

    let payload_to_append = if session.compressed {
        let mut frame = Vec::new();
        let mut encoder = zstd::stream::write::Encoder::new(&mut frame, 3)?;
        encoder.include_checksum(true)?;
        encoder.write_all(&event_line)?;
        encoder.finish()?;
        frame
    } else {
        event_line
    };

    let mut open_opts = OpenOptions::new();
    open_opts.append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut log_file = open_opts
        .open(&session.log_path)
        .context("无法写入 DSH 会话日志")?;
    let opened_meta = log_file.metadata().context("无法核验 DSH 会话日志状态")?;
    ensure!(
        opened_meta.is_file()
            && crate::file_stamp::FileStamp::from_metadata(&opened_meta) == before_stamp,
        "DSH 会话日志已变化，请刷新后重试"
    );
    log_file.write_all(&payload_to_append)?;
    log_file.sync_all()?;
    drop(log_file);

    // Invalidate cold projection cache so both AgentHub and DSH fold the new title event
    let mut cache_outcome = Outcome::default();
    let _ = remove_cache(paths, id, &mut cache_outcome);

    Ok(summary_with_storage(paths, &session, &archive))
}

fn ensure_registered_in_workspace(value: &mut Value, id: &str, cwd: &str) {
    let default_ws = value
        .pointer("/global/defaultWorkspaceId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let Some(workspaces) = value
        .pointer_mut("/tables/workspaces")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let already_present = workspaces.values().any(|ws| {
        ws["sessionIds"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(id)))
    });
    if already_present {
        return;
    }
    let matching_key = workspaces
        .iter()
        .find(|(_, ws)| !cwd.is_empty() && ws["path"].as_str() == Some(cwd))
        .map(|(k, _)| k.clone())
        .or_else(|| default_ws.filter(|k| workspaces.contains_key(k)))
        .or_else(|| workspaces.keys().next().cloned());

    if let Some(ws_key) = matching_key {
        if let Some(arr) = workspaces
            .get_mut(&ws_key)
            .and_then(|ws| ws.get_mut("sessionIds"))
            .and_then(Value::as_array_mut)
        {
            arr.push(Value::String(id.to_owned()));
        }
    } else {
        let ws_id = "workspace-default".to_owned();
        let now = jiff::Timestamp::now().to_string();
        workspaces.insert(
            ws_id.clone(),
            json!({
                "path": if cwd.is_empty() { "/" } else { cwd },
                "title": Path::new(cwd).file_name().and_then(|s| s.to_str()).unwrap_or("Workspace"),
                "sessionIds": [id],
                "createdAt": now,
                "updatedAt": now
            }),
        );
        if let Some(arr) = value
            .pointer_mut("/global/workspaceIds")
            .and_then(Value::as_array_mut)
        {
            if !arr.iter().any(|v| v.as_str() == Some(&ws_id)) {
                arr.push(Value::String(ws_id));
            }
        }
    }
}

pub fn set_archived(paths: &DshPaths, id: &str, archived: bool) -> Result<ProviderSessionSummary> {
    set_archived_checked(paths, id, archived, || check_host_dsh_stopped_for(paths))
}

pub fn set_archived_checked(
    paths: &DshPaths,
    id: &str,
    archived: bool,
    check_stopped: impl Fn() -> Result<()>,
) -> Result<ProviderSessionSummary> {
    let root = find_root_session(paths, id)?;
    let check = || {
        check_stopped()?;
        ensure!(
            !probe_session_locked_readonly(&root.dir).context("无法校验 DSH 会话锁状态")?,
            "该会话正在 DeepSeek Harness 中打开，请先退出后再归档或恢复"
        );
        Ok(())
    };
    check()?;
    let cwd = root.header["cwd"].as_str().unwrap_or("");
    let index = registry(paths)?;
    let mut ids = index
        .as_ref()
        .map(|index| index.archived.clone())
        .unwrap_or_default();
    if let Some(index) = index {
        let mut value = index.value.clone();
        if archived {
            // Since version 3 the archive is a list of its own: DSH archives
            // a session without a workspace as it is.
            if value["unit"]["version"] == 2 {
                ensure_registered_in_workspace(&mut value, id, cwd);
            }
            if ids.insert(id.to_owned()) {
                let list = &mut value["global"]["archivedSessionIds"];
                match list.as_array_mut() {
                    Some(list) => list.push(json!(id)),
                    None => *list = json!([id]),
                }
            }
            // Native @deepseek-ai/dsh-workspace rule: archiving unpins in the same write
            if let Some(pins) = value
                .pointer_mut("/global/pinnedSessionIds")
                .and_then(Value::as_array_mut)
            {
                pins.retain(|v| v.as_str() != Some(id));
            }
        } else if let Some(arr) = value
            .pointer_mut("/global/archivedSessionIds")
            .and_then(Value::as_array_mut)
        {
            arr.retain(|v| v.as_str() != Some(id));
            ids.remove(id);
        }
        save_registry(&index, &value, &check)?;
    } else if archived {
        let storages = paths.home.join("storages");
        fs::create_dir_all(&storages)?;
        let ws_path = storages.join("workspace.json");
        let now = jiff::Timestamp::now().to_string();
        let initial = json!({
            "unit": { "name": "workspace", "version": 2 },
            "global": {
                "initialized": true,
                "workspaceIds": ["workspace-default"],
                "defaultWorkspaceId": "workspace-default",
                "archivedSessionIds": [id],
                "pinnedSessionIds": []
            },
            "tables": {
                "workspaces": {
                    "workspace-default": {
                        "path": if cwd.is_empty() { "/" } else { cwd },
                        "title": "Workspace",
                        "sessionIds": [id],
                        "createdAt": now,
                        "updatedAt": now
                    }
                }
            }
        });
        crate::session_delete::atomic_replace_file(
            &ws_path,
            "agenthub-index",
            None,
            None,
            |file| {
                serde_json::to_writer(&mut *file, &initial)?;
                file.write_all(b"\n")?;
                Ok(())
            },
            || {
                check()?;
                ensure!(registry(paths)?.is_none(), "DSH 归档索引正在变化，请重试");
                Ok(())
            },
        )?;
        ids.insert(id.to_owned());
    }
    let archive = Archived { ids, warning: None };
    Ok(summary_with_storage(paths, &root, &archive))
}

/// The subagents and side conversations below a session, at any depth.
fn find_descendants(all: &[DiscoveredSession], root_id: &str) -> Vec<String> {
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in all {
        if let Some(parent) = s.parent() {
            children
                .entry(parent.to_owned())
                .or_default()
                .push(s.id.clone());
        }
    }
    let mut out = BTreeSet::new();
    let mut stack = vec![root_id.to_owned()];
    while let Some(curr) = stack.pop() {
        if let Some(kids) = children.get(&curr) {
            for kid in kids {
                if kid != root_id && out.insert(kid.clone()) {
                    stack.push(kid.clone());
                }
            }
        }
    }
    out.into_iter().collect()
}

/// A deletion takes the copies of an ID in every project, so all of them have
/// to be the same session.
fn ensure_one_owner(all: &[DiscoveredSession], ids: &[String]) -> Result<()> {
    for id in ids {
        let mut copies = all.iter().filter(|s| &s.id == id);
        let first = copies.next().map(|s| &s.origin);
        ensure!(
            copies.all(|s| Some(&s.origin) == first),
            "DSH 同一身份的父子关系冲突，拒绝删除"
        );
    }
    Ok(())
}

fn collect_owned_paths_for_ids(
    paths: &DshPaths,
    all: &[DiscoveredSession],
    ids: &[String],
) -> Vec<PathBuf> {
    let id_set: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    let mut target_paths = Vec::new();
    for s in all {
        if id_set.contains(s.id.as_str()) && session_delete::within(&paths.home, &s.dir) {
            target_paths.push(s.dir.clone());
        }
    }
    let proj_dir = paths.home.join("storages/session_projcache/sessions");
    for id in ids {
        let p = proj_dir.join(format!("{id}.json"));
        if p.exists() && session_delete::within(&paths.home, &p) {
            target_paths.push(p);
        }
    }
    target_paths
}

fn record_remaining_dsh_residuals(
    paths: &DshPaths,
    all: &[DiscoveredSession],
    remaining_ids: &[String],
    outcome: &mut Outcome,
) {
    for path in collect_owned_paths_for_ids(paths, all, remaining_ids) {
        if path.exists() {
            outcome.residuals.push(path.display().to_string());
        }
    }
}

pub fn preview_batch(
    paths: &DshPaths,
    keys: &[String],
    operation: SessionOperation,
    include_descendants: bool,
) -> Vec<Result<SessionBatchItem>> {
    preview_batch_checked(paths, keys, operation, include_descendants, || {
        check_host_dsh_stopped_for(paths)
    })
}

fn preview_batch_checked(
    paths: &DshPaths,
    keys: &[String],
    operation: SessionOperation,
    include_descendants: bool,
    check_stopped: impl Fn() -> Result<()>,
) -> Vec<Result<SessionBatchItem>> {
    let context = (|| -> Result<_> {
        check_stopped()?;
        let archive = archived_for_change(paths)?;
        // Only a deletion has to know every other session.
        let all = (operation == SessionOperation::Delete)
            .then(|| discover_all_sessions(paths))
            .transpose()?;
        Ok((archive, all))
    })();
    keys.iter()
        .map(|key| {
            let (archive, all) = context
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            valid_id(key)?;
            let Some(all) = all else {
                let root = find_root_session(paths, key)?;
                let all = std::slice::from_ref(&root);
                return preview_from_sessions(paths, &root, archive, all, operation, false);
            };
            let root = all
                .iter()
                .find(|session| session.id == *key && !session.is_child())
                .with_context(|| format!("未找到 DeepSeek Harness 会话：{key}"))?;
            preview_from_sessions(paths, root, archive, all, operation, include_descendants)
        })
        .collect()
}

fn preview_from_sessions(
    paths: &DshPaths,
    root: &DiscoveredSession,
    archive: &Archived,
    all: &[DiscoveredSession],
    operation: SessionOperation,
    include_descendants: bool,
) -> Result<SessionBatchItem> {
    if operation == SessionOperation::Delete {
        let root_locked =
            probe_session_locked_readonly(&root.dir).context("无法校验 DSH 会话锁状态")?;
        ensure!(
            !root_locked,
            "该会话正在 DeepSeek Harness 中运行，请先退出后再删除"
        );
        for dup in all.iter().filter(|s| s.id == root.id && s.dir != root.dir) {
            let locked =
                probe_session_locked_readonly(&dup.dir).context("无法校验 DSH 会话锁状态")?;
            ensure!(
                !locked,
                "该会话正在 DeepSeek Harness 中运行，请先退出后再删除"
            );
        }
    }
    let summary = build_summary(paths, root, archive);
    if operation == SessionOperation::Delete && !summary.can_delete {
        bail!(
            "{}",
            summary
                .delete_block_reason
                .as_deref()
                .unwrap_or("该会话正在运行，无法删除")
        );
    }
    let all_descendants = if operation == SessionOperation::Delete {
        find_descendants(all, &summary.id)
    } else {
        Vec::new()
    };
    if operation == SessionOperation::Delete {
        for child_id in &all_descendants {
            for child in all.iter().filter(|s| &s.id == child_id) {
                let locked = probe_session_locked_readonly(&child.dir)
                    .context("无法校验 DSH 子会话锁状态")?;
                ensure!(
                    !locked,
                    "子会话正在 DeepSeek Harness 中运行，请先退出后再删除"
                );
            }
        }
    }
    let descendants = if operation == SessionOperation::Delete && include_descendants {
        all_descendants
    } else {
        Vec::new()
    };
    let mut all_ids = vec![summary.id.clone()];
    all_ids.extend(descendants.iter().cloned());
    if operation == SessionOperation::Delete {
        ensure_one_owner(all, &all_ids)?;
    }
    let target_paths = collect_owned_paths_for_ids(paths, all, &all_ids);
    let (_, bytes) = session_delete::size(&target_paths);
    let stamp = file_stamp(&summary.path).ok();
    let fingerprint = hex::encode(Sha256::digest(format!(
        "dsh:{}:{}:{}:{}",
        summary.id,
        summary.archived,
        bytes,
        stamp.map_or(0, |s| s.len)
    )));
    Ok(SessionBatchItem {
        session_key: summary.session_key,
        id: summary.id,
        title: summary.title,
        paths: target_paths,
        bytes,
        allowed: true,
        reason: None,
        fingerprint: Some(fingerprint),
        descendants,
        warnings: Vec::new(),
    })
}

/// Executes the items of one confirmed batch. They share a session list at
/// most a second old instead of reading every session header per item. The
/// check that DSH is stopped, locks, ownership and results stay with each item.
pub struct Batch<'a> {
    paths: &'a DshPaths,
    check_stopped: Box<dyn Fn() -> Result<()> + 'a>,
    sessions: Option<(Vec<DiscoveredSession>, std::time::Instant)>,
}

impl<'a> Batch<'a> {
    pub fn new(paths: &'a DshPaths) -> Self {
        Self::with_check(paths, || check_host_dsh_stopped_for(paths))
    }

    fn with_check(paths: &'a DshPaths, check_stopped: impl Fn() -> Result<()> + 'a) -> Self {
        Self {
            paths,
            check_stopped: Box::new(check_stopped),
            sessions: None,
        }
    }

    pub fn execute(
        &mut self,
        key: &str,
        operation: SessionOperation,
        descendants: &[String],
        include_descendants: bool,
    ) -> Result<SessionBatchItemResult> {
        valid_id(key)?;
        if operation == SessionOperation::Delete {
            return self.delete(key, descendants, include_descendants);
        }
        let archive = operation == SessionOperation::Archive;
        set_archived_checked(self.paths, key, archive, &self.check_stopped)?;
        Ok(SessionBatchItemResult {
            session_key: key.to_owned(),
            status: "succeeded".into(),
            message: None,
            deleted_ids: Vec::new(),
            residuals: Vec::new(),
        })
    }

    fn delete(
        &mut self,
        key: &str,
        descendants: &[String],
        include_descendants: bool,
    ) -> Result<SessionBatchItemResult> {
        let paths = self.paths;
        (self.check_stopped)()?;
        let index = registry(paths)?;
        // A session the shared list does not know yet gets one fresh look.
        let known = self.sessions.as_ref().is_some_and(|(all, at)| {
            at.elapsed() < SESSION_LIST_TTL && all.iter().any(|session| session.id == key)
        });
        if !known {
            self.sessions = None;
        }
        let (all, _) = match &mut self.sessions {
            Some(shared) => shared,
            none => none.insert((discover_all_sessions(paths)?, std::time::Instant::now())),
        };
        all.iter()
            .find(|s| s.id == key && !s.is_child())
            .with_context(|| format!("未找到 DeepSeek Harness 会话：{key}"))?;
        let verified_descendants = find_descendants(all, key);
        let verified_set: BTreeSet<&str> =
            verified_descendants.iter().map(String::as_str).collect();
        for child in descendants {
            valid_id(child)?;
            ensure!(
                include_descendants && verified_set.contains(child.as_str()),
                "子会话 {child} 不属于当前主会话，拒绝删除"
            );
        }
        let mut ordered_ids = descendants.to_vec();
        leaf_first(&mut ordered_ids, |id| {
            all.iter()
                .find(|s| s.id == id)
                .and_then(DiscoveredSession::parent)
        });
        ordered_ids.dedup();
        ordered_ids.push(key.to_owned());
        ensure_one_owner(all, &ordered_ids)?;

        let mut leases = Vec::new();
        for id in &ordered_ids {
            for s in all.iter().filter(|s| &s.id == id) {
                let Some(lease) = try_acquire_session_lease(&s.dir)? else {
                    bail!("会话或子会话正在 DeepSeek Harness 中运行，请先退出后再删除");
                };
                leases.push(lease);
                // The list may predate the lock: what goes now still has to be
                // the session that was judged, under the same parent.
                let current = discover_session(s.dir.clone(), s.project_key.clone(), id)?;
                ensure!(
                    current.is_some_and(|now| now.origin == s.origin),
                    "DSH 会话已变化，请重新预览后再删除"
                );
            }
        }

        let mut outcome = Outcome::default();
        let mut deleted_ids = Vec::new();
        let mut parent_project_dirs = BTreeSet::new();
        for (idx, id) in ordered_ids.iter().enumerate() {
            let directories = all.iter().filter(|s| &s.id == id).map(|s| s.dir.as_path());
            parent_project_dirs.extend(
                directories
                    .clone()
                    .filter_map(Path::parent)
                    .map(Path::to_path_buf),
            );
            if !remove_session(paths, id, directories, &mut outcome) {
                record_remaining_dsh_residuals(paths, all, &ordered_ids[idx..], &mut outcome);
                break;
            }
            deleted_ids.push(id.clone());
        }
        drop(leases);

        for pdir in parent_project_dirs {
            if pdir.is_dir()
                && fs::read_dir(&pdir)
                    .ok()
                    .is_some_and(|mut it| it.next().is_none())
            {
                let _ = fs::remove_dir(&pdir);
            }
        }

        if !deleted_ids.is_empty() {
            if let Some(reg) = index {
                let deleted_set: BTreeSet<String> = deleted_ids.iter().cloned().collect();
                let mut value = reg.value.clone();
                remove_references(&mut value, &deleted_set);
                if let Err(err) = save_registry(&reg, &value, &self.check_stopped) {
                    outcome.residuals.push(format!("工作区索引：{err}"));
                }
            }
        }
        outcome.finish();
        all.retain(|session| !deleted_ids.contains(&session.id));
        Ok(SessionBatchItemResult {
            session_key: key.to_owned(),
            status: if outcome.residuals.is_empty() {
                "succeeded"
            } else {
                "failed"
            }
            .into(),
            message: (!outcome.residuals.is_empty())
                .then(|| "部分 DSH 会话未完成删除，已停止后续删除".into()),
            deleted_ids,
            residuals: outcome.residuals,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview_batch_item_checked(
        paths: &DshPaths,
        key: &str,
        operation: SessionOperation,
        include_descendants: bool,
        check_stopped: impl Fn() -> Result<()>,
    ) -> Result<SessionBatchItem> {
        let keys = [key.to_owned()];
        preview_batch_checked(paths, &keys, operation, include_descendants, check_stopped).remove(0)
    }

    fn execute_batch_item_checked(
        paths: &DshPaths,
        key: &str,
        operation: SessionOperation,
        descendants: &[String],
        include_descendants: bool,
        check_stopped: impl Fn() -> Result<()>,
    ) -> Result<SessionBatchItemResult> {
        Batch::with_check(paths, check_stopped).execute(
            key,
            operation,
            descendants,
            include_descendants,
        )
    }

    #[test]
    fn delete_batch_judges_items_on_their_own_and_keeps_child_locks() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-batch-{}", uuid::Uuid::new_v4()));
        let paths = DshPaths { home: home.clone() };
        for (id, parent) in [("root", None), ("child", Some("root")), ("other", None)] {
            let dir = home.join("sessions/project").join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("session.v4.jsonl"),format!("{}\n",json!({"type":"session","version":4,"id":id,"origin":if parent.is_some(){"subagent"}else{"user"},"parentSession":parent,"cwd":"/workspace/fixture"}))).unwrap();
        }
        let keys = vec!["root".into(), "other".into(), "missing".into()];
        let preview = || preview_batch(&paths, &keys, SessionOperation::Delete, true);
        let results = preview();
        assert_eq!(results[0].as_ref().unwrap().descendants, vec!["child"]);
        assert!(results[1].is_ok() && results[2].is_err());
        let root = find_root_session(&paths, "root").unwrap();
        assert!(!probe_session_locked_readonly(&root.dir).unwrap());
        let lock = try_acquire_session_lease(&home.join("sessions/project/child"))
            .unwrap()
            .unwrap();
        let locked = preview();
        assert!(locked[0].is_err());
        assert!(locked[1].is_ok());

        // One batch: an item that fails leaves the others alone, and a
        // session created meanwhile is found as well.
        let running = std::cell::Cell::new(false);
        let mut batch = Batch::with_check(&paths, || {
            ensure!(!running.get(), "running");
            Ok(())
        });
        let mut delete = |key: &str, children: &[String]| {
            batch.execute(key, SessionOperation::Delete, children, true)
        };
        let children = ["child".to_owned()];
        assert!(delete("root", &children).is_err());
        assert_eq!(delete("other", &[]).unwrap().deleted_ids, ["other"]);
        drop(lock);
        let late = home.join("sessions/project/late");
        fs::create_dir_all(&late).unwrap();
        fs::write(
            late.join("session.v4.jsonl"),
            "{\"type\":\"session\",\"version\":4,\"id\":\"late\"}\n",
        )
        .unwrap();
        assert_eq!(delete("late", &[]).unwrap().deleted_ids, ["late"]);
        // DSH started again, or the child moved to another parent, since the
        // previous item.
        running.set(true);
        assert!(delete("root", &children).is_err());
        running.set(false);
        let log = home.join("sessions/project/child/session.v4.jsonl");
        let header = fs::read_to_string(&log).unwrap();
        fs::write(&log, header.replace("\"root\"", "\"elsewhere\"")).unwrap();
        assert!(delete("root", &children).is_err());
        assert!(log.exists() && home.join("sessions/project/root").exists());
        fs::write(&log, header).unwrap();
        assert_eq!(
            delete("root", &children).unwrap().deleted_ids,
            ["child", "root"]
        );
        assert!(delete("root", &children).is_err(), "already deleted");
        drop(batch);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_log_too_long_to_read_keeps_the_title_of_its_projection() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-outline-{}", uuid::Uuid::new_v4()));
        let paths = DshPaths { home: home.clone() };
        let dir = home.join("sessions/fixture/session-outline");
        let cache = home.join("storages/session_projcache/sessions/session-outline.json");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        let log = dir.join("session.v4.jsonl");
        let rows = [
            json!({"type":"session","version":4,"id":"session-outline","createdAt":1,"cwd":"/fixture"}),
            json!({"type":"session/title","data":{"title":"From the log"}}),
            json!({"type":"user/message","data":{"content":[{"type":"text","text":"Prompt"}]}}),
        ];
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&log, text).unwrap();
        let turns = json!([{"prompt":"First prompt"},{"prompt":"Last prompt"}]);
        let write_cache = |outline: &Value| {
            fs::write(&cache, json!({"version":7,"record":{"identity":{"createdAt":1},"rows":{"title":{"val":"From the projection"},"turnOutline":{"val":outline}}}}).to_string()).unwrap()
        };
        write_cache(&turns);
        let summary = || session_summary(&paths, "session-outline").unwrap();
        let read = summary();
        assert_eq!(
            (read.title.as_str(), read.message_count),
            ("From the log", 1)
        );

        let file = OpenOptions::new().write(true).open(&log).unwrap();
        file.set_len(LOG_FILE_LIMIT + 1).unwrap();
        for outline in [turns.clone(), json!({"turns":turns,"draft":""})] {
            write_cache(&outline);
            File::open(&cache)
                .unwrap()
                .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(1))
                .unwrap();
            let projected = summary();
            assert_eq!(projected.title, "From the projection");
            assert_eq!(projected.last_message.as_deref(), Some("Last prompt"));
            assert_eq!(projected.message_count, 4);
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn locator_handles_plain_compressed_and_excludes_subagents_and_unsafe_paths() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-locate-{}", uuid::Uuid::new_v4()));
        let paths = DshPaths { home: home.clone() };
        for (id, compressed, subagent) in [
            ("plain", false, false),
            ("compressed", true, false),
            ("child", false, true),
        ] {
            let dir = home.join("sessions/project").join(id);
            fs::create_dir_all(&dir).unwrap();
            let header = json!({"type":"session","version":4,"id":id,"cwd":"/workspace/fixture","origin":if subagent {"subagent"} else {"user"}});
            if compressed {
                write_zstd_frames(&dir.join("session.v4.jsonl.zstd"), &[header]);
            } else {
                fs::write(dir.join("session.v4.jsonl"), format!("{header}\n")).unwrap();
            }
        }
        for id in ["plain", "compressed"] {
            let found = find_root_session(&paths, id).unwrap();
            assert_eq!(found.id, id);
            assert_eq!(found.compressed, id == "compressed");
            let preview =
                preview_batch_item_checked(&paths, id, SessionOperation::Archive, true, || Ok(()))
                    .unwrap();
            assert!(preview.descendants.is_empty());
            assert!(
                set_archived_checked(&paths, id, true, || Ok(()))
                    .unwrap()
                    .archived
            );
            assert!(
                !set_archived_checked(&paths, id, false, || Ok(()))
                    .unwrap()
                    .archived
            );
            assert_eq!(
                rename_session(&paths, id, "Updated title").unwrap().title,
                "Updated title"
            );
        }
        for id in ["child", "missing", "../plain", "/plain"] {
            assert!(find_root_session(&paths, id).is_err(), "{id}");
        }
        use std::os::unix::fs::symlink;
        let outside = home.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(
            outside.join("session.v4.jsonl"),
            "{\"type\":\"session\",\"version\":4,\"id\":\"linked\"}\n",
        )
        .unwrap();
        symlink(&outside, home.join("sessions/project/linked")).unwrap();
        assert!(find_root_session(&paths, "linked").is_err());
        let external_project = home.join("external-project");
        fs::create_dir_all(external_project.join("linked-project")).unwrap();
        fs::write(
            external_project.join("linked-project/session.v4.jsonl"),
            "{\"type\":\"session\",\"version\":4,\"id\":\"linked-project\"}\n",
        )
        .unwrap();
        symlink(&external_project, home.join("sessions/project-link")).unwrap();
        assert!(find_root_session(&paths, "linked-project").is_err());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn delete_keeps_children_created_after_confirmation() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-fixed-{}", uuid::Uuid::new_v4()));
        let paths = DshPaths { home: home.clone() };
        for selected_child in [false, true] {
            let root = if selected_child {
                "root-with-child"
            } else {
                "root-only"
            };
            let child = format!("{root}-selected");
            let late = format!("{root}-late");
            let write = |id: &str, parent: Option<&str>| {
                let dir = home.join("sessions/fixture").join(id);
                fs::create_dir_all(&dir).unwrap();
                let mut header = json!({"type":"session","version":4,"id":id,"createdAt":1,"cwd":"/workspace/fixture"});
                if let Some(parent) = parent {
                    header["origin"] = json!("subagent");
                    header["parentSession"] = json!(parent);
                }
                fs::write(dir.join("session.v4.jsonl"), format!("{header}\n")).unwrap();
            };
            write(root, None);
            if selected_child {
                write(&child, Some(root));
            }
            let preview =
                preview_batch_item_checked(&paths, root, SessionOperation::Delete, true, || Ok(()))
                    .unwrap();
            assert_eq!(preview.descendants.len(), usize::from(selected_child));
            write(&late, Some(root));
            let result = execute_batch_item_checked(
                &paths,
                root,
                SessionOperation::Delete,
                &preview.descendants,
                true,
                || Ok(()),
            )
            .unwrap();
            assert_eq!(result.status, "succeeded");
            assert_eq!(result.deleted_ids.len(), 1 + usize::from(selected_child));
            assert!(home.join("sessions/fixture").join(late).exists());
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn delete_goes_leaf_first_and_a_failed_leaf_or_pin_stays_retryable() {
        use std::os::unix::fs::PermissionsExt;
        for (root, child, leaf) in [("b", "c", "a"), ("a", "c", "b"), ("a", "b", "c")] {
            let home =
                std::env::temp_dir().join(format!("agenthub-dsh-leaf-{}", uuid::Uuid::new_v4()));
            let paths = DshPaths { home: home.clone() };
            let project = home.join("sessions/fixture");
            for (id, parent) in [(root, None), (child, Some(root)), (leaf, Some(child))] {
                fs::create_dir_all(project.join(id)).unwrap();
                let mut header = json!({"type":"session","version":4,"id":id,"createdAt":1,"cwd":"/workspace/fixture"});
                if let Some(parent) = parent {
                    header["origin"] = json!("subagent");
                    header["parentSession"] = json!(parent);
                }
                fs::write(
                    project.join(id).join("session.v4.jsonl"),
                    format!("{header}\n"),
                )
                .unwrap();
                fs::write(project.join(id).join("session.lock"), "").unwrap();
            }
            let pins = home.join("sessions/resume-pins");
            fs::create_dir_all(&pins).unwrap();
            fs::write(pins.join(format!("{root}.json")), "pin").unwrap();
            let descendants = [child.to_owned(), leaf.to_owned()];
            let delete = || {
                execute_batch_item_checked(
                    &paths,
                    root,
                    SessionOperation::Delete,
                    &descendants,
                    true,
                    || Ok(()),
                )
                .unwrap()
            };

            let leaf_dir = project.join(leaf);
            fs::set_permissions(&leaf_dir, fs::Permissions::from_mode(0o500)).unwrap();
            let failed = delete();
            fs::set_permissions(&leaf_dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(failed.status, "failed");
            assert!(failed.deleted_ids.is_empty(), "{root}{child}{leaf}");
            assert!(project.join(child).join("session.v4.jsonl").exists());

            // A pin that cannot be removed must not cost the root its identity.
            fs::set_permissions(&pins, fs::Permissions::from_mode(0o500)).unwrap();
            let failed = delete();
            fs::set_permissions(&pins, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(failed.status, "failed");
            assert_eq!(failed.deleted_ids, [leaf, child]);
            assert!(project.join(root).join("session.v4.jsonl").exists());

            let done = execute_batch_item_checked(
                &paths,
                root,
                SessionOperation::Delete,
                &[],
                true,
                || Ok(()),
            )
            .unwrap();
            assert_eq!(done.status, "succeeded");
            assert_eq!(fs::read_dir(&pins).unwrap().count(), 0);
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn rename_delimits_complete_tails_and_leaves_incomplete_sources_unchanged() {
        let home = std::env::temp_dir().join(format!("agenthub-dsh-tail-{}", uuid::Uuid::new_v4()));
        let paths = DshPaths { home: home.clone() };
        for compressed in [false, true] {
            for tail in ["complete", "partial-json", "partial-frame"] {
                if tail == "partial-frame" && !compressed {
                    continue;
                }
                let id = format!("session-{compressed}-{tail}");
                let dir = home.join("sessions/fixture").join(&id);
                fs::create_dir_all(&dir).unwrap();
                let path = dir.join(if compressed {
                    "session.v4.jsonl.zstd"
                } else {
                    "session.v4.jsonl"
                });
                let header = json!({"type":"session","version":4,"id":id,"createdAt":1,"cwd":"/workspace/fixture"});
                let event =
                    json!({"type":"session/title","seq":0,"time":2,"data":{"title":"original"}});
                let raw = format!(
                    "{header}\n{event}{}",
                    if tail == "partial-json" {
                        "\n{\"seq\":"
                    } else {
                        ""
                    }
                );
                let mut bytes = if compressed {
                    zstd::stream::encode_all(raw.as_bytes(), 3).unwrap()
                } else {
                    raw.into_bytes()
                };
                if tail == "partial-frame" {
                    let frame = zstd::stream::encode_all(b"\n{\"seq\":1}".as_slice(), 3).unwrap();
                    bytes.extend_from_slice(&frame[..frame.len() - 1]);
                }
                fs::write(&path, &bytes).unwrap();
                let result = rename_session(&paths, &id, "renamed");
                if tail == "complete" {
                    assert_eq!(result.unwrap().title, "renamed");
                    let bytes = fs::read(&path).unwrap();
                    let decoded = if compressed {
                        zstd::stream::decode_all(bytes.as_slice()).unwrap()
                    } else {
                        bytes
                    };
                    let rows: Vec<Value> = decoded
                        .split(|b| *b == b'\n')
                        .filter(|line| !line.is_empty())
                        .map(|line| serde_json::from_slice(line).unwrap())
                        .collect();
                    assert_eq!(rows.len(), 3);
                    assert_eq!(rows[2]["seq"], 1);
                } else {
                    assert!(result.is_err());
                    assert_eq!(fs::read(&path).unwrap(), bytes);
                }
            }
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn cached_history_reuses_snapshots_and_refreshes_changed_files_and_attachments() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-cache-{}", uuid::Uuid::new_v4()));
        let dir = home.join("sessions/fixture/session-cache");
        fs::create_dir_all(&dir).unwrap();
        let paths = DshPaths { home: home.clone() };
        let path = dir.join("session.v4.jsonl");
        let attachment = home.join("fixture.png");
        let mut image = vec![0u8; 33];
        image[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        image[12..16].copy_from_slice(b"IHDR");
        fs::write(&attachment, &image).unwrap();
        let header = json!({"type":"session","version":4,"id":"session-cache","createdAt":1,"cwd":"/workspace/fixture"});
        let event = json!({"type":"user/message","seq":0,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"fixture"},{"type":"image","path":attachment}]}});
        let raw = format!("{header}\n{event}\n");
        fs::write(&path, &raw).unwrap();
        let first = load_all_events(&paths, "session-cache").unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &load_all_events(&paths, "session-cache").unwrap()
        ));
        let request = ProviderDetailRequest {
            session_key: "session-cache".into(),
            agent_id: None,
            limit: Some(1),
            before: None,
        };
        let detail = session_detail(&paths, &request).unwrap();
        let warm = session_detail(&paths, &request).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            detail.timeline.as_ref().unwrap(),
            warm.timeline.as_ref().unwrap()
        ));
        let before = detail.events[0].user_message.clone().unwrap();
        image.push(1);
        fs::write(&attachment, &image).unwrap();
        let after = session_detail(&paths, &request).unwrap().events[0]
            .user_message
            .clone()
            .unwrap();
        assert_ne!(before.attachments[0].id, after.attachments[0].id);
        assert!(read_attachment(
            &paths,
            &crate::user_message::SessionAttachmentRequest {
                root_thread_id: None,
                provider: crate::services::sessions::SessionProvider::Dsh,
                session_key: "session-cache".into(),
                message_id: after.id,
                attachment_id: after.attachments[0].id.clone()
            }
        )
        .is_ok());
        let replacement = dir.join("replacement");
        fs::write(&replacement, raw.replace("\"fixture\"", "\"updated\"")).unwrap();
        fs::rename(replacement, &path).unwrap();
        let changed = load_all_events(&paths, "session-cache").unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first, &changed));
        assert!(changed[0].text.as_deref().unwrap().contains("updated"));
        assert_eq!(
            session_detail(&paths, &request).unwrap().timeline.unwrap()[0].title,
            "updated"
        );
        fs::write(&path, format!("{header}\n")).unwrap();
        assert!(load_all_events(&paths, "session-cache").unwrap().is_empty());
        fs::remove_dir_all(home).unwrap();
    }

    fn write_zstd_frames(path: &Path, lines: &[Value]) {
        let mut all_frames = Vec::new();
        for row in lines {
            let mut raw = serde_json::to_vec(row).unwrap();
            raw.push(b'\n');
            let mut encoder = zstd::stream::write::Encoder::new(&mut all_frames, 3).unwrap();
            encoder.include_checksum(true).unwrap();
            encoder.write_all(&raw).unwrap();
            encoder.finish().unwrap();
        }
        fs::write(path, all_frames).unwrap();
    }

    #[test]
    fn dsh_title_normalizer_enforces_80_utf8_bytes_and_strips_controls() {
        let dirty = "  \x1b[32mHello\x1b[0m\u{200B}   世界\n\tDeepSeek  ";
        assert_eq!(normalize_dsh_title(dirty).unwrap(), "Hello 世界 DeepSeek");

        // 30 Chinese characters = 90 UTF-8 bytes -> must truncate cleanly at 26 chars (78 bytes)
        let long_cn = "深".repeat(30);
        let norm = normalize_dsh_title(&long_cn).unwrap();
        assert!(norm.len() <= MAX_DSH_TITLE_BYTES);
        assert_eq!(norm.len(), 78);
        assert_eq!(norm.chars().count(), 26);
    }

    #[test]
    fn dsh_zstd_sessions_support_list_detail_rename_archive_restore_and_subagent_delete() {
        let home = std::env::temp_dir().join(format!("agenthub-dsh-sess-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions/--workspace-demo--");
        let root_id = "session-11111111";
        let sub_id = "session-22222222";
        let fork_id = "session-33333333";
        fs::create_dir_all(proj.join(root_id)).unwrap();
        fs::create_dir_all(proj.join(sub_id)).unwrap();
        fs::create_dir_all(proj.join(fork_id)).unwrap();
        fs::create_dir_all(home.join("storages/session_projcache/sessions")).unwrap();

        fs::write(
            home.join("storages/workspace.json"),
            serde_json::to_vec(&json!({
                "unit": { "name": "workspace", "version": 2 },
                "global": {
                    "initialized": true,
                    "workspaceIds": ["ws-1"],
                    "defaultWorkspaceId": "ws-1",
                    "archivedSessionIds": [],
                    "pinnedSessionIds": [root_id]
                },
                "tables": {
                    "workspaces": {
                        "ws-1": {
                            "path": "/workspace/demo",
                            "title": "Demo",
                            "sessionIds": [root_id, fork_id]
                        }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        write_zstd_frames(
            &proj.join(root_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":root_id,"createdAt":1793000000000i64,"cwd":"/workspace/demo","isSeeded":false}),
                json!({"type":"turn/start","seq":0,"time":1793000001000i64,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":1793000001000i64,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"请帮我检查 DSH 存储结构"}]}}),
                json!({"type":"tool/call","seq":2,"time":1793000002000i64,"data":{"turn":1,"callId":"call-1","name":"bash","arguments":{"command":"ls -la"}}}),
                json!({"type":"tool/result","seq":3,"time":1793000003000i64,"data":{"turn":1,"callId":"call-1","message":{"toolCallId":"call-1","content":[{"type":"text","text":"workspace.json"}]}}}),
                json!({"type":"assistant/message","seq":4,"time":1793000004000i64,"data":{"turn":1,"message":{"reasoning_content":"先看返回结果","content":[{"type":"text","text":"检查完成，索引为 v2 格式。"}]}}}),
                json!({"type":"turn/end","seq":5,"time":1793000005000i64,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );
        // Subagent session (must NOT appear in top-level list, MUST be deleted with root_id)
        write_zstd_frames(
            &proj.join(sub_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":sub_id,"createdAt":1793000002000i64,"cwd":"/workspace/demo","origin":"subagent","parentSession":root_id,"delegationDepth":1}),
            ],
        );
        // Forked user session (MUST appear in top-level list, must NOT be deleted with root_id)
        write_zstd_frames(
            &proj.join(fork_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":fork_id,"createdAt":1793000006000i64,"cwd":"/workspace/demo","isSeeded":true,"inheritedEventCount":0}),
                json!({"type":"session/title","seq":0,"time":1793000006000i64,"data":{"title":"分支会话","messageSeqs":[],"source":{"kind":"user"}}}),
            ],
        );

        let paths = DshPaths { home: home.clone() };

        // 1. List active sessions: root_id + fork_id (sub_id excluded!)
        let list = list_sessions(
            &paths,
            &ProviderListRequest {
                archived: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|s| s.id == root_id));
        assert!(list
            .iter()
            .any(|s| s.id == fork_id && s.title == "分支会话"));

        // 2. Detail reading
        let detail = session_detail(
            &paths,
            &ProviderDetailRequest {
                session_key: root_id.into(),
                agent_id: None,
                limit: None,
                before: None,
            },
        )
        .unwrap();
        assert_eq!(detail.events.len(), 5);
        assert_eq!(detail.events[0].kind, "user_message");
        assert_eq!(detail.events[1].kind, "tool_call");
        assert_eq!(detail.events[2].kind, "tool_result");
        assert_eq!(detail.events[3].kind, "thinking");
        assert_eq!(detail.events[4].kind, "assistant_message");

        // 3. Rename appends valid checksummed Zstd frame with seq=6 and strict user invariant
        let renamed = rename_session(&paths, root_id, "DSH 完美改名测试").unwrap();
        assert_eq!(renamed.title, "DSH 完美改名测试");
        // Verify dsh::notifications strict reader still parses the multi-frame zstd log cleanly!
        let mut last_event: Option<Value> = None;
        decode_log_lines(
            &proj.join(root_id).join("session.v4.jsonl.zstd"),
            true,
            |line| {
                last_event = Some(serde_json::from_slice(line).unwrap());
                Ok(())
            },
        )
        .unwrap();
        let ev = last_event.unwrap();
        assert_eq!(ev["type"], "session/title");
        assert_eq!(ev["seq"], 6);
        assert_eq!(ev["data"]["messageSeqs"], json!([]));
        assert_eq!(ev["data"]["source"]["kind"], "user");

        // 4. Archive unpins root_id and moves it to archived view; running DSH guard blocks when active
        assert!(set_archived_checked(&paths, root_id, true, || bail!("DSH running")).is_err());
        let archived = set_archived_checked(&paths, root_id, true, || Ok(())).unwrap();
        assert!(archived.archived);
        let ws_after_archive: Value =
            serde_json::from_slice(&fs::read(home.join("storages/workspace.json")).unwrap())
                .unwrap();
        assert_eq!(
            ws_after_archive["global"]["archivedSessionIds"],
            json!([root_id])
        );
        assert_eq!(ws_after_archive["global"]["pinnedSessionIds"], json!([]));

        let restored = set_archived_checked(&paths, root_id, false, || Ok(())).unwrap();
        assert!(!restored.archived);

        // 5. Delete removes root_id + sub_id, updates workspace.json, and leaves fork_id intact!
        let preview =
            preview_batch_item_checked(&paths, root_id, SessionOperation::Delete, true, || Ok(()))
                .unwrap();
        assert_eq!(preview.descendants, vec![sub_id.to_string()]);
        let del = execute_batch_item_checked(
            &paths,
            root_id,
            SessionOperation::Delete,
            &preview.descendants,
            true,
            || Ok(()),
        )
        .unwrap();
        assert_eq!(del.status, "succeeded");
        assert!(!proj.join(root_id).exists());
        assert!(!proj.join(sub_id).exists());
        assert!(proj.join(fork_id).exists());

        let remaining = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, fork_id);

        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn dsh_delete_rejects_forged_cross_root_subagents_and_locked_descendants() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-guard-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions/--workspace-demo--");
        let root_a = "session-aaaa1111";
        let sub_a = "session-aaaa2222";
        let root_b = "session-bbbb1111";
        let sub_b = "session-bbbb2222";
        for id in [root_a, sub_a, root_b, sub_b] {
            fs::create_dir_all(proj.join(id)).unwrap();
        }
        fs::create_dir_all(home.join("storages/session_projcache/sessions")).unwrap();
        fs::write(
            home.join("storages/workspace.json"),
            serde_json::to_vec(&json!({
                "unit": { "name": "workspace", "version": 2 },
                "global": {
                    "initialized": true,
                    "workspaceIds": ["ws-1"],
                    "defaultWorkspaceId": "ws-1",
                    "archivedSessionIds": [],
                    "pinnedSessionIds": []
                },
                "tables": {
                    "workspaces": {
                        "ws-1": {
                            "path": "/workspace/demo",
                            "title": "Demo",
                            "sessionIds": [root_a, root_b]
                        }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        write_zstd_frames(
            &proj.join(root_a).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":root_a,"createdAt":1,"cwd":"/workspace/demo","isSeeded":false}),
            ],
        );
        write_zstd_frames(
            &proj.join(sub_a).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":sub_a,"createdAt":2,"cwd":"/workspace/demo","origin":"subagent","parentSession":root_a,"delegationDepth":1}),
            ],
        );
        write_zstd_frames(
            &proj.join(root_b).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":root_b,"createdAt":3,"cwd":"/workspace/demo","isSeeded":false}),
            ],
        );
        write_zstd_frames(
            &proj.join(sub_b).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":sub_b,"createdAt":4,"cwd":"/workspace/demo","origin":"subagent","parentSession":root_b,"delegationDepth":1}),
            ],
        );

        let paths = DshPaths { home: home.clone() };

        // 1. Forged root session ID in descendants is rejected
        assert!(execute_batch_item_checked(
            &paths,
            root_a,
            SessionOperation::Delete,
            &[root_b.to_string()],
            true,
            || Ok(()),
        )
        .is_err());
        assert!(proj.join(root_b).exists());

        // 2. Cross-root subagent ID (is_subagent == true, but parent is root_b) is rejected
        assert!(execute_batch_item_checked(
            &paths,
            root_a,
            SessionOperation::Delete,
            &[sub_b.to_string()],
            true,
            || Ok(()),
        )
        .is_err());
        assert!(proj.join(sub_b).exists());

        // 3. Passing descendants when include_descendants == false is rejected
        assert!(execute_batch_item_checked(
            &paths,
            root_a,
            SessionOperation::Delete,
            &[sub_a.to_string()],
            false,
            || Ok(()),
        )
        .is_err());

        // 4. Locked descendant blocks both preview and execute before any deletion
        use std::os::unix::io::AsRawFd;
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(proj.join(sub_a).join("session.lock"))
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert!(
            preview_batch_item_checked(&paths, root_a, SessionOperation::Delete, true, || Ok(()),)
                .is_err()
        );
        assert!(execute_batch_item_checked(
            &paths,
            root_a,
            SessionOperation::Delete,
            &[sub_a.to_string()],
            true,
            || Ok(()),
        )
        .is_err());
        assert!(proj.join(root_a).exists());
        assert!(proj.join(sub_a).exists());
        unsafe {
            let _ = libc::flock(lock_file.as_raw_fd(), libc::LOCK_UN);
        }

        // 5. Partial filesystem failure stops on sub_a before touching root_a or workspace.json
        use std::os::unix::fs::PermissionsExt;
        // Pre-create session.lock so lease acquisition succeeds while directory unlink fails
        fs::write(proj.join(sub_a).join("session.lock"), b"").unwrap();
        fs::set_permissions(proj.join(sub_a), fs::Permissions::from_mode(0o500)).unwrap();
        let partial = execute_batch_item_checked(
            &paths,
            root_a,
            SessionOperation::Delete,
            &[sub_a.to_string()],
            true,
            || Ok(()),
        )
        .unwrap();
        assert_eq!(partial.status, "failed");
        assert!(partial.deleted_ids.is_empty());
        assert!(!partial.residuals.is_empty());
        assert!(proj.join(root_a).exists());
        let ws_mid: Value =
            serde_json::from_slice(&fs::read(home.join("storages/workspace.json")).unwrap())
                .unwrap();
        assert_eq!(
            ws_mid["tables"]["workspaces"]["ws-1"]["sessionIds"],
            json!([root_a, root_b])
        );

        fs::set_permissions(proj.join(sub_a), fs::Permissions::from_mode(0o700)).unwrap();
        let retried = execute_batch_item_checked(
            &paths,
            root_a,
            SessionOperation::Delete,
            &[sub_a.to_string()],
            true,
            || Ok(()),
        )
        .unwrap();
        assert_eq!(retried.status, "succeeded");
        assert!(!proj.join(root_a).exists());
        assert!(!proj.join(sub_a).exists());
        assert!(proj.join(root_b).exists());
        assert!(proj.join(sub_b).exists());

        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn pick_generation_deterministically_prefers_highest_version_and_plain_jsonl_over_zstd() {
        let dir = std::env::temp_dir().join(format!("agenthub-dsh-gen-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let zstd_v4 = dir.join("session.v4.jsonl.zstd");
        let plain_v3 = dir.join("session.v3.jsonl");
        fs::write(&zstd_v4, b"zstd").unwrap();
        fs::write(&plain_v3, b"{}\n").unwrap();
        let picked_zstd = pick_generation(&dir).unwrap().unwrap();
        assert_eq!(picked_zstd, (4, true, zstd_v4));

        let plain_v4 = dir.join("session.v4.jsonl");
        fs::write(&plain_v4, b"{}\n").unwrap();
        let picked_plain = pick_generation(&dir).unwrap().unwrap();
        assert_eq!(picked_plain, (4, false, plain_v4));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn locked_completed_and_seeded_sessions_report_idle_and_settle_unclosed_tool_calls() {
        let home = std::env::temp_dir().join(format!("agenthub-dsh-lock-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions/--workspace-demo--");
        let completed_id = "session-completed-locked";
        let active_id = "session-active-locked";
        let seeded_id = "session-seeded-locked";
        for id in [completed_id, active_id, seeded_id] {
            fs::create_dir_all(proj.join(id)).unwrap();
        }
        fs::create_dir_all(home.join("storages/session_projcache/sessions")).unwrap();
        fs::write(
            home.join("storages/workspace.json"),
            serde_json::to_vec(&json!({
                "unit": { "name": "workspace", "version": 2 },
                "global": {
                    "initialized": true,
                    "workspaceIds": ["ws-1"],
                    "defaultWorkspaceId": "ws-1",
                    "archivedSessionIds": [],
                    "pinnedSessionIds": []
                },
                "tables": {
                    "workspaces": {
                        "ws-1": {
                            "path": "/workspace/demo",
                            "title": "Demo",
                            "sessionIds": [completed_id, active_id, seeded_id]
                        }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        write_zstd_frames(
            &proj.join(completed_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":completed_id,"createdAt":10,"cwd":"/workspace/demo","isSeeded":false}),
                json!({"type":"turn/start","seq":0,"time":11,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":12,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"分析对话目录文件结构"}]}}),
                json!({"type":"tool/call","seq":2,"time":13,"data":{"turn":1,"callId":"call-orphan","name":"bash","arguments":{"command":"ls"}}}),
                json!({"type":"turn/end","seq":3,"time":14,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );
        write_zstd_frames(
            &proj.join(active_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":active_id,"createdAt":20,"cwd":"/workspace/demo","isSeeded":false}),
                json!({"type":"turn/start","seq":0,"time":21,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":22,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"仍在执行中"}]}}),
            ],
        );
        write_zstd_frames(
            &proj.join(seeded_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":seeded_id,"createdAt":30,"cwd":"/workspace/demo","isSeeded":true,"inheritedEventCount":2}),
                json!({"type":"turn/start","seq":0,"time":31,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":32,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"继承自父会话的未闭合轮次"}]}}),
            ],
        );

        let paths = DshPaths { home: home.clone() };

        use std::os::unix::io::AsRawFd;
        let mut locks = Vec::new();
        for id in [completed_id, active_id, seeded_id] {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(proj.join(id).join("session.lock"))
                .unwrap();
            assert_eq!(
                unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            locks.push(f);
        }

        let list = list_sessions(
            &paths,
            &ProviderListRequest {
                archived: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        let completed = list.iter().find(|s| s.id == completed_id).unwrap();
        assert_eq!(completed.status, "idle");
        assert!(!completed.can_rename);
        assert!(!completed.can_delete);

        let active = list.iter().find(|s| s.id == active_id).unwrap();
        assert_eq!(active.status, "running");

        let seeded = list.iter().find(|s| s.id == seeded_id).unwrap();
        assert_eq!(seeded.status, "idle");

        let detail = session_detail(
            &paths,
            &ProviderDetailRequest {
                session_key: completed_id.into(),
                agent_id: None,
                limit: None,
                before: None,
            },
        )
        .unwrap();
        let tool_ev = detail
            .events
            .iter()
            .find(|e| e.kind == "tool_call")
            .unwrap();
        assert_eq!(tool_ev.status.as_deref(), Some("completed"));

        drop(locks);

        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn dsh_fold_cache_hits_and_invalidates_on_file_change_and_eviction() {
        let home = std::env::temp_dir().join(format!("agenthub-dsh-fold-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions").join("proj-cache");
        let id = "11111111-2222-4333-8444-555555555555";
        fs::create_dir_all(proj.join(id)).unwrap();
        let log_path = proj.join(id).join("session.v4.jsonl.zstd");
        write_zstd_frames(
            &log_path,
            &[
                json!({"type":"session","version":4,"id":id,"createdAt":10,"cwd":"/workspace/cache"}),
                json!({"type":"turn/start","seq":0,"time":11,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":12,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"初始标题"}]}}),
                json!({"type":"assistant/message","seq":2,"time":13,"data":{"turn":1,"message":{"content":[{"type":"text","text":"第一次回复"}]}}}),
                json!({"type":"turn/end","seq":3,"time":14,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );

        let paths = DshPaths { home: home.clone() };
        let first = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].last_message.as_deref(), Some("第一次回复"));

        // Second call hits cache and returns identical summary
        let second = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        assert_eq!(second[0].last_message.as_deref(), Some("第一次回复"));

        // Modifying the file changes size/mtime and invalidates the cached fold entry
        write_zstd_frames(
            &log_path,
            &[
                json!({"type":"session","version":4,"id":id,"createdAt":10,"cwd":"/workspace/cache"}),
                json!({"type":"turn/start","seq":0,"time":11,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":12,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"初始标题"}]}}),
                json!({"type":"assistant/message","seq":2,"time":13,"data":{"turn":1,"message":{"content":[{"type":"text","text":"更新后的长回复内容"}]}}}),
                json!({"type":"turn/end","seq":3,"time":15,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );
        let third = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        assert_eq!(third[0].last_message.as_deref(), Some("更新后的长回复内容"));

        evict_idle_fold_cache(std::time::Duration::ZERO);
        let reloaded = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        assert_eq!(reloaded[0].last_message, third[0].last_message);

        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn load_all_events_settles_multiple_open_tools_across_turns_in_linear_pass() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-tools-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions").join("proj-tools");
        let id = "22222222-3333-4444-8555-666666666666";
        fs::create_dir_all(proj.join(id)).unwrap();
        let log_path = proj.join(id).join("session.v4.jsonl.zstd");
        write_zstd_frames(
            &log_path,
            &[
                json!({"type":"session","version":4,"id":id,"createdAt":10,"cwd":"/workspace/tools"}),
                json!({"type":"turn/start","seq":0,"time":11,"data":{"turn":1}}),
                json!({"type":"tool/call","seq":1,"time":12,"data":{"callId":"call-a","name":"bash","arguments":{"cmd":"ls"}}}),
                json!({"type":"tool/call","seq":2,"time":13,"data":{"callId":"call-b","name":"read","arguments":{"path":"a.txt"}}}),
                json!({"type":"tool/result","seq":3,"time":14,"data":{"callId":"call-a","name":"bash","message":{"content":[{"type":"text","text":"ok"}]}}}),
                json!({"type":"turn/end","seq":4,"time":15,"data":{"turn":1,"reason":{"kind":"aborted"}}}),
                json!({"type":"turn/start","seq":5,"time":16,"data":{"turn":2}}),
                json!({"type":"tool/call","seq":6,"time":17,"data":{"callId":"call-c","name":"bash","arguments":{"cmd":"pwd"}}}),
                json!({"type":"turn/end","seq":7,"time":18,"data":{"turn":2,"reason":{"kind":"completed"}}}),
            ],
        );

        let paths = DshPaths { home: home.clone() };
        let detail = session_detail(
            &paths,
            &ProviderDetailRequest {
                session_key: id.into(),
                agent_id: None,
                limit: None,
                before: None,
            },
        )
        .unwrap();
        let tools: Vec<_> = detail
            .events
            .iter()
            .filter(|e| e.kind == "tool_call")
            .collect();
        assert_eq!(tools.len(), 3);
        assert_eq!(tools[0].call_id.as_deref(), Some("call-a"));
        assert_eq!(tools[0].status.as_deref(), Some("completed"));
        assert_eq!(tools[1].call_id.as_deref(), Some("call-b"));
        assert_eq!(tools[1].status.as_deref(), Some("failed"));
        assert_eq!(tools[2].call_id.as_deref(), Some("call-c"));
        assert_eq!(tools[2].status.as_deref(), Some("completed"));

        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn open_turn_approval_and_question_report_waiting_and_unlocked_question_reports_reply_needed() {
        use std::os::unix::io::AsRawFd;
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-waiting-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions/proj-waiting");
        let approval_id = "33333333-4444-4555-8666-777777777777";
        let question_id = "44444444-5555-4666-8777-888888888888";
        for id in [approval_id, question_id] {
            fs::create_dir_all(proj.join(id)).unwrap();
        }
        write_zstd_frames(
            &proj.join(approval_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":approval_id,"createdAt":10,"cwd":"/workspace/dsh"}),
                json!({"type":"turn/start","seq":0,"time":11,"data":{"turn":1}}),
                json!({"type":"approval/asked","seq":1,"time":12,"data":{"id":"ap-1","reason":"需要执行构建"}}),
            ],
        );
        write_zstd_frames(
            &proj.join(question_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":question_id,"createdAt":20,"cwd":"/workspace/dsh"}),
                json!({"type":"request/header","seq":0,"time":21,"data":{"header":{"tools":[{"name":"ask_user_question","parameters":{"properties":{"timeout":{}}}}]}}}),
                json!({"type":"turn/start","seq":1,"time":22,"data":{"turn":1}}),
                json!({"type":"tool/call","seq":2,"time":23,"data":{"turn":1,"callId":"q-1","name":"ask_user_question","arguments":{"questions":[{"question":"继续？"}]}}}),
                json!({"type":"tool/result","seq":3,"time":24,"data":{"callId":"q-1","message":{"toolCallId":"q-1","content":[{"type":"text","text":"pending"}]}}}),
                json!({"type":"turn/end","seq":4,"time":25,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(proj.join(approval_id).join("session.lock"))
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );

        let paths = DshPaths { home: home.clone() };
        let list = list_sessions(
            &paths,
            &ProviderListRequest {
                archived: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        let approval_row = list.iter().find(|s| s.id == approval_id).unwrap();
        assert_eq!(approval_row.status, "waiting");
        let question_row = list.iter().find(|s| s.id == question_id).unwrap();
        assert_eq!(question_row.status, "reply_needed");

        drop(lock_file);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn intermediate_assistant_messages_before_tools_or_later_replies_demote_to_thinking() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-commentary-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions/proj-commentary");
        let id = "55555555-6666-4777-8888-999999999999";
        fs::create_dir_all(proj.join(id)).unwrap();
        write_zstd_frames(
            &proj.join(id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":id,"createdAt":10,"cwd":"/workspace/dsh"}),
                json!({"type":"turn/start","seq":1,"time":11,"data":{"turn":1}}),
                json!({"type":"user/message","seq":2,"time":12,"data":{"turn":1,"source":{"kind":"user"},"content":"排查思考块展开"}}),
                json!({"type":"assistant/message","seq":3,"time":13,"data":{"turn":1,"message":{"content":"我先读取日志配置。"}}}),
                json!({"type":"tool/call","seq":4,"time":14,"data":{"turn":1,"callId":"tc-1","name":"read_file","arguments":{"path":"src/main.rs"}}}),
                json!({"type":"tool/result","seq":5,"time":15,"data":{"turn":1,"callId":"tc-1","message":{"toolCallId":"tc-1","content":[{"type":"text","text":"fn main() {}"}]}}}),
                json!({"type":"assistant/message","seq":6,"time":16,"data":{"turn":1,"message":{"content":[{"type":"text","text":"接着核对第二处逻辑。"}]}}}),
                json!({"type":"assistant/message","seq":7,"time":17,"data":{"turn":1,"message":{"content":"排查完毕，以下为最终结论。"}}}),
                json!({"type":"turn/end","seq":8,"time":18,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );
        let paths = DshPaths { home: home.clone() };
        let detail = session_detail(
            &paths,
            &ProviderDetailRequest {
                session_key: id.into(),
                agent_id: None,
                limit: None,
                before: None,
            },
        )
        .unwrap();
        let kinds_and_ids: Vec<(&str, &str)> = detail
            .events
            .iter()
            .map(|e| (e.kind.as_str(), e.id.as_str()))
            .collect();
        assert_eq!(
            kinds_and_ids,
            vec![
                ("user_message", "seq-2-user"),
                ("thinking", "seq-3-commentary"),
                ("tool_call", "seq-4-toolcall"),
                ("tool_result", "seq-5-toolresult"),
                ("thinking", "seq-6-commentary"),
                ("assistant_message", "seq-7-assistant"),
            ]
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn streaming_decode_handles_multiframe_zstd_plain_no_newline_and_rejects_invalid_sha256() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-stream-{}", uuid::Uuid::new_v4()));
        let proj = home.join("sessions/proj-stream");
        let zstd_id = "66666666-7777-4888-8999-aaaaaaaaaaaa";
        let plain_id = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
        fs::create_dir_all(proj.join(zstd_id)).unwrap();
        fs::create_dir_all(proj.join(plain_id)).unwrap();

        // 1. Multi-frame zstd with non-ASCII 64-byte UTF-8 sha256 ("é".repeat(32)) and traversal sha256
        let multibyte_64 = "é".repeat(32);
        assert_eq!(multibyte_64.len(), 64);
        let zstd_path = proj.join(zstd_id).join("session.v4.jsonl.zstd");
        write_zstd_frames(
            &zstd_path,
            &[
                json!({"type":"session","version":4,"id":zstd_id,"createdAt":10,"cwd":"/workspace/dsh"}),
                json!({"type":"turn/start","seq":0,"time":11,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":12,"data":{"turn":1,"source":{"kind":"user"},"content":[
                    {"type":"text","text":"核查附件哈希校验"},
                    {"type":"image","sha256":multibyte_64},
                    {"type":"image","sha256":"../".repeat(21) + "a"}
                ]}}),
                json!({"type":"assistant/message","seq":2,"time":13,"data":{"turn":1,"message":{"content":"已安全忽略非法哈希"}}}),
                json!({"type":"turn/end","seq":3,"time":14,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );

        // 2. Plain JSONL without trailing newline
        let plain_path = proj.join(plain_id).join("session.v4.jsonl");
        let plain_payload = format!(
            "{}\n{}\n{}",
            json!({"type":"session","version":4,"id":plain_id,"createdAt":20,"cwd":"/workspace/dsh"}),
            json!({"type":"turn/start","seq":0,"time":21,"data":{"turn":1}}),
            json!({"type":"user/message","seq":1,"time":22,"data":{"turn":1,"source":{"kind":"user"},"content":"无尾换行记录"}}),
        );
        fs::write(&plain_path, plain_payload.as_bytes()).unwrap();

        let paths = DshPaths { home: home.clone() };
        let zstd_detail = session_detail(
            &paths,
            &ProviderDetailRequest {
                session_key: zstd_id.into(),
                agent_id: None,
                limit: None,
                before: None,
            },
        )
        .unwrap();
        assert_eq!(zstd_detail.events.len(), 2);
        assert!(
            zstd_detail.events[0]
                .user_message
                .as_ref()
                .unwrap()
                .attachments
                .is_empty(),
            "non-hex or non-ASCII 64-byte sha256 must never panic or resolve files"
        );

        let plain_detail = session_detail(
            &paths,
            &ProviderDetailRequest {
                session_key: plain_id.into(),
                agent_id: None,
                limit: None,
                before: None,
            },
        )
        .unwrap();
        assert_eq!(plain_detail.events.len(), 1);

        // 3. `for_append = true` rejects truncated JSON line and truncated zstd frame
        let trunc_plain = home.join("truncated.jsonl");
        fs::write(&trunc_plain, br#"{"type":"session","version":4"#).unwrap();
        assert!(decode_log_lines_checked(&trunc_plain, false, true, |_| Ok(())).is_err());

        let mut trunc_zstd_bytes = fs::read(&zstd_path).unwrap();
        trunc_zstd_bytes.truncate(trunc_zstd_bytes.len() - 3);
        let trunc_zstd = home.join("truncated.jsonl.zstd");
        fs::write(&trunc_zstd, &trunc_zstd_bytes).unwrap();
        assert!(decode_log_lines_checked(&trunc_zstd, true, true, |_| Ok(())).is_err());

        // 4. Corrupt non-magic zstd bytes fail even on read-only path, whereas a <4B magic prefix stops cleanly on read
        let corrupt_zstd = home.join("corrupt.jsonl.zstd");
        fs::write(&corrupt_zstd, b"not-a-zstd-frame").unwrap();
        assert!(decode_log_lines_checked(&corrupt_zstd, true, false, |_| Ok(())).is_err());

        let mut magic_prefix_tail = fs::read(&zstd_path).unwrap();
        magic_prefix_tail.extend_from_slice(&[0x28, 0xb5]);
        let half_magic_zstd = home.join("half-magic.jsonl.zstd");
        fs::write(&half_magic_zstd, &magic_prefix_tail).unwrap();
        assert!(decode_log_lines_checked(&half_magic_zstd, true, false, |_| Ok(())).is_ok());
        assert!(decode_log_lines_checked(&half_magic_zstd, true, true, |_| Ok(())).is_err());

        // 5. Single-line zstd payload exceeding 128 MiB without `\n` is bounded by `.take(LOG_FILE_LIMIT + 1)`
        let zip_bomb_bytes =
            zstd::encode_all(std::io::repeat(b'a').take(LOG_FILE_LIMIT + 4096), 1).unwrap();
        assert!(zip_bomb_bytes.len() < 64 * 1024);
        let zip_bomb_path = home.join("zip-bomb.jsonl.zstd");
        fs::write(&zip_bomb_path, &zip_bomb_bytes).unwrap();
        let bomb_err = decode_log_lines_checked(&zip_bomb_path, true, false, |_| Ok(()))
            .expect_err("over-limit zstd line without newline must be rejected");
        assert!(bomb_err.to_string().contains("超出读取上限"));

        // 6. Single multi-MiB `.zstd` frame (> DCtx::in_size/out_size) concatenated with a second frame streams linearly
        let mut large_plain = Vec::with_capacity(3 * 1024 * 1024);
        let pad = "x".repeat(768);
        for seq in 0..4_000u64 {
            serde_json::to_writer(&mut large_plain, &json!({"seq": seq, "pad": pad})).unwrap();
            if seq + 1 < 4_000 {
                large_plain.push(b'\n');
            }
        }
        // Frame 1 (>3 MiB uncompressed, no trailing newline)
        // + Frame 2 ("\n{\"seq\":4000}\n{\"seq\":4001,\"pad\":\"hel")
        // + Frame 3 ("lo\"}") + Frame 4 (empty frame)
        let mut multi_mb_zstd = zstd::encode_all(large_plain.as_slice(), 1).unwrap();
        multi_mb_zstd.extend_from_slice(
            &zstd::encode_all(
                b"\n{\"seq\":4000}\n{\"seq\":4001,\"pad\":\"hel".as_slice(),
                1,
            )
            .unwrap(),
        );
        multi_mb_zstd.extend_from_slice(&zstd::encode_all(b"lo\"}".as_slice(), 1).unwrap());
        multi_mb_zstd.extend_from_slice(&zstd::encode_all(b"".as_slice(), 1).unwrap());
        let multi_mb_path = home.join("multi-mb-stream.jsonl.zstd");
        fs::write(&multi_mb_path, &multi_mb_zstd).unwrap();
        let mut count = 0u64;
        let needs_nl = decode_log_lines_checked(&multi_mb_path, true, true, |line| {
            let v: Value = serde_json::from_slice(line)?;
            ensure!(v["seq"].as_u64() == Some(count), "seq mismatch");
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 4_002);
        assert!(needs_nl);

        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn descendant_lock_probe_error_blocks_delete_preview_without_breaking_summary_list() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-lock-err-{}", uuid::Uuid::new_v4()));
        let paths = DshPaths { home: home.clone() };
        let root_id = "019a0000-0000-7000-8000-000000000001";
        let child_id = "019a0000-0000-7000-8000-000000000002";
        let root_dir = home.join("sessions/fixture").join(root_id);
        let child_dir = home.join("sessions/fixture").join(child_id);
        fs::create_dir_all(&root_dir).unwrap();
        fs::create_dir_all(&child_dir).unwrap();
        fs::write(
            root_dir.join("session.v4.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"type":"session","version":4,"id":root_id,"createdAt":1,"cwd":"/workspace/demo"}),
                json!({"type":"message","id":"m1","parentId":null,"timestamp":"2026-10-20T01:00:01Z","message":{"role":"user","content":"root"}})
            ),
        )
        .unwrap();
        fs::write(
            child_dir.join("session.v4.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"type":"session","version":4,"id":child_id,"createdAt":2,"cwd":"/workspace/demo","origin":"subagent","parentSession":root_id}),
                json!({"type":"message","id":"c1","parentId":null,"timestamp":"2026-10-20T01:00:03Z","message":{"role":"user","content":"child"}})
            ),
        )
        .unwrap();
        let target = home.join("dummy");
        fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, child_dir.join("session.lock")).unwrap();

        let listed = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, "idle");

        let err =
            preview_batch_item_checked(&paths, root_id, SessionOperation::Delete, true, || Ok(()))
                .unwrap_err()
                .to_string();
        assert!(err.contains("无法校验 DSH 子会话锁状态"), "{err}");

        // Root `session.lock` probe errors must also fail delete preview while summary listing remains readable.
        fs::remove_file(child_dir.join("session.lock")).unwrap();
        std::os::unix::fs::symlink(&target, root_dir.join("session.lock")).unwrap();
        let listed_with_root_err = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        assert_eq!(listed_with_root_err.len(), 1);
        let root_err =
            preview_batch_item_checked(&paths, root_id, SessionOperation::Delete, false, || Ok(()))
                .unwrap_err()
                .to_string();
        assert!(root_err.contains("无法校验 DSH 会话锁状态"), "{root_err}");

        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn unlocked_sessions_report_reply_needed_and_failed_turns() {
        let home =
            std::env::temp_dir().join(format!("agenthub-dsh-proj-status-{}", uuid::Uuid::new_v4()));
        let paths = DshPaths { home: home.clone() };
        let proj = home.join("sessions/fixture");
        let reply_id = "66666666-7777-4888-8999-000000000001";
        let fail_id = "66666666-7777-4888-8999-000000000002";
        for id in [reply_id, fail_id] {
            fs::create_dir_all(proj.join(id)).unwrap();
        }

        write_zstd_frames(
            &proj.join(reply_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":reply_id,"createdAt":10,"cwd":"/workspace/dsh"}),
                json!({"type":"request/header","seq":0,"time":11,"data":{"header":{"tools":[{"name":"ask_user_question","parameters":{"properties":{"timeout":{}}}}]}}}),
                json!({"type":"turn/start","seq":1,"time":12,"data":{"turn":1}}),
                json!({"type":"tool/call","seq":2,"time":13,"data":{"turn":1,"callId":"q-1","name":"ask_user_question","arguments":{"questions":[{"question":"确认？"}]}}}),
                json!({"type":"tool/result","seq":3,"time":14,"data":{"callId":"q-1","message":{"toolCallId":"q-1","content":[{"type":"text","text":"pending"}]}}}),
                json!({"type":"turn/end","seq":4,"time":15,"data":{"turn":1,"reason":{"kind":"completed"}}}),
            ],
        );
        write_zstd_frames(
            &proj.join(fail_id).join("session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":fail_id,"createdAt":20,"cwd":"/workspace/dsh"}),
                json!({"type":"turn/start","seq":1,"time":21,"data":{"turn":1}}),
                json!({"type":"user/message","seq":2,"time":22,"data":{"source":{"kind":"user"},"content":"执行任务"}}),
                json!({"type":"turn/end","seq":3,"time":23,"data":{"turn":1,"reason":{"kind":"max-tokens"}}}),
            ],
        );
        let listed = list_sessions(&paths, &ProviderListRequest::default()).unwrap();
        let reply_row = listed.iter().find(|s| s.id == reply_id).unwrap();
        assert_eq!(reply_row.status, "reply_needed");
        let fail_row = listed.iter().find(|s| s.id == fail_id).unwrap();
        assert_eq!(fail_row.status, "failed");

        fs::remove_dir_all(home).unwrap();
    }

    /// A synthetic `$DSH_HOME` with plain v4 logs in one project.
    struct Home(DshPaths);
    impl Home {
        fn new() -> Self {
            let home =
                std::env::temp_dir().join(format!("agenthub-dsh-home-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(home.join("storages")).unwrap();
            fs::create_dir_all(home.join("sessions/project")).unwrap();
            Self(DshPaths { home })
        }
        fn session(&self, id: &str, header: Value, rows: &[(&str, Value)]) -> PathBuf {
            let dir = self.0.home.join("sessions/project").join(id);
            fs::create_dir_all(&dir).unwrap();
            let mut first = json!({"type":"session","version":4,"id":id,"createdAt":1,"cwd":"/workspace/fixture"});
            first
                .as_object_mut()
                .unwrap()
                .extend(header.as_object().unwrap().clone());
            let mut text = format!("{first}\n");
            for (seq, (kind, data)) in rows.iter().enumerate() {
                let row = json!({"type":kind,"seq":seq,"time":2 + seq,"data":data});
                text += &format!("{row}\n");
            }
            let log = dir.join("session.v4.jsonl");
            fs::write(&log, text).unwrap();
            log
        }
        fn index_path(&self) -> PathBuf {
            self.0.home.join("storages/workspace.json")
        }
        fn write_index(&self, index: &Value) {
            fs::write(self.index_path(), index.to_string()).unwrap();
        }
        fn index(&self) -> Value {
            serde_json::from_slice(&fs::read(self.index_path()).unwrap()).unwrap()
        }
        fn list(&self) -> Vec<ProviderSessionSummary> {
            list_sessions(&self.0, &ProviderListRequest::default()).unwrap()
        }
        fn archive(&self, id: &str, archived: bool) -> Result<ProviderSessionSummary> {
            set_archived_checked(&self.0, id, archived, || Ok(()))
        }
        fn detail(&self, id: &str) -> ProviderSessionDetail {
            let request = ProviderDetailRequest {
                session_key: id.into(),
                agent_id: None,
                limit: None,
                before: None,
            };
            session_detail(&self.0, &request).unwrap()
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.home);
        }
    }

    /// A version 3 index: two workspaces that own `first` and `second`.
    fn index_v3(first: &[&str], second: &[&str]) -> Value {
        let workspace = |environment: &str, ids: &[&str]| json!({"title":"Fixture","defaultEnvironmentId":environment,"sessionIds":ids,"createdAt":"2026-12-01T00:00:00Z","updatedAt":"2026-12-01T00:00:00Z"});
        let environment = |path: &str| json!({"resources":[{"kind":"dir","path":path}],"createdAt":"2026-12-01T00:00:00Z","updatedAt":"2026-12-01T00:00:00Z"});
        json!({
            "unit": {"name":"workspace","version":3},
            "global": {"initialized":true,"defaultWorkspaceId":"w1","workspaceIds":["w1","w2"]},
            "tables": {
                "workspaces": {"w1":workspace("e1", first),"w2":workspace("e2", second)},
                "environments": {"e1":environment("/workspace/one"),"e2":environment("/workspace/two")}
            }
        })
    }

    /// What DSH itself requires of a version 3 index it opens.
    fn assert_native_v3(index: &Value) {
        let unique = |ids: &Value| {
            let ids: Vec<String> = serde_json::from_value(ids.clone()).unwrap();
            let set: BTreeSet<_> = ids.iter().cloned().collect();
            assert_eq!(set.len(), ids.len(), "{ids:?}");
            set
        };
        assert_eq!(index["unit"], json!({"name":"workspace","version":3}));
        let global = &index["global"];
        assert!(global["initialized"].is_boolean() && global.get("pendingMutation").is_none());
        let workspaces = index["tables"]["workspaces"].as_object().unwrap();
        assert_eq!(
            unique(&global["workspaceIds"]),
            workspaces.keys().cloned().collect()
        );
        let mut environments = BTreeSet::new();
        let mut owned = BTreeSet::new();
        for workspace in workspaces.values() {
            assert!(workspace.get("path").is_none());
            let environment = workspace["defaultEnvironmentId"].as_str().unwrap();
            assert!(environments.insert(environment), "{environment} is shared");
            let resources = &index["tables"]["environments"][environment]["resources"];
            assert!(!resources.as_array().unwrap().is_empty());
            for id in unique(&workspace["sessionIds"]) {
                assert!(owned.insert(id), "a session has one workspace");
            }
        }
        let list = |key: &str| global.get(key).map(unique).unwrap_or_default();
        assert!(list("archivedSessionIds").is_disjoint(&list("pinnedSessionIds")));
    }

    fn write_attempts(home: &Home, id: &str) -> [Result<()>; 4] {
        let keys = [id.to_owned()];
        [
            home.archive(id, true).map(drop),
            home.archive(id, false).map(drop),
            rename_session(&home.0, id, "renamed").map(drop),
            preview_batch_checked(&home.0, &keys, SessionOperation::Delete, true, || Ok(()))
                .remove(0)
                .map(drop),
        ]
    }

    #[test]
    fn an_answered_question_no_longer_needs_a_reply() {
        let home = Home::new();
        let id = "66666666-7777-4888-8999-000000000003";
        let mut rows = vec![
            (
                "request/header",
                json!({"header":{"tools":[{"name":"ask_user_question","parameters":{"properties":{"timeout":{}}}}]}}),
            ),
            ("turn/start", json!({"turn":1})),
            (
                "tool/call",
                json!({"turn":1,"callId":"q-1","name":"ask_user_question","arguments":{}}),
            ),
            (
                "tool/result",
                json!({"callId":"q-1","message":{"toolCallId":"q-1","content":[{"type":"text","text":"pending"}]}}),
            ),
            ("turn/end", json!({"turn":1,"reason":{"kind":"completed"}})),
        ];
        home.session(id, json!({}), &rows);
        assert_eq!(home.list()[0].status, "reply_needed");
        rows.push(("user/message", json!({"source":{"kind":"user-question-reply","callId":"q-1","outcome":"answered"},"content":"yes"})));
        home.session(id, json!({}), &rows);
        assert_eq!(home.list()[0].status, "idle");
    }

    #[test]
    fn sessions_stay_readable_whatever_the_index_is_and_writes_need_a_known_one() {
        let home = Home::new();
        let rows = [
            ("turn/start", json!({"turn":1})),
            ("user/message", json!({"content":"fixture prompt"})),
            ("turn/end", json!({"turn":1,"reason":{"kind":"completed"}})),
        ];
        let kept = home.session("kept", json!({}), &rows);
        home.session("old", json!({}), &rows);
        let logged = fs::read(&kept).unwrap();
        let global = |version: u64, global: Value| {
            json!({"unit":{"name":"workspace","version":version},"global":global,"tables":{"workspaces":{}}}).to_string()
        };
        let old = json!(["old"]);
        // The index, whether it names `old` as archived, whether a reader
        // warns about it, and whether a writer accepts it.
        for (index, archived, warns, writable) in [
            (None, false, false, true),
            (
                Some(global(2, json!({"archivedSessionIds":old}))),
                true,
                false,
                true,
            ),
            (
                Some(global(3, json!({"archivedSessionIds":old}))),
                true,
                false,
                true,
            ),
            (Some(global(3, json!({}))), false, false, true),
            (
                Some(global(
                    9,
                    json!({"archivedSessionIds":old,"pendingMutation":{}}),
                )),
                true,
                false,
                false,
            ),
            (
                Some(global(3, json!({"archivedSessionIds":"old"}))),
                false,
                true,
                false,
            ),
            (
                Some(global(3, json!({"archivedSessionIds":["../old"]}))),
                false,
                true,
                false,
            ),
            (Some("[]".into()), false, true, false),
            (Some("{\"unit\":".into()), false, true, false),
        ] {
            let label = format!("{index:?}");
            let _ = fs::remove_file(home.index_path());
            if let Some(index) = &index {
                fs::write(home.index_path(), index).unwrap();
            }
            let listed = home.list();
            assert_eq!(listed.len(), 2, "{label}");
            for item in &listed {
                assert_eq!(item.archived, archived && item.id == "old", "{label}");
                assert_eq!(item.read_warning.is_some(), warns, "{label}");
            }
            assert_eq!(home.detail("old").events.len(), 1, "{label}");
            assert_eq!(
                home.detail("old").summary.read_warning.is_some(),
                warns,
                "{label}"
            );
            let (items, probed) =
                probe_sessions(&home.0, &ProviderListRequest::default(), |_| true).unwrap();
            assert_eq!(items.len(), 2, "{label}");
            for scan in [probed, crate::dsh::notifications::scan(&home.0).unwrap()] {
                assert_eq!(scan.errors, 0, "{label}");
                assert_eq!(scan.streams.len(), 2 - usize::from(archived), "{label}");
            }
            if !writable {
                for attempt in write_attempts(&home, "kept") {
                    assert!(attempt.is_err(), "{label}");
                }
                assert_eq!(
                    fs::read(home.index_path()).unwrap(),
                    index.unwrap().as_bytes()
                );
                assert_eq!(fs::read(&kept).unwrap(), logged, "{label}");
            }
        }

        // A storage backend of the user's own: reads go on, writes do not.
        home.write_index(&index_v3(&["kept", "old"], &[]));
        fs::write(
            home.0.home.join("cordis.patch.yml"),
            "- id: storage-json\n  config:\n    root: /fixture/custom\n",
        )
        .unwrap();
        assert_eq!(home.list().len(), 2);
        for attempt in write_attempts(&home, "kept") {
            assert!(attempt.unwrap_err().to_string().contains("自定义持久化"));
        }
        assert_eq!(fs::read(&kept).unwrap(), logged);
        assert!(!kept.with_file_name("session.lock").exists());
    }

    #[test]
    fn version_3_archive_restore_and_delete_keep_the_index_as_dsh_writes_it() {
        let home = Home::new();
        for id in ["one", "two", "loose"] {
            home.session(id, json!({}), &[]);
        }
        home.session("child", json!({"origin":"side","parentSession":"one"}), &[]);
        let mut index = index_v3(&["one", "child"], &["two"]);
        index["global"]["pinnedSessionIds"] = json!(["two", "one"]);
        index["global"]["unknown"] = json!("preserved");
        home.write_index(&index);

        // `loose` has no workspace and gets none.
        for (id, archived) in [("one", json!(["one"])), ("loose", json!(["one", "loose"]))] {
            assert!(home.archive(id, true).unwrap().archived);
            index["global"]["archivedSessionIds"] = archived;
            index["global"]["pinnedSessionIds"] = json!(["two"]);
            assert_eq!(home.index(), index);
            assert_native_v3(&home.index());
        }
        // Archiving again and restoring what is not archived change nothing.
        home.archive("one", true).unwrap();
        home.archive("two", false).unwrap();
        assert_eq!(home.index(), index);
        assert!(!home.archive("one", false).unwrap().archived);
        index["global"]["archivedSessionIds"] = json!(["loose"]);
        assert_eq!(home.index(), index);
        assert_native_v3(&home.index());

        home.archive("one", true).unwrap();
        let children = ["child".to_owned()];
        let deleted = execute_batch_item_checked(
            &home.0,
            "one",
            SessionOperation::Delete,
            &children,
            true,
            || Ok(()),
        )
        .unwrap();
        assert_eq!(deleted.deleted_ids, ["child", "one"]);
        index["tables"]["workspaces"]["w1"]["sessionIds"] = json!([]);
        assert_eq!(home.index(), index);
        assert_native_v3(&home.index());

        // An environment that is gone means the index is not what DSH wrote.
        index["tables"]["environments"]
            .as_object_mut()
            .unwrap()
            .remove("e2");
        home.write_index(&index);
        assert!(home.archive("two", true).is_err());
        assert_eq!(home.index(), index);
        assert_eq!(home.list().len(), 2);
    }

    #[test]
    fn archiving_needs_the_session_released_and_creates_only_a_missing_index() {
        let home = Home::new();
        let log = home.session("held", json!({}), &[]);
        let lock = try_acquire_session_lease(log.parent().unwrap())
            .unwrap()
            .unwrap();
        for archived in [true, false] {
            let error = home.archive("held", archived).unwrap_err().to_string();
            assert!(error.contains("正在 DeepSeek Harness 中打开"), "{error}");
        }
        assert!(!home.index_path().exists());
        drop(lock);
        // A lock that cannot be checked does not count as released.
        let lock_path = log.with_file_name("session.lock");
        fs::remove_file(&lock_path).unwrap();
        std::os::unix::fs::symlink(&log, &lock_path).unwrap();
        assert!(home.archive("held", true).is_err());
        fs::remove_file(&lock_path).unwrap();
        // Neither does a link to nowhere count as a missing index.
        std::os::unix::fs::symlink("/nonexistent/fixture", home.index_path()).unwrap();
        assert!(home.archive("held", true).is_err());
        assert!(fs::symlink_metadata(home.index_path())
            .unwrap()
            .is_symlink());
        fs::remove_file(home.index_path()).unwrap();

        assert!(home.archive("held", true).unwrap().archived);
        assert!(!lock_path.exists(), "the probe leaves no lock file");
        assert_eq!(
            home.index()["global"]["archivedSessionIds"],
            json!(["held"])
        );
    }

    #[test]
    fn side_conversations_go_with_their_session_and_rewind_children_stand_alone() {
        let home = Home::new();
        let child = |origin: &str, parent: &str| json!({"origin":origin,"parentSession":parent});
        home.session("root", json!({}), &[]);
        home.session("agent", child("subagent", "root"), &[]);
        home.session("side", child("side", "agent"), &[]);
        home.session("rewind", child("rewind", "root"), &[]);
        home.session("fork", json!({"parentSession":"root","isSeeded":true}), &[]);
        home.session("future", child("future", "root"), &[]);
        let listed = |home: &Home| -> BTreeSet<String> {
            home.list().into_iter().map(|item| item.id).collect()
        };
        assert_eq!(
            listed(&home),
            ["fork", "future", "rewind", "root"]
                .map(str::to_owned)
                .into()
        );
        assert!(session_summary(&home.0, "side").is_err());

        // Another project's session of the same ID is not a side conversation.
        let elsewhere = home.0.home.join("sessions/elsewhere/side");
        fs::create_dir_all(&elsewhere).unwrap();
        let log = home.0.home.join("sessions/project/side/session.v4.jsonl");
        let header = fs::read_to_string(&log)
            .unwrap()
            .replace("\"side\",\"parent", "\"rewind\",\"parent");
        assert!(header.contains("rewind"));
        fs::write(elsewhere.join("session.v4.jsonl"), header).unwrap();
        assert!(preview_batch_item_checked(
            &home.0,
            "root",
            SessionOperation::Delete,
            true,
            || Ok(())
        )
        .is_err());
        let descendants = ["agent", "side"].map(str::to_owned);
        assert!(execute_batch_item_checked(
            &home.0,
            "root",
            SessionOperation::Delete,
            &descendants,
            true,
            || Ok(()),
        )
        .is_err());
        assert!(log.exists() && elsewhere.join("session.v4.jsonl").exists());
        fs::remove_dir_all(elsewhere.parent().unwrap()).unwrap();

        let preview =
            preview_batch_item_checked(&home.0, "root", SessionOperation::Delete, true, || Ok(()))
                .unwrap();
        assert_eq!(preview.descendants, ["agent", "side"]);
        let deleted = execute_batch_item_checked(
            &home.0,
            "root",
            SessionOperation::Delete,
            &preview.descendants,
            true,
            || Ok(()),
        )
        .unwrap();
        assert_eq!(deleted.deleted_ids, ["side", "agent", "root"]);
        assert_eq!(
            listed(&home),
            ["fork", "future", "rewind"].map(str::to_owned).into()
        );
    }

    #[test]
    fn history_and_status_of_a_fork_or_a_reopened_session_settle_with_its_closers() {
        let home = Home::new();
        let open = [
            ("turn/start", json!({"turn":1})),
            ("user/message", json!({"content":"fixture"})),
            (
                "tool/call",
                json!({"turn":1,"callId":"answered","name":"bash","arguments":"{}"}),
            ),
            (
                "tool/result",
                json!({"turn":1,"message":{"toolCallId":"answered","content":[{"type":"text","text":"ok"}]}}),
            ),
            (
                "tool/call",
                json!({"turn":1,"callId":"open","name":"bash","arguments":"{}"}),
            ),
        ];
        let closers = |reason: &str| {
            [
                (
                    "tool/result",
                    json!({"turn":1,"message":{"toolCallId":"open","isError":true,"content":[{"type":"text","text":"outcome unknown"}]},"error":{"code":"TOOL_OUTCOME_UNKNOWN"}}),
                ),
                ("turn/end", json!({"turn":1,"reason":{"kind":reason}})),
            ]
        };
        let forked = [
            &open[..],
            &[("session/end-seed", json!({"inherited":true}))],
            &closers("forked"),
        ]
        .concat();
        let reopened = [
            &open[..],
            &closers("interrupted"),
            &[("session/end-seed", json!({}))],
        ]
        .concat();
        for (id, seeded, rows) in [("forked", true, forked), ("reopened", false, reopened)] {
            let log = home.session(id, json!({"isSeeded":seeded}), &rows);
            let _lock = try_acquire_session_lease(log.parent().unwrap())
                .unwrap()
                .unwrap();
            let detail = home.detail(id);
            assert_eq!(detail.summary.status, "idle", "{id}");
            let tools: Vec<_> = detail
                .events
                .iter()
                .filter(|event| event.call_id.is_some())
                .map(|event| {
                    (
                        event.kind.as_str(),
                        event.call_id.as_deref().unwrap(),
                        event.status.as_deref().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                tools,
                [
                    ("tool_call", "answered", "completed"),
                    ("tool_result", "answered", "completed"),
                    ("tool_call", "open", "failed"),
                    ("tool_result", "open", "failed"),
                ],
                "{id}"
            );
        }
    }

    #[test]
    fn stored_images_are_read_by_digest_and_nothing_else_is() {
        let home = Home::new();
        let mut image = vec![0u8; 33];
        image[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        image[12..16].copy_from_slice(b"IHDR");
        let digest = crate::sha256_hex(&image);
        let store = home.0.home.join("attachments/v1");
        let object = store.join("objects").join(&digest[..2]).join(&digest);
        fs::create_dir_all(object.parent().unwrap()).unwrap();
        fs::write(&object, &image).unwrap();
        let block = |kind: &str, id: &str| json!({"type":kind,"attachment":{"attachmentId":id,"mediaType":"image/png","bytes":33,"width":1,"height":1,"name":"fixture.png"}});
        let attachments = |id: &str, content: Value| {
            home.session(
                id,
                json!({}),
                &[("user/message", json!({"content":content}))],
            );
            home.detail(id).events[0].user_message.clone().unwrap()
        };
        let text = json!({"type":"text","text":"fixture"});
        let message = attachments(
            "shown",
            json!([text, block("image", &format!("sha256:{digest}"))]),
        );
        assert_eq!(message.text, "fixture");
        assert_eq!(message.attachments.len(), 1);
        assert_eq!(message.attachments[0].name, "fixture.png");
        assert_eq!(message.attachments[0].reason, None);
        let request = crate::user_message::SessionAttachmentRequest {
            root_thread_id: None,
            provider: crate::services::sessions::SessionProvider::Dsh,
            session_key: "shown".into(),
            message_id: message.id.clone(),
            attachment_id: message.attachments[0].id.clone(),
        };
        let read = read_attachment(&home.0, &request).unwrap();
        assert_eq!(read.mime_type, "image/png");
        use base64::{engine::general_purpose::STANDARD, Engine};
        assert_eq!(STANDARD.decode(read.base64).unwrap(), image);

        // An object that is gone is named, not dropped.
        fs::remove_file(&object).unwrap();
        assert!(home.detail("shown").events[0]
            .user_message
            .as_ref()
            .unwrap()
            .attachments[0]
            .reason
            .is_some());
        fs::write(&object, &image).unwrap();

        // Identities DSH does not write, and a file kept verbatim.
        for (at, part) in [
            block("image", &digest),
            block("image", &format!("sha256:{}", digest.to_uppercase())),
            block("image", &format!("sha256:{}", &digest[1..])),
            block("image", &format!("sha256:{}{digest}", "../".repeat(3))),
            block("file", &format!("sha256:{digest}")),
        ]
        .into_iter()
        .enumerate()
        {
            let message = attachments(&format!("ignored-{at}"), json!([text, part]));
            assert!(message.attachments.is_empty(), "{part}");
        }
    }
}
