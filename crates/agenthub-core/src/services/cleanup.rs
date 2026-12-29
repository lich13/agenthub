use std::collections::BTreeMap;

use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};

use crate::{
    archive, codex::CodexPaths, native_probe::NativeProvider, pi::sessions::DeleteBatch as PiBatch,
};

pub const UNIFIED_CLEANUP_CONFIRMATION_MESSAGE: &str = "unified thread cleanup must be confirmed";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CleanupScope {
    CodexArchived,
    CodexHidden,
    AntigravityArchived,
    DshArchived,
    ClaudeEmpty,
    GrokEmpty,
    PiEmpty,
}

impl CleanupScope {
    /// In the order they are listed and executed.
    const ALL: [Self; 7] = [
        Self::CodexArchived,
        Self::CodexHidden,
        Self::AntigravityArchived,
        Self::DshArchived,
        Self::ClaudeEmpty,
        Self::GrokEmpty,
        Self::PiEmpty,
    ];

    /// The scopes an App before v2.1.44 lists. Such an App selects every
    /// deletable scope a preview returns, so a scope it cannot show would be
    /// deleted without the user seeing it.
    fn legacy() -> &'static [Self] {
        &Self::ALL[..6]
    }

    fn meta(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::CodexArchived => ("codex_archived", "codex", "Codex 已归档线程"),
            Self::CodexHidden => ("codex_hidden", "codex", "Codex 隐藏线程"),
            Self::AntigravityArchived => (
                "antigravity_archived",
                "antigravity",
                "Antigravity 已归档与孤立子会话",
            ),
            Self::DshArchived => ("dsh_archived", "dsh", "DeepSeek Harness 已归档线程"),
            Self::ClaudeEmpty => ("claude_empty", "claude", "Claude Code 空残余会话"),
            Self::GrokEmpty => ("grok_empty", "grok", "Grok Build 空残余会话"),
            Self::PiEmpty => ("pi_empty", "pi", "Pi 空残余会话"),
        }
    }

    fn parse(name: &str) -> Result<Self> {
        match Self::ALL.into_iter().find(|scope| scope.meta().0 == name) {
            Some(scope) => Ok(scope),
            None => bail!("未知的清理范围：{name}"),
        }
    }

    /// Whose notification state goes with the deleted sessions.
    fn native_provider(self) -> Option<NativeProvider> {
        match self {
            Self::CodexArchived | Self::CodexHidden => None,
            Self::AntigravityArchived => Some(NativeProvider::Antigravity),
            Self::DshArchived => Some(NativeProvider::Dsh),
            Self::ClaudeEmpty => Some(NativeProvider::Claude),
            Self::GrokEmpty => Some(NativeProvider::Grok),
            Self::PiEmpty => Some(NativeProvider::Pi),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UnifiedCleanupPaths {
    pub codex: CodexPaths,
    pub antigravity: crate::antigravity::sessions::AntigravityPaths,
    pub dsh: crate::dsh::DshPaths,
    pub claude: crate::claude::ClaudePaths,
    pub grok: crate::grok::GrokPaths,
    pub pi: crate::pi::PiPaths,
}

impl UnifiedCleanupPaths {
    pub fn default_for_codex(codex: CodexPaths) -> Result<Self> {
        Ok(Self {
            codex,
            antigravity: crate::antigravity::sessions::AntigravityPaths::default_for_user()?,
            dsh: crate::dsh::DshPaths::default_for_user()?,
            claude: crate::claude::ClaudePaths::default_for_user()?,
            grok: crate::grok::GrokPaths::default_for_user()?,
            pi: crate::pi::PiPaths::default_for_user()?,
        })
    }

    /// Every provider root below `root`.
    #[cfg(test)]
    pub(crate) fn isolated(root: &std::path::Path) -> Self {
        Self {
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedCleanupCandidate {
    pub id: String,
    pub title: String,
    pub estimated_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    pub blocked_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedCleanupTargetSelection {
    pub scope: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedCleanupScopePlan {
    pub scope: String,
    pub provider: String,
    pub label: String,
    pub supported: bool,
    pub scanned: bool,
    pub unavailable_reason: Option<String>,
    pub candidate_count: usize,
    pub deletable_count: usize,
    pub estimated_bytes: u64,
    pub candidates: Vec<UnifiedCleanupCandidate>,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedCleanupPlan {
    pub total_candidates: usize,
    pub total_deletable: usize,
    pub total_estimated_bytes: u64,
    pub scopes: Vec<UnifiedCleanupScopePlan>,
}

/// Optional filter of `cleanup.unifiedDryRun`. Without `scopes` the preview
/// keeps to the scopes Apps before v2.1.44 list; newer Apps name every scope
/// they show. Services before v2.1.44 ignore the request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnifiedCleanupDryRunRequest {
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedCleanupExecuteRequest {
    pub confirmed: bool,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub targets: Vec<UnifiedCleanupTargetSelection>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedCleanupScopeResult {
    pub scope: String,
    pub provider: String,
    pub label: String,
    pub deleted_count: usize,
    pub skipped_count: usize,
    pub failed_count: usize,
    pub deleted_bytes: u64,
    pub residuals: Vec<String>,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedCleanupResult {
    pub deleted_count: usize,
    pub skipped_count: usize,
    pub failed_count: usize,
    pub deleted_bytes: u64,
    pub scopes: Vec<UnifiedCleanupScopeResult>,
}

fn candidate(
    id: String,
    title: String,
    estimated_bytes: u64,
    fingerprint: Option<String>,
    blocked_reason: Option<String>,
) -> UnifiedCleanupCandidate {
    UnifiedCleanupCandidate {
        title: if title.trim().is_empty() {
            id.clone()
        } else {
            title
        },
        id,
        estimated_bytes,
        fingerprint,
        blocked_reason,
    }
}

/// The empty, inactive sessions of one `*Empty` scope.
fn empty_sessions(
    paths: &UnifiedCleanupPaths,
    scope: CleanupScope,
    pi: &mut PiBatch,
) -> Result<Vec<UnifiedCleanupCandidate>> {
    let empty =
        |id, title, fingerprint, bytes| candidate(id, title, bytes, Some(fingerprint), None);
    Ok(match scope {
        CleanupScope::ClaudeEmpty => crate::claude::find_empty_inactive_sessions(&paths.claude)?
            .into_iter()
            .map(|(s, fp, bytes)| empty(s.session_key, s.title, fp, bytes))
            .collect(),
        CleanupScope::GrokEmpty => crate::grok::find_empty_inactive_sessions(&paths.grok)?
            .into_iter()
            .map(|(s, fp, bytes)| empty(s.id, s.title, fp, bytes))
            .collect(),
        _ => pi
            .empty_sessions()?
            .into_iter()
            .map(|(s, fp, bytes)| empty(s.session_key, s.title, fp, bytes))
            .collect(),
    })
}

/// Everything one scope could delete now, and what kept it from looking further.
fn scope_candidates(
    paths: &UnifiedCleanupPaths,
    scope: CleanupScope,
) -> Result<(Vec<UnifiedCleanupCandidate>, Vec<String>)> {
    let candidates = match scope {
        // The hidden scan is paged by its own action.
        CleanupScope::CodexHidden => Vec::new(),
        CleanupScope::CodexArchived => {
            let threads = archive::list_archived_threads(&paths.codex)?;
            let ids = threads.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
            let sizes = crate::selected_codex::tree::estimate_bytes_batch(&paths.codex, &ids);
            threads
                .into_iter()
                .map(|c| {
                    let bytes = sizes.get(&c.id).copied().unwrap_or(0);
                    candidate(c.id, c.title, bytes, c.fingerprint, None)
                })
                .collect()
        }
        CleanupScope::AntigravityArchived => {
            crate::antigravity::sessions::preview_unified_cleanup_candidates(&paths.antigravity)?
                .into_iter()
                .map(|c| candidate(c.id, c.title, c.bytes, c.fingerprint, c.blocked_reason))
                .collect()
        }
        CleanupScope::DshArchived => {
            let (plan, sizes) = crate::dsh::preview_with_bytes(&paths.dsh)?;
            let candidates = plan
                .candidates
                .into_iter()
                .map(|c| {
                    let bytes = sizes.get(&c.id).copied().unwrap_or(0);
                    let title = match &c.parent_id {
                        Some(parent) => format!("{} (子会话 ← {parent})", c.id),
                        None => c.id.clone(),
                    };
                    candidate(c.id, title, bytes, Some(c.archive_id), c.reason)
                })
                .collect();
            return Ok((candidates, plan.issues));
        }
        CleanupScope::ClaudeEmpty | CleanupScope::GrokEmpty | CleanupScope::PiEmpty => {
            empty_sessions(paths, scope, &mut PiBatch::new(&paths.pi))?
        }
    };
    Ok((candidates, Vec::new()))
}

fn dry_run_single_scope(
    paths: &UnifiedCleanupPaths,
    kind: CleanupScope,
) -> UnifiedCleanupScopePlan {
    let (scope, provider, label) = kind.meta();
    let (candidates, issues) =
        scope_candidates(paths, kind).unwrap_or_else(|error| (Vec::new(), vec![error.to_string()]));
    let deletable = || candidates.iter().filter(|c| c.blocked_reason.is_none());
    UnifiedCleanupScopePlan {
        scope: scope.to_owned(),
        provider: provider.to_owned(),
        label: label.to_owned(),
        supported: true,
        scanned: kind != CleanupScope::CodexHidden,
        unavailable_reason: None,
        candidate_count: candidates.len(),
        deletable_count: deletable().count(),
        estimated_bytes: deletable().fold(0, |sum, c| sum.saturating_add(c.estimated_bytes)),
        candidates,
        issues,
    }
}

/// Without names a preview covers the scopes every App lists.
fn requested_scopes(request: &UnifiedCleanupDryRunRequest) -> Result<Vec<CleanupScope>> {
    let Some(names) = &request.scopes else {
        return Ok(CleanupScope::legacy().to_vec());
    };
    let mut scopes = names
        .iter()
        .map(|name| CleanupScope::parse(name))
        .collect::<Result<Vec<_>>>()?;
    scopes.sort();
    scopes.dedup();
    Ok(scopes)
}

pub fn dry_run_unified_with_capability(
    paths: &UnifiedCleanupPaths,
    request: &UnifiedCleanupDryRunRequest,
) -> Result<UnifiedCleanupPlan> {
    let mut plan = UnifiedCleanupPlan::default();
    for scope in requested_scopes(request)? {
        let item = dry_run_single_scope(paths, scope);
        plan.total_candidates += item.candidate_count;
        plan.total_deletable += item.deletable_count;
        plan.total_estimated_bytes = plan
            .total_estimated_bytes
            .saturating_add(item.estimated_bytes);
        plan.scopes.push(item);
    }
    Ok(plan)
}

fn validate_unified_target_id(scope: CleanupScope, id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.trim() == id
            && !id.contains('\0')
            && !id.contains('\\')
            && !id.starts_with('/')
            && !id
                .split('/')
                .any(|seg| seg.is_empty() || seg == "." || seg == ".."),
        "清理目标 ID 格式越界或非法: {id}"
    );
    match scope {
        CleanupScope::ClaudeEmpty => ensure!(
            id.starts_with("claude:")
                && id.len() == 71
                && id[7..].bytes().all(|c| c.is_ascii_hexdigit()),
            "Claude 清理目标键格式非法: {id}"
        ),
        CleanupScope::PiEmpty => ensure!(
            crate::pi::validate_session_key(id).is_ok(),
            "Pi 清理目标键格式非法: {id}"
        ),
        CleanupScope::AntigravityArchived => {
            crate::session_delete::valid_id(id.strip_prefix("ag:").unwrap_or(id))?
        }
        _ => crate::session_delete::valid_id(id)?,
    }
    Ok(())
}

/// A confirmed target with the fingerprint its preview showed, if it named one.
struct Target {
    id: String,
    fingerprint: Option<String>,
}

enum TargetStepOutcome {
    Deleted(u64),
    Skipped(String),
    Failed(Option<String>, Vec<String>),
}

impl From<(u64, Vec<String>)> for TargetStepOutcome {
    fn from((bytes, residuals): (u64, Vec<String>)) -> Self {
        if residuals.is_empty() {
            Self::Deleted(bytes)
        } else {
            Self::Failed(None, residuals)
        }
    }
}

/// The outcome of one scope so far.
#[derive(Default)]
struct ScopeRun {
    result: UnifiedCleanupScopeResult,
    deleted_ids: Vec<String>,
}

impl ScopeRun {
    fn record(&mut self, id: &str, outcome: Result<TargetStepOutcome>) {
        let scope = &mut self.result;
        match outcome
            .unwrap_or_else(|error| TargetStepOutcome::Failed(Some(error.to_string()), vec![]))
        {
            TargetStepOutcome::Deleted(bytes) => {
                scope.deleted_count += 1;
                scope.deleted_bytes = scope.deleted_bytes.saturating_add(bytes);
                self.deleted_ids.push(id.to_owned());
            }
            TargetStepOutcome::Skipped(message) => {
                scope.skipped_count += 1;
                scope.issues.push(format!("{id}: {message}"));
            }
            TargetStepOutcome::Failed(message, residuals) => {
                scope.failed_count += 1;
                if let Some(message) = message {
                    scope.issues.push(format!("{id}: {message}"));
                }
                scope.residuals.extend(residuals);
            }
        }
    }

    /// Keeps the targets that `check` clears, each with its fingerprint; it
    /// returns why a target is skipped instead.
    fn verified(
        &mut self,
        targets: Vec<Target>,
        mut check: impl FnMut(&str, &str) -> Result<Option<&'static str>>,
    ) -> Vec<(String, String)> {
        let mut verified = Vec::new();
        for Target { id, fingerprint } in targets {
            let Some(fingerprint) = fingerprint else {
                let skipped = TargetStepOutcome::Skipped("缺少预览指纹，已跳过".into());
                self.record(&id, Ok(skipped));
                continue;
            };
            match check(&id, &fingerprint) {
                Ok(None) => verified.push((id, fingerprint)),
                Ok(Some(message)) => {
                    self.record(&id, Ok(TargetStepOutcome::Skipped(message.into())))
                }
                Err(error) => self.record(&id, Err(error)),
            }
        }
        verified
    }
}

fn execute_codex_scope(
    codex: &CodexPaths,
    targets: Vec<Target>,
    is_hidden: bool,
    run: &mut ScopeRun,
) -> Result<()> {
    let db_path = codex.state_db();
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| anyhow::anyhow!("open {}: {e}", db_path.display()))?;
    let thread_cols = archive::table_columns(&conn, "threads")?;
    let edge_cols = archive::table_columns(&conn, "thread_spawn_edges")?;
    let has_spawn_edges =
        edge_cols.contains("parent_thread_id") && edge_cols.contains("child_thread_id");
    let edges = crate::selected_codex::tree::spawn_edges_with_connection(&conn)?;
    let job_tables = crate::selected_codex::tree::active_job_tables(&conn)?;
    let targets = run.verified(targets, |id, fingerprint| {
        let verified = if is_hidden {
            archive::verify_hidden_target_fingerprint(&conn, &thread_cols, has_spawn_edges, id)?
        } else {
            archive::verify_archived_target_fingerprint(&conn, &thread_cols, has_spawn_edges, id)?
        };
        match verified {
            Some(current) if current == fingerprint => {}
            Some(_) => return Ok(Some("线程状态或指纹已变化，已跳过")),
            None if crate::selected_codex::tree::is_recorded_delete_residual(codex, id)
                && crate::selected_codex::tree::has_orphan_artifacts(codex, id) => {}
            None => return Ok(Some("目标不在当前允许集合中，已跳过")),
        }
        let tree_ids =
            crate::selected_codex::tree::descendants_from_edges(&edges, &[id.to_owned()])?;
        crate::selected_codex::tree::ensure_ids_not_running_with_job_tables(
            codex,
            &tree_ids,
            Some(&conn),
            &job_tables,
        )?;
        Ok(None)
    });
    let selections: Vec<_> = targets.iter().map(|(id, _)| vec![id.clone()]).collect();
    let results = crate::selected_codex::tree::execute_batch(codex, &selections);
    for ((id, _), result) in targets.iter().zip(results) {
        run.record(
            id,
            result.map(|out| match out.error {
                Some(error) => TargetStepOutcome::Failed(Some(error), out.residuals),
                None => (out.deleted_bytes, out.residuals).into(),
            }),
        );
    }
    Ok(())
}

fn execute_antigravity_archived_scope(
    antigravity: &crate::antigravity::sessions::AntigravityPaths,
    targets: Vec<Target>,
    run: &mut ScopeRun,
) -> Result<()> {
    use crate::antigravity::sessions::UnifiedAntigravityStepOutcome;
    let pairs: Vec<_> = targets.into_iter().map(|t| (t.id, t.fingerprint)).collect();
    for (id, outcome) in
        crate::antigravity::sessions::execute_unified_cleanup_targets(antigravity, &pairs)?
    {
        let outcome = match outcome {
            UnifiedAntigravityStepOutcome::Deleted(bytes) => TargetStepOutcome::Deleted(bytes),
            UnifiedAntigravityStepOutcome::Skipped(msg) => TargetStepOutcome::Skipped(msg),
            UnifiedAntigravityStepOutcome::Failed(msg, residuals) => {
                TargetStepOutcome::Failed(msg, residuals)
            }
        };
        run.record(&id, Ok(outcome));
    }
    Ok(())
}

fn execute_dsh_archived_scope(
    paths: &crate::dsh::DshPaths,
    targets: Vec<Target>,
    run: &mut ScopeRun,
) -> Result<()> {
    let targets = run.verified(targets, |_, _| Ok(None));
    if targets.is_empty() {
        return Ok(());
    }
    let result = crate::dsh::execute(
        paths,
        crate::dsh::DshArchiveDeleteRequest {
            confirmed: true,
            targets: targets
                .into_iter()
                .map(|(id, archive_id)| crate::dsh::DshArchiveSelection { id, archive_id })
                .collect(),
        },
    )?;
    run.result.deleted_bytes = result.deleted_bytes;
    for item in result.items {
        run.record(
            &item.id,
            Ok(match item.status.as_str() {
                "deleted" => TargetStepOutcome::Deleted(0),
                "skipped" => TargetStepOutcome::Skipped(item.reason.unwrap_or_default()),
                _ => TargetStepOutcome::Failed(item.reason, item.residuals),
            }),
        );
    }
    Ok(())
}

/// Deletes the sessions that are still in the empty, inactive set a preview
/// lists and still match their previewed fingerprint. Each provider judges
/// its session once more right before removing it.
fn execute_empty_scope(
    paths: &UnifiedCleanupPaths,
    scope: CleanupScope,
    targets: Vec<Target>,
    run: &mut ScopeRun,
) -> Result<()> {
    let mut pi = PiBatch::new(&paths.pi);
    let allowed: BTreeMap<_, _> = empty_sessions(paths, scope, &mut pi)?
        .into_iter()
        .map(|c| (c.id, c.fingerprint))
        .collect();
    let targets = run.verified(targets, |id, fingerprint| {
        if let Some(current) = allowed.get(id) {
            return Ok(
                (current.as_deref() != Some(fingerprint)).then_some("会话指纹已变化，已跳过")
            );
        }
        let blocked = match scope {
            CleanupScope::ClaudeEmpty => {
                crate::claude::claude_session_summary_without_storage(&paths.claude, id)
                    .is_ok_and(|s| s.status == "running")
                    .then(|| "Claude 会话正在运行，无法删除".to_owned())
            }
            CleanupScope::GrokEmpty => crate::grok::empty_cleanup_block_reason(&paths.grok, id),
            // Already gone: its deletion completes.
            _ if pi.gone(id)? => return Ok(None),
            _ => pi.cleanup_block_reason(id),
        };
        match blocked {
            Some(reason) => bail!(reason),
            None => Ok(Some("会话不再属于空残余允许集合，已跳过")),
        }
    });
    let results: Vec<Result<TargetStepOutcome>> = match scope {
        CleanupScope::ClaudeEmpty => {
            let requests = targets
                .iter()
                .cloned()
                .map(
                    |(session_key, fingerprint)| crate::claude::ClaudeDeleteRequest {
                        session_key,
                        confirmed: true,
                        fingerprint,
                    },
                )
                .collect();
            crate::claude::execute_claude_delete_batch(&paths.claude, requests)
                .into_iter()
                .map(|result| result.map(|r| (r.bytes, r.residuals).into()))
                .collect()
        }
        CleanupScope::GrokEmpty => {
            let requests = targets
                .iter()
                .cloned()
                .map(|(id, fingerprint)| crate::grok::GrokDeleteRequest {
                    id,
                    confirmed: true,
                    fingerprint,
                })
                .collect();
            crate::grok::execute_grok_empty_cleanup_batch(&paths.grok, requests)
                .into_iter()
                .map(|result| result.map(|r| (r.bytes, r.residuals).into()))
                .collect()
        }
        _ => targets
            .iter()
            .map(|(key, fingerprint)| {
                let outcome = pi.delete_empty(key, fingerprint)?;
                Ok((outcome.bytes, outcome.residuals).into())
            })
            .collect(),
    };
    for ((id, _), result) in targets.iter().zip(results) {
        run.record(id, result);
    }
    Ok(())
}

pub type DeletedProbeStreams = Vec<(NativeProvider, Vec<String>)>;

pub fn execute_unified_with_deleted_streams(
    paths: &UnifiedCleanupPaths,
    request: UnifiedCleanupExecuteRequest,
) -> Result<(UnifiedCleanupResult, DeletedProbeStreams)> {
    ensure!(request.confirmed, UNIFIED_CLEANUP_CONFIRMATION_MESSAGE);
    ensure!(
        !request.targets.is_empty(),
        "请先扫描预览并确认待清理会话列表"
    );
    let selected = request
        .scopes
        .iter()
        .map(|name| CleanupScope::parse(name))
        .collect::<Result<Vec<_>>>()?;
    let mut targets_by_scope = BTreeMap::<CleanupScope, Vec<Target>>::new();
    let mut seen = BTreeMap::new();
    for target in request.targets {
        let scope = CleanupScope::parse(&target.scope)?;
        validate_unified_target_id(scope, &target.id)?;
        let fingerprint = target
            .fingerprint
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if let Some(previous) = seen.insert((scope, target.id.clone()), fingerprint.clone()) {
            ensure!(
                previous == fingerprint,
                "清理目标 {} 指纹冲突，请重新预览",
                target.id
            );
            continue;
        }
        if selected.is_empty() || selected.contains(&scope) {
            targets_by_scope.entry(scope).or_default().push(Target {
                id: target.id,
                fingerprint,
            });
        }
    }

    let mut total = UnifiedCleanupResult::default();
    let mut deleted_streams = Vec::new();
    for scope in CleanupScope::ALL {
        let targets = targets_by_scope.remove(&scope);
        if targets.is_none() && !selected.contains(&scope) {
            continue;
        }
        let (id, provider, label) = scope.meta();
        let mut run = ScopeRun {
            result: UnifiedCleanupScopeResult {
                scope: id.to_owned(),
                provider: provider.to_owned(),
                label: label.to_owned(),
                ..Default::default()
            },
            ..Default::default()
        };
        if let Some(targets) = targets {
            let target_count = targets.len();
            let executed = match scope {
                CleanupScope::CodexArchived | CleanupScope::CodexHidden => execute_codex_scope(
                    &paths.codex,
                    targets,
                    scope == CleanupScope::CodexHidden,
                    &mut run,
                ),
                CleanupScope::AntigravityArchived => {
                    execute_antigravity_archived_scope(&paths.antigravity, targets, &mut run)
                }
                CleanupScope::DshArchived => {
                    execute_dsh_archived_scope(&paths.dsh, targets, &mut run)
                }
                CleanupScope::ClaudeEmpty | CleanupScope::GrokEmpty | CleanupScope::PiEmpty => {
                    execute_empty_scope(paths, scope, targets, &mut run)
                }
            };
            if let Err(error) = executed {
                let result = &mut run.result;
                result.failed_count = target_count - result.deleted_count - result.skipped_count;
                result.issues.push(error.to_string());
            }
        }
        let ScopeRun {
            result,
            mut deleted_ids,
        } = run;
        if let Some(provider) = scope.native_provider().filter(|_| !deleted_ids.is_empty()) {
            if scope == CleanupScope::AntigravityArchived {
                let raw: Vec<_> = deleted_ids
                    .iter()
                    .filter_map(|id| id.strip_prefix("ag:").map(str::to_owned))
                    .collect();
                deleted_ids.extend(raw);
            }
            deleted_streams.push((provider, deleted_ids));
        }
        total.deleted_count += result.deleted_count;
        total.skipped_count += result.skipped_count;
        total.failed_count += result.failed_count;
        total.deleted_bytes = total.deleted_bytes.saturating_add(result.deleted_bytes);
        total.scopes.push(result);
    }
    Ok((total, deleted_streams))
}

#[cfg(test)]
mod tests;
