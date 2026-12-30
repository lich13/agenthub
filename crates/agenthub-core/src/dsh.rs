//! Offline cleanup of the standard DeepSeek Harness file store.
pub mod notifications;
pub mod sessions;
use crate::{
    archive::HiddenThreadItemResult,
    file_stamp::{open_regular_nofollow, FileStamp},
    session_delete::Outcome,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
#[cfg(test)]
use std::fs::OpenOptions;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

const INDEX_LIMIT: u64 = 16 * 1024 * 1024;
const HEADER_LIMIT: u64 = 1024 * 1024;
/// Shared directory next to the project directories, not a project itself.
const RESUME_PINS: &str = "resume-pins";

#[derive(Clone, Debug)]
pub struct DshPaths {
    pub home: PathBuf,
}
impl DshPaths {
    pub fn default_for_user() -> Result<Self> {
        Ok(Self {
            home: crate::platform::provider_root("DSH_HOME", ".dsh")?,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DshArchiveCandidate {
    pub id: String,
    pub archive_id: String,
    pub parent_id: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DshArchiveDeletePlan {
    pub candidates: Vec<DshArchiveCandidate>,
    pub issues: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct DshArchiveSelection {
    pub id: String,
    pub archive_id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct DshArchiveDeleteRequest {
    pub confirmed: bool,
    pub targets: Vec<DshArchiveSelection>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DshArchiveDeleteResult {
    pub items: Vec<HiddenThreadItemResult>,
    pub deleted_threads: usize,
    pub deleted_bytes: u64,
}

/// Where DSH says a session came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    /// An ordinary session, a fork, or the rewind child that took its
    /// source's place.
    Main,
    /// A subagent or a side conversation: DSH hides it, and it is deleted
    /// with the session it names as its parent.
    Child(Option<String>),
    /// A kind this version does not know. Readers show it like an ordinary
    /// session; a cleanup leaves it alone.
    Unknown,
}

pub(super) fn origin(header: &Value) -> Origin {
    match header.get("origin").map(Value::as_str) {
        None | Some(Some("rewind")) => Origin::Main,
        Some(Some("subagent" | "side")) => Origin::Child(
            header["parentSession"]
                .as_str()
                .filter(|parent| valid_id(parent).is_ok())
                .map(str::to_owned),
        ),
        Some(_) => Origin::Unknown,
    }
}

/// The archive list as far as a reader needs it.
#[derive(Clone, Debug, Default)]
pub(super) struct Archived {
    pub ids: BTreeSet<String>,
    /// Why the list may be wrong, for the sessions shown with it.
    pub warning: Option<&'static str>,
}

struct Registry {
    path: PathBuf,
    bytes: Vec<u8>,
    value: Value,
    archived: BTreeSet<String>,
    stamp: FileStamp,
}
#[derive(Default)]
struct Session {
    directories: Vec<PathBuf>,
    stamps: Vec<(PathBuf, FileStamp)>,
    parent: Option<String>,
    reason: Option<String>,
}
struct Inventory {
    registry: Option<Registry>,
    sessions: BTreeMap<String, Session>,
    plan: DshArchiveDeletePlan,
}

fn file_stamp(path: &Path) -> Result<FileStamp> {
    let meta = fs::symlink_metadata(path)?;
    let _ = meta.modified()?;
    Ok(FileStamp::from_metadata(&meta))
}

fn valid_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "不支持的 DSH 线程身份"
    );
    Ok(())
}

fn directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_dir() && !meta.file_type().is_symlink(),
                "DSH 存储目录不可核验"
            );
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => anyhow::bail!("无法读取 DSH 存储目录"),
    }
}

fn regular_file(path: &Path) -> Result<File> {
    open_regular_nofollow(path).context("无法读取 DSH 文件")
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    regular_file(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "DSH 索引或配置超出读取上限");
    Ok(bytes)
}

fn standard_layout(paths: &DshPaths) -> Result<()> {
    // User overlays are data, never executable YAML. A storage override requires
    // an explicit future adapter; do not guess another backend's ownership.
    let mut configs = vec![paths.home.join("cordis.patch.yml")];
    for legacy in ["config.yaml", "settings.yaml"] {
        ensure!(
            !paths.home.join(legacy).try_exists()?,
            "DSH 旧版自定义配置暂不支持归档清理"
        );
    }
    let profiles = paths.home.join("profiles");
    if directory(&profiles)? {
        for entry in fs::read_dir(&profiles)? {
            let entry = entry?;
            if entry.file_type()?.is_symlink() {
                anyhow::bail!("DSH profile 目录不可核验");
            }
            if entry.file_type()?.is_dir() {
                configs.push(entry.path().join("cordis.patch.yml"));
            }
        }
    }
    for path in configs {
        if !path.try_exists()? {
            continue;
        }
        let bytes = read_bounded(&path, HEADER_LIMIT)?;
        let text = std::str::from_utf8(&bytes).context("DSH 配置不是 UTF-8")?;
        ensure!(
            !text
                .lines()
                .map(str::trim)
                .filter(|line| !line.starts_with('#'))
                .any(|line| {
                    [
                        "session-persistence",
                        "storage-",
                        "session-query-sqlite",
                        "session-projection-cache",
                    ]
                    .iter()
                    .any(|key| line.contains(key))
                }),
            "DSH 自定义持久化后端暂不支持归档清理"
        );
    }
    Ok(())
}

fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The archived sessions an index names, whatever its version.
fn archived_ids(index: &Value) -> Result<BTreeSet<String>> {
    let global = index["global"].as_object().context("DSH 归档索引损坏")?;
    let Some(ids) = global.get("archivedSessionIds") else {
        return Ok(BTreeSet::new());
    };
    ids.as_array()
        .context("DSH 归档名单损坏")?
        .iter()
        .map(|id| {
            let id = id.as_str().context("DSH 归档线程身份损坏")?;
            valid_id(id)?;
            Ok(id.to_owned())
        })
        .collect()
}

/// Reads the archive list for display and notifications. An index of another
/// version or layout still answers; one that cannot be read costs the
/// archived state, never the sessions themselves. Writers use [`registry`].
fn archive_index(paths: &DshPaths) -> PathBuf {
    paths.home.join("storages/workspace.json")
}

pub(super) fn archived(paths: &DshPaths) -> Archived {
    let path = archive_index(paths);
    if missing(&path) {
        return Archived::default();
    }
    let ids = read_bounded(&path, INDEX_LIMIT)
        .and_then(|bytes| Ok(serde_json::from_slice::<Value>(&bytes)?))
        .and_then(|index| archived_ids(&index));
    match ids {
        Ok(ids) => Archived { ids, warning: None },
        Err(_) => Archived {
            warning: Some("DSH 归档索引无法识别，归档状态可能不准确"),
            ..Archived::default()
        },
    }
}

/// The archive list of an index that also passed the checks of [`registry`].
fn archived_for_change(paths: &DshPaths) -> Result<Archived> {
    Ok(Archived {
        ids: registry(paths)?
            .map(|index| index.archived)
            .unwrap_or_default(),
        warning: None,
    })
}

/// Reads the index for a change or a cleanup, which only happens on a layout
/// and version whose rules are known.
fn registry(paths: &DshPaths) -> Result<Option<Registry>> {
    ensure!(paths.home.is_absolute(), "DSH_HOME 必须是绝对路径");
    if !directory(&paths.home)? {
        return Ok(None);
    }
    standard_layout(paths)?;
    let storages = paths.home.join("storages");
    if !directory(&storages)? {
        return Ok(None);
    }
    let path = storages.join("workspace.json");
    if missing(&path) {
        return Ok(None);
    }
    let stamp = file_stamp(&path)?;
    let bytes = read_bounded(&path, INDEX_LIMIT)?;
    ensure!(stamp == file_stamp(&path)?, "DSH 归档索引正在变化，请重试");
    let value: Value = serde_json::from_slice(&bytes).context("DSH 归档索引损坏")?;
    let version = value.pointer("/unit/version").and_then(Value::as_u64);
    ensure!(
        value.pointer("/unit/name").and_then(Value::as_str) == Some("workspace")
            && matches!(version, Some(2 | 3)),
        "不支持的 DSH 归档索引格式"
    );
    ensure!(
        value
            .pointer("/global/pendingMutation")
            .is_none_or(Value::is_null),
        "DSH 工作区变更未完成，请先在 DSH 中恢复后重试"
    );
    let archived = archived_ids(&value)?;
    let workspaces = value
        .pointer("/tables/workspaces")
        .and_then(Value::as_object)
        .context("DSH 工作区索引损坏")?;
    let valid_references = |rows: &Value| {
        rows.as_array().is_some_and(|rows| {
            rows.iter()
                .all(|v| v.as_str().is_some_and(|id| valid_id(id).is_ok()))
        })
    };
    ensure!(
        value
            .pointer("/global/pinnedSessionIds")
            .is_none_or(valid_references),
        "DSH 置顶索引损坏"
    );
    for row in workspaces.values() {
        ensure!(
            row.get("sessionIds").is_some_and(valid_references),
            "DSH 工作区线程索引损坏"
        );
        // Version 3 keeps the directories of a workspace in its environment.
        ensure!(
            version == Some(2)
                || row["defaultEnvironmentId"]
                    .as_str()
                    .is_some_and(|id| value["tables"]["environments"].get(id).is_some()),
            "DSH 工作区环境索引损坏"
        );
    }
    Ok(Some(Registry {
        path,
        bytes,
        value,
        archived,
        stamp,
    }))
}

/// Reads a log through all of its frames when it is compressed.
fn log_reader(file: File, compressed: bool) -> Result<Box<dyn Read>> {
    Ok(if compressed {
        Box::new(zstd::stream::read::Decoder::new(file)?)
    } else {
        Box::new(file)
    })
}

fn first_line(path: &Path, compressed: bool) -> Result<Vec<u8>> {
    let reader = log_reader(regular_file(path)?, compressed)?;
    let mut line = Vec::new();
    BufReader::new(reader.take(HEADER_LIMIT + 1)).read_until(b'\n', &mut line)?;
    Ok(line)
}

fn header(path: &Path, compressed: bool, id: &str) -> Result<Option<String>> {
    let line = first_line(path, compressed)?;
    ensure!(
        line.len() as u64 <= HEADER_LIMIT && line.ends_with(b"\n"),
        "DSH 会话头不完整或过大"
    );
    let value: Value = serde_json::from_slice(&line).context("DSH 会话头损坏")?;
    ensure!(
        value["type"] == "session"
            && value["id"] == id
            && value["version"]
                .as_u64()
                .is_some_and(|v| (1..=4).contains(&v)),
        "不支持或不匹配的 DSH 会话身份"
    );
    match origin(&value) {
        Origin::Main => Ok(None),
        Origin::Child(parent) => parent.context("DSH 子线程缺少父线程身份").map(Some),
        Origin::Unknown => anyhow::bail!("无法确认 DSH 会话来源"),
    }
}

fn session(path: &Path, id: &str) -> Result<Option<String>> {
    let mut generations = Vec::new();
    for entry in fs::read_dir(path)? {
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
            } else if name.ends_with(".jsonl") || name.ends_with(".zstd") {
                anyhow::bail!("不支持的 DSH 会话文件格式");
            }
        } else if name.ends_with(".jsonl") || name.ends_with(".zstd") {
            anyhow::bail!("不支持的 DSH 会话文件格式");
        }
    }
    generations.sort_by_key(|g| g.0);
    let Some((version, compressed, path)) = generations.pop() else {
        return Ok(None); // Header-only/partially removed directories still have exact ownership.
    };
    ensure!(version <= 4, "不支持的 DSH 会话格式");
    ensure!(
        !generations.iter().any(|g| g.0 == version),
        "DSH 会话存在冲突的存储格式"
    );
    header(&path, compressed, id)
}

fn inventory(paths: &DshPaths) -> Result<Inventory> {
    let registry = registry(paths)?;
    let mut sessions = BTreeMap::<String, Session>::new();
    let mut plan = DshArchiveDeletePlan::default();
    let Some(index) = &registry else {
        return Ok(Inventory {
            registry,
            sessions,
            plan,
        });
    };
    let root = paths.home.join("sessions");
    if directory(&root)? {
        for project in fs::read_dir(&root)? {
            let project = project?;
            if project.file_name() == RESUME_PINS {
                continue;
            }
            if project.file_type()?.is_symlink() {
                anyhow::bail!("DSH 会话项目目录包含链接，无法核验归档范围");
            }
            if !project.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(project.path())? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(id) = name.to_str().filter(|id| valid_id(id).is_ok()) else {
                    continue;
                };
                let ty = entry.file_type()?;
                if !ty.is_dir() && !ty.is_symlink() {
                    continue;
                }
                let found = sessions.entry(id.into()).or_default();
                found.directories.push(entry.path());
                found
                    .stamps
                    .push((entry.path(), file_stamp(&entry.path())?));
                if ty.is_symlink() {
                    continue;
                } // A selected link is unlinked, never followed.
                for file in fs::read_dir(entry.path())? {
                    let file = file?;
                    if file.file_name().to_string_lossy().starts_with("session.") {
                        found.stamps.push((file.path(), file_stamp(&file.path())?));
                    }
                }
                match session(&entry.path(), id) {
                    Ok(parent) => {
                        if found.directories.len() > 1 && found.parent != parent {
                            found.reason = Some("DSH 同一身份的父子关系冲突".into());
                        } else {
                            found.parent = parent;
                        }
                    }
                    Err(error) => {
                        found.reason = Some(error.to_string());
                        plan.issues
                            .push(format!("{id}：无法确认会话头或子线程归属"));
                    }
                }
            }
        }
    }
    let mut selected: BTreeMap<String, String> = index
        .archived
        .iter()
        .map(|id| (id.clone(), id.clone()))
        .collect();
    loop {
        let next: Vec<_> = sessions
            .iter()
            .filter(|(id, s)| {
                !selected.contains_key(*id)
                    && s.reason.is_none()
                    && s.parent.as_ref().is_some_and(|p| selected.contains_key(p))
            })
            .map(|(id, s)| (id.clone(), selected[s.parent.as_ref().unwrap()].clone()))
            .collect();
        if next.is_empty() {
            break;
        }
        selected.extend(next);
    }
    plan.candidates = selected
        .into_iter()
        .map(|(id, archive_id)| {
            let s = sessions.get(&id);
            DshArchiveCandidate {
                archive_id,
                parent_id: s.and_then(|s| s.parent.clone()),
                reason: s.and_then(|s| s.reason.clone()),
                id,
            }
        })
        .collect();
    plan.issues.sort();
    plan.issues.dedup();
    Ok(Inventory {
        registry,
        sessions,
        plan,
    })
}

pub(crate) fn preview_with_bytes(
    paths: &DshPaths,
) -> Result<(DshArchiveDeletePlan, BTreeMap<String, u64>)> {
    let inv = inventory(paths)?;
    let mut sizes = BTreeMap::new();
    let cache_dir = paths.home.join("storages/session_projcache/sessions");
    for candidate in &inv.plan.candidates {
        let mut target_paths = Vec::new();
        if let Some(session) = inv.sessions.get(&candidate.id) {
            target_paths.extend(session.directories.iter().cloned());
        }
        let cache_file = cache_dir.join(format!("{}.json", candidate.id));
        if cache_file.exists() {
            target_paths.push(cache_file);
        }
        let (_, bytes) = crate::session_delete::size(&target_paths);
        sizes.insert(candidate.id.clone(), bytes);
    }
    Ok((inv.plan, sizes))
}

fn dsh_command(command: &str) -> bool {
    let command = command.trim();
    let mut words = command.split_whitespace();
    let program = words
        .next()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if matches!(
        program,
        "sh" | "bash" | "zsh" | "fish" | "python" | "python3"
    ) {
        return false;
    }
    if command.contains("DeepSeek Harness.app/Contents/") {
        return true;
    }
    matches!(program, "dsh" | "deepseek-harness" | "DeepSeekHarness")
        || (matches!(program, "node" | "bun")
            && words.any(|s| {
                s.contains("/@deepseek-ai/dsh/")
                    || s.contains("/@deepseek-ai/cli/")
                    || s.contains("/deepseek-harness/")
                    || s.contains("/dsh/node_modules/")
            }))
}

/// `ps` selection for the stop gate. A Linux service that does not run as root
/// manages only its own account's DSH data, so another account's DSH must not
/// block it; every other service keeps the machine-wide view.
fn dsh_process_listing_args(linux: bool, euid: u32) -> Vec<String> {
    if linux && euid != 0 {
        let account = euid.to_string();
        ["-ww", "-u", account.as_str(), "-o", "command="]
            .map(str::to_owned)
            .to_vec()
    } else {
        ["-ww", "-axo", "command="].map(str::to_owned).to_vec()
    }
}

pub(super) fn ensure_no_running_dsh_process(
    check_err: &'static str,
    running_err: &'static str,
) -> Result<()> {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    let euid = unsafe { libc::geteuid() };
    let output = Command::new("/bin/ps")
        .env("LC_ALL", "C")
        .args(dsh_process_listing_args(cfg!(target_os = "linux"), euid))
        .output()
        .context(check_err)?;
    ensure!(output.status.success(), "{check_err}");
    let output = String::from_utf8_lossy(&output.stdout);
    ensure!(!output.lines().any(dsh_command), "{running_err}");
    Ok(())
}

fn require_stopped() -> Result<()> {
    ensure_no_running_dsh_process(
        "无法核验 DSH 运行状态",
        "请先退出当前机器的 DSH，再清理归档线程",
    )
}

fn unchanged(index: &Registry) -> Result<()> {
    let storages = index.path.parent().context("DSH 索引目录不可核验")?;
    ensure!(
        directory(storages)? && directory(storages.parent().context("DSH 数据目录不可核验")?)?,
        "DSH 数据目录已变化"
    );
    ensure!(
        file_stamp(&index.path)? == index.stamp
            && read_bounded(&index.path, INDEX_LIMIT)? == index.bytes,
        "DSH 归档索引已被修改，请重新预览"
    );
    Ok(())
}

fn remove_references(value: &mut Value, ids: &BTreeSet<String>) {
    fn filter(value: Option<&mut Value>, ids: &BTreeSet<String>) {
        if let Some(rows) = value.and_then(Value::as_array_mut) {
            rows.retain(|v| v.as_str().is_none_or(|id| !ids.contains(id)));
        }
    }
    filter(value.pointer_mut("/global/archivedSessionIds"), ids);
    filter(value.pointer_mut("/global/pinnedSessionIds"), ids);
    if let Some(workspaces) = value
        .pointer_mut("/tables/workspaces")
        .and_then(Value::as_object_mut)
    {
        for workspace in workspaces.values_mut() {
            filter(workspace.get_mut("sessionIds"), ids);
        }
    }
}

fn save_registry(
    index: &Registry,
    value: &Value,
    check_stopped: &impl Fn() -> Result<()>,
) -> Result<()> {
    if value == &index.value {
        return Ok(());
    }
    let perms = fs::metadata(&index.path)?.permissions();
    crate::session_delete::atomic_replace_file(
        &index.path,
        "agenthub-index",
        None,
        Some(perms),
        |file| {
            serde_json::to_writer(&mut *file, value)?;
            file.write_all(b"\n")?;
            Ok(())
        },
        || {
            check_stopped()?;
            unchanged(index)
        },
    )
}

/// Removes the entries of a shared directory that belong to one session.
fn remove_entries(
    directory_path: &Path,
    owned: impl Fn(&str) -> bool,
    outcome: &mut Outcome,
) -> Result<bool> {
    if !directory(directory_path)? {
        return Ok(true);
    }
    for entry in fs::read_dir(directory_path)? {
        let entry = entry?;
        if owned(&entry.file_name().to_string_lossy()) && !outcome.remove_strict(&entry.path()) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn remove_cache(paths: &DshPaths, id: &str, outcome: &mut Outcome) -> Result<bool> {
    let root = paths.home.join("storages/session_projcache");
    if !directory(&root)? {
        return Ok(true);
    }
    let name = format!("{id}.json");
    let backup = format!("{name}.bak.");
    remove_entries(
        &root.join("sessions"),
        |entry| {
            entry == name
                || entry
                    .strip_prefix(&backup)
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        },
        outcome,
    )
}

fn remove_pins(paths: &DshPaths, id: &str, outcome: &mut Outcome) -> Result<bool> {
    let prefix = format!("{id}.");
    remove_entries(
        &paths.home.join("sessions").join(RESUME_PINS),
        |entry| entry == id || entry.starts_with(&prefix),
        outcome,
    )
}

fn remove_directory(path: &Path, outcome: &mut Outcome) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    if meta.file_type().is_symlink() {
        return Ok(outcome.remove_strict(path));
    }
    let mut headers = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("session.v") {
            headers.push(entry.path());
        } else if !outcome.remove_strict(&entry.path()) {
            return Ok(false);
        }
    }
    for header in headers {
        if !outcome.remove_strict(&header) {
            return Ok(false);
        }
    }
    let before = outcome.residuals.len();
    outcome.attempt(path, || Ok(fs::remove_dir(path)?));
    Ok(outcome.residuals.len() == before)
}

/// Removes everything one session owns, and reports whether nothing is left.
/// The directory that identifies the session goes last: after a failure the
/// next attempt still finds it.
fn remove_session<'a>(
    paths: &DshPaths,
    id: &str,
    directories: impl IntoIterator<Item = &'a Path>,
    outcome: &mut Outcome,
) -> bool {
    let shared = [
        ("投影缓存", remove_cache as fn(_, _, &mut _) -> _),
        ("恢复标记", remove_pins),
    ];
    for (name, remove) in shared {
        match remove(paths, id, outcome) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(error) => {
                outcome.residuals.push(format!("{name}：{error}"));
                return false;
            }
        }
    }
    directories.into_iter().all(|path| {
        remove_directory(path, outcome).unwrap_or_else(|error| {
            outcome
                .residuals
                .push(format!("{}: {error}", path.display()));
            false
        })
    })
}

/// Orders sessions so that each one follows all of its descendants. A session
/// whose descendant could not be removed has to stay: it is the only link
/// from the root to that descendant.
fn leaf_first<'a>(ids: &mut [String], parent_of: impl Fn(&str) -> Option<&'a str>) {
    ids.sort_by_cached_key(|id| {
        let mut ancestors = BTreeSet::new();
        let mut parent = parent_of(id);
        while let Some(id) = parent.filter(|id| ancestors.insert(*id)) {
            parent = parent_of(id);
        }
        (std::cmp::Reverse(ancestors.len()), id.clone())
    });
}

pub(crate) fn execute(
    paths: &DshPaths,
    request: DshArchiveDeleteRequest,
) -> Result<DshArchiveDeleteResult> {
    execute_checked(paths, request, require_stopped)
}

fn execute_checked(
    paths: &DshPaths,
    request: DshArchiveDeleteRequest,
    check_stopped: impl Fn() -> Result<()>,
) -> Result<DshArchiveDeleteResult> {
    ensure!(request.confirmed, "DSH 归档清理需要确认");
    let mut targets = BTreeMap::new();
    for target in request.targets {
        valid_id(&target.id)?;
        valid_id(&target.archive_id)?;
        if let Some(previous) = targets.insert(target.id, target.archive_id.clone()) {
            ensure!(
                previous == target.archive_id,
                "DSH 归档身份冲突，请重新预览"
            );
        }
    }
    check_stopped()?;
    let inventory = inventory(paths)?;
    let mut result = DshArchiveDeleteResult::default();
    let Some(index) = inventory.registry else {
        result.items = targets
            .into_keys()
            .map(|id| HiddenThreadItemResult {
                id,
                status: "skipped".into(),
                reason: Some("未发现 DSH 归档索引".into()),
                residuals: vec![],
            })
            .collect();
        return Ok(result);
    };
    let allowed: BTreeMap<_, _> = inventory
        .plan
        .candidates
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let mut children = BTreeMap::<&str, Vec<&str>>::new();
    for candidate in &inventory.plan.candidates {
        if let Some(parent) = &candidate.parent_id {
            children.entry(parent).or_default().push(&candidate.id);
        }
    }
    let mut ordered: Vec<_> = targets.keys().cloned().collect();
    leaf_first(&mut ordered, |id| {
        inventory.sessions.get(id)?.parent.as_deref()
    });
    let mut deleted = BTreeSet::new();
    let mut stopped = None;
    for id in ordered {
        let archive_id = &targets[&id];
        let mut item = HiddenThreadItemResult {
            id: id.clone(),
            status: "skipped".into(),
            reason: None,
            residuals: vec![],
        };
        if stopped.is_none() {
            if let Err(error) = check_stopped().and_then(|_| unchanged(&index)) {
                stopped = Some(error.to_string());
            }
        }
        if let Some(reason) = &stopped {
            item.reason = Some(reason.clone());
        } else if let Some(candidate) = allowed
            .get(id.as_str())
            .filter(|c| &c.archive_id == archive_id)
        {
            // A child that failed, changed, or appeared after the preview.
            let child_left = children
                .get(id.as_str())
                .is_some_and(|children| children.iter().any(|child| !deleted.contains(*child)));
            if let Some(reason) = &candidate.reason {
                item.status = "failed".into();
                item.reason = Some(reason.clone());
            } else if child_left {
                item.status = "failed".into();
                item.reason = Some("仍有未确认或未清理的子线程，请重新预览后重试".into());
            } else {
                let mut outcome = Outcome::default();
                let session = inventory.sessions.get(&id);
                let changed = session.is_some_and(|session| {
                    session.stamps.iter().any(|(path, stamp)| {
                        file_stamp(path).is_ok_and(|current| &current != stamp)
                            || !crate::session_delete::within(&paths.home, path)
                    })
                });
                if changed {
                    item.reason = Some("DSH 会话已被修改，请退出 DSH 后重新预览".into());
                    result.items.push(item);
                    continue;
                }
                let directories = session
                    .into_iter()
                    .flat_map(|session| &session.directories)
                    .map(PathBuf::as_path);
                remove_session(paths, &id, directories, &mut outcome);
                outcome.finish();
                result.deleted_bytes += outcome.bytes;
                if outcome.residuals.is_empty() {
                    item.status = "deleted".into();
                    deleted.insert(id);
                } else {
                    item.status = "failed".into();
                    item.reason = Some("部分 DSH 线程数据未清理，请重试".into());
                    item.residuals = outcome.residuals;
                }
            }
        } else {
            item.reason = Some("线程已恢复或不再属于本次归档范围".into());
        }
        result.items.push(item);
    }
    let mut value = index.value.clone();
    remove_references(&mut value, &deleted);
    if let Err(error) = save_registry(&index, &value, &check_stopped) {
        for item in result.items.iter_mut().filter(|i| deleted.contains(&i.id)) {
            item.status = "failed".into();
            item.reason = Some("DSH 归档索引未清理，请重新预览后重试".into());
            item.residuals.push(error.to_string());
        }
    }
    result.deleted_threads = result
        .items
        .iter()
        .filter(|i| i.status == "deleted")
        .count();
    Ok(result)
}

#[cfg(test)]
mod tests;
