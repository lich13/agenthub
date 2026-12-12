use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    config::Config,
    db::JobRecord,
    platform::PlatformPaths,
    services::{
        cleanup,
        jobs::{self, ThreadRenameRequest, ThreadStateAction, ThreadStateActionPlan},
        probe::ProbeUseCases,
        settings::SettingsUseCases,
        system::{self, HostSurface, SystemCapabilities},
        threads::{self, ThreadDetailPlan, ThreadDetailRequest, ThreadListPlan, ThreadsQuery},
    },
    update::{analyze_job_failure, JobFailureAnalysis},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobResponse {
    #[serde(flatten)]
    pub job: JobRecord,
    pub failure_analysis: Option<JobFailureAnalysis>,
    pub analysis: Option<String>,
    pub explanation: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct AgentHubUseCases<'a> {
    config: Option<&'a Config>,
    platform: &'a PlatformPaths,
}

impl<'a> AgentHubUseCases<'a> {
    pub fn new(platform: &'a PlatformPaths) -> Self {
        Self {
            config: None,
            platform,
        }
    }

    pub fn with_config(config: &'a Config, platform: &'a PlatformPaths) -> Self {
        Self {
            config: Some(config),
            platform,
        }
    }

    pub fn github_ci(
        self,
        db: &crate::db::PanelDb,
        request: crate::github_ci::Request,
    ) -> Result<crate::github_ci::Snapshot> {
        crate::github_ci::status(
            db,
            self.config
                .ok_or_else(|| anyhow::anyhow!("configuration required"))?,
            request,
        )
    }

    pub fn threads(self) -> ThreadUseCases {
        ThreadUseCases
    }

    pub fn grok(self) -> Result<GrokUseCases> {
        Ok(GrokUseCases {
            paths: crate::grok::GrokPaths::default_for_user()?,
        })
    }

    pub fn claude(self) -> Result<ClaudeUseCases> {
        Ok(ClaudeUseCases {
            paths: crate::claude::ClaudePaths::default_for_user()?,
        })
    }

    pub fn antigravity(self) -> Result<AntigravityUseCases> {
        Ok(AntigravityUseCases {
            paths: crate::antigravity::sessions::AntigravityPaths::default_for_user()?,
        })
    }

    pub fn grokbot(self) -> Result<GrokBotUseCases> {
        Ok(GrokBotUseCases {
            paths: crate::grokbot::GrokBotPaths::default_for_user()?,
        })
    }

    pub fn dsh(self) -> Result<DshUseCases> {
        Ok(DshUseCases {
            paths: crate::dsh::DshPaths::default_for_user()?,
        })
    }

    pub fn pi(self) -> Result<PiUseCases> {
        Ok(PiUseCases {
            paths: crate::pi::PiPaths::default_for_user()?,
            wake: Some(crate::pi::extension::Wake::for_platform(self.platform)),
        })
    }

    pub fn jobs(self) -> JobUseCases {
        JobUseCases
    }

    pub fn sessions(
        self,
        codex: crate::codex::CodexPaths,
    ) -> Result<crate::services::sessions::SessionUseCases> {
        Ok(crate::services::sessions::SessionUseCases {
            platform: self.platform.clone(),
            codex,
            grok: crate::grok::GrokPaths::default_for_user()?,
            claude: crate::claude::ClaudePaths::default_for_user()?,
            antigravity: crate::antigravity::sessions::AntigravityPaths::default_for_user()?,
            dsh: crate::dsh::DshPaths::default_for_user()?,
            pi: crate::pi::PiPaths::default_for_user()?,
        })
    }

    pub fn search(
        self,
        codex: crate::codex::CodexPaths,
    ) -> Result<crate::services::search::SearchUseCases> {
        crate::services::search::SearchUseCases::new(self.platform, codex)
    }

    pub fn cleanup(self) -> CleanupUseCases {
        CleanupUseCases
    }

    pub fn settings(self) -> Result<SettingsUseCases<'a>> {
        Ok(SettingsUseCases::new(self.config_required()?))
    }

    pub fn probe(self) -> ProbeUseCases<'a> {
        ProbeUseCases::new(self.platform)
    }

    pub fn system(self) -> SystemUseCases {
        SystemUseCases {
            host_surface: HostSurface::default_for_platform(self.platform),
        }
    }

    fn config_required(self) -> Result<&'a Config> {
        self.config
            .ok_or_else(|| anyhow::anyhow!("config is required for this AgentHub use case"))
    }
}

pub struct GrokUseCases {
    paths: crate::grok::GrokPaths,
}

impl GrokUseCases {
    pub fn list(
        &self,
        limit: usize,
        query: Option<&str>,
    ) -> Result<Vec<crate::grok::GrokSessionSummary>> {
        crate::grok::list_grok_sessions(&self.paths, limit, query)
    }
    pub fn page(
        &self,
        id: &str,
        limit: Option<usize>,
        before: Option<&str>,
    ) -> Result<crate::grok::GrokSessionDetail> {
        crate::grok::grok_session_page(&self.paths, id, None, limit, before, None)
    }
    pub async fn rename(&self, id: &str, title: &str) -> Result<crate::grok::GrokSessionSummary> {
        crate::grok::rename_grok_session(&self.paths, id, title).await
    }
    pub fn delete_preview(&self, id: &str) -> Result<crate::grok::GrokDeletePreview> {
        crate::grok::preview_grok_delete(&self.paths, id)
    }
    pub fn delete_execute(
        &self,
        request: crate::grok::GrokDeleteRequest,
    ) -> Result<crate::grok::GrokDeleteResult> {
        crate::grok::execute_grok_delete(&self.paths, request)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThreadUseCases;

impl ThreadUseCases {
    pub fn subagent_detail(
        self,
        paths: &crate::codex::CodexPaths,
        request: &crate::codex::subagents::SubagentDetailRequest,
    ) -> Result<crate::codex::subagents::SubagentDetailResponse> {
        crate::codex::subagents::read_subagent_detail(paths, request)
    }

    pub fn list_read(self, query: ThreadsQuery) -> Result<ThreadListPlan> {
        threads::plan_threads_list_request(query)
    }

    pub fn detail_read(self, request: ThreadDetailRequest) -> Result<ThreadDetailPlan> {
        threads::plan_thread_detail_request(request)
    }

    pub fn blocks(
        self,
        thread_id: &str,
        limit: Option<usize>,
        before: Option<String>,
    ) -> Result<ThreadDetailPlan> {
        threads::plan_thread_blocks_request(thread_id, limit, before)
    }

    pub fn archive(self, thread_id: &str) -> Result<ThreadStateActionPlan> {
        Ok(ThreadStateActionPlan {
            thread_id: jobs::required_command_thread_id(thread_id)?,
            action: ThreadStateAction::Archive,
        })
    }

    pub fn restore(self, thread_id: &str) -> Result<ThreadStateActionPlan> {
        Ok(ThreadStateActionPlan {
            thread_id: jobs::required_command_thread_id(thread_id)?,
            action: ThreadStateAction::Restore,
        })
    }

    pub fn rename(self, request: ThreadRenameRequest) -> Result<ThreadStateActionPlan> {
        let name = jobs::non_empty_owned(&request.name)
            .ok_or_else(|| anyhow::anyhow!("name cannot be empty"))?;
        Ok(ThreadStateActionPlan {
            thread_id: jobs::required_command_thread_id(&request.thread_id)?,
            action: ThreadStateAction::Rename { name },
        })
    }

    pub fn account_scope_status(
        self,
        paths: &crate::codex::CodexPaths,
    ) -> Result<crate::codex::account_scope::CodexAccountScopeStatus> {
        Ok(crate::codex::account_scope::status(paths))
    }

    pub fn account_scope_clear(
        self,
        paths: &crate::codex::CodexPaths,
    ) -> Result<crate::codex::account_scope::CodexAccountScopeResult> {
        crate::codex::account_scope::clear(paths)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryLimitRequest {
    pub q: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitU32Request {
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDetailRequest {
    pub id: String,
    pub include_output: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageWindowOptions {
    pub limit: Option<usize>,
    pub before: Option<String>,
    pub full: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeRenameRequest {
    pub session_key: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokRenameRequest {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Copy)]
pub struct JobUseCases;

impl JobUseCases {
    pub fn list_from_db(
        self,
        db: &crate::db::PanelDb,
        limit: Option<u32>,
    ) -> Result<Vec<JobResponse>> {
        let clamped = limit.unwrap_or(50).min(200);
        Ok(db
            .list_jobs(clamped)?
            .into_iter()
            .map(job_response)
            .collect())
    }

    pub fn detail_from_db(
        self,
        db: &crate::db::PanelDb,
        job_id: &str,
        include_output: Option<bool>,
    ) -> Result<Option<JobResponse>> {
        let trimmed = job_id.trim();
        anyhow::ensure!(!trimmed.is_empty(), "job_id is required");
        Ok(db
            .job_with_output(trimmed, include_output.unwrap_or(true))?
            .map(job_response))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CleanupUseCases;

impl CleanupUseCases {
    pub fn unified_dry_run(
        self,
        paths: &cleanup::UnifiedCleanupPaths,
        request: &cleanup::UnifiedCleanupDryRunRequest,
    ) -> Result<cleanup::UnifiedCleanupPlan> {
        cleanup::dry_run_unified_with_capability(paths, request)
    }

    pub fn unified_execute_with_deleted_streams(
        self,
        paths: &cleanup::UnifiedCleanupPaths,
        request: cleanup::UnifiedCleanupExecuteRequest,
    ) -> Result<(cleanup::UnifiedCleanupResult, cleanup::DeletedProbeStreams)> {
        cleanup::execute_unified_with_deleted_streams(paths, request)
    }

    pub async fn scan_hidden(
        self,
        paths: crate::codex::CodexPaths,
        owner: String,
        request: crate::archive::hidden_scan::HiddenScanRequest,
    ) -> Result<crate::archive::HiddenThreadDeletePlan> {
        crate::archive::hidden_scan::request(paths, owner, request).await
    }
}

fn job_response(job: JobRecord) -> JobResponse {
    let failure_analysis = if job.status == "failed" {
        analyze_job_failure(&job.kind, &job.output, job.error.as_deref(), job.exit_code)
    } else {
        None
    };
    let analysis = failure_analysis
        .as_ref()
        .map(|analysis| analysis.explanation.clone());
    let explanation = failure_analysis.as_ref().and_then(|analysis| {
        let suggestions = analysis.suggestions.join("\n");
        (!suggestions.is_empty()).then_some(suggestions)
    });
    JobResponse {
        job,
        failure_analysis,
        analysis,
        explanation,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SystemUseCases {
    host_surface: HostSurface,
}

impl SystemUseCases {
    pub fn runtime_capabilities(self) -> system::SystemCapabilitiesResponse {
        system::SystemCapabilitiesResponse {
            api_version: system::API_VERSION,
            host_surface: self.host_surface,
            capabilities: self.capabilities(),
        }
    }

    pub fn capabilities(self) -> SystemCapabilities {
        system::system_capabilities_for_surface(self.host_surface)
    }
}

pub struct ClaudeUseCases {
    paths: crate::claude::ClaudePaths,
}
impl ClaudeUseCases {
    pub fn ownership_diagnostics(
        &self,
        key: &str,
    ) -> Result<crate::claude::ClaudeOwnershipDiagnostics> {
        crate::claude::claude_ownership_diagnostics(&self.paths, key)
    }
    pub fn list(
        &self,
        limit: usize,
        query: Option<&str>,
    ) -> Result<Vec<crate::claude::ClaudeSessionSummary>> {
        crate::claude::list_claude_sessions(&self.paths, limit, query)
    }
    pub fn detail(
        &self,
        request: crate::claude::ClaudeDetailRequest,
    ) -> Result<crate::claude::ClaudeSessionDetail> {
        crate::claude::claude_session_detail(&self.paths, &request)
    }
    pub fn rename(&self, key: &str, title: &str) -> Result<crate::claude::ClaudeSessionSummary> {
        crate::claude::rename_claude_session(&self.paths, key, title)
    }
    pub fn delete_preview(&self, key: &str) -> Result<crate::claude::ClaudeDeletePreview> {
        crate::claude::preview_claude_delete(&self.paths, key)
    }
    pub fn delete_execute(
        &self,
        request: crate::claude::ClaudeDeleteRequest,
    ) -> Result<crate::claude::ClaudeDeleteResult> {
        crate::claude::execute_claude_delete(&self.paths, request)
    }
}

pub struct AntigravityUseCases {
    paths: crate::antigravity::sessions::AntigravityPaths,
}

impl AntigravityUseCases {
    pub fn list(
        &self,
        request: crate::provider_sessions::ProviderListRequest,
    ) -> Result<Vec<crate::provider_sessions::ProviderSessionSummary>> {
        crate::antigravity::sessions::list_sessions(&self.paths, &request)
    }
    pub fn detail(
        &self,
        request: crate::provider_sessions::ProviderDetailRequest,
    ) -> Result<crate::provider_sessions::ProviderSessionDetail> {
        crate::antigravity::sessions::session_detail(&self.paths, &request)
    }
    pub fn rename(
        &self,
        key: &str,
        title: &str,
    ) -> Result<crate::provider_sessions::ProviderSessionSummary> {
        crate::antigravity::sessions::rename_session(&self.paths, key, title)
    }
    pub fn archive(&self, key: &str) -> Result<crate::provider_sessions::ProviderSessionSummary> {
        crate::antigravity::sessions::set_archived(&self.paths, key, true)
    }
    pub fn restore(&self, key: &str) -> Result<crate::provider_sessions::ProviderSessionSummary> {
        crate::antigravity::sessions::set_archived(&self.paths, key, false)
    }
}

pub struct DshUseCases {
    paths: crate::dsh::DshPaths,
}

impl DshUseCases {
    pub fn list(
        &self,
        request: crate::provider_sessions::ProviderListRequest,
    ) -> Result<Vec<crate::provider_sessions::ProviderSessionSummary>> {
        crate::dsh::sessions::list_sessions(&self.paths, &request)
    }
    pub fn detail(
        &self,
        request: crate::provider_sessions::ProviderDetailRequest,
    ) -> Result<crate::provider_sessions::ProviderSessionDetail> {
        crate::dsh::sessions::session_detail(&self.paths, &request)
    }
    pub fn rename(
        &self,
        key: &str,
        title: &str,
    ) -> Result<crate::provider_sessions::ProviderSessionSummary> {
        crate::dsh::sessions::rename_session(&self.paths, key, title)
    }
    pub fn archive(&self, key: &str) -> Result<crate::provider_sessions::ProviderSessionSummary> {
        crate::dsh::sessions::set_archived(&self.paths, key, true)
    }
    pub fn restore(&self, key: &str) -> Result<crate::provider_sessions::ProviderSessionSummary> {
        crate::dsh::sessions::set_archived(&self.paths, key, false)
    }
}

pub struct PiUseCases {
    paths: crate::pi::PiPaths,
    wake: Option<crate::pi::extension::Wake>,
}

impl PiUseCases {
    pub fn list(
        &self,
        request: crate::provider_sessions::ProviderListRequest,
    ) -> Result<Vec<crate::provider_sessions::ProviderSessionSummary>> {
        crate::pi::sessions::list_sessions(&self.paths, &request)
    }
    pub fn detail(
        &self,
        request: crate::provider_sessions::ProviderDetailRequest,
    ) -> Result<crate::provider_sessions::ProviderSessionDetail> {
        crate::pi::sessions::session_detail(&self.paths, &request)
    }
    pub fn rename(
        &self,
        key: &str,
        title: &str,
    ) -> Result<crate::provider_sessions::ProviderSessionSummary> {
        crate::pi::sessions::rename_session(&self.paths, key, title)
    }
    pub fn extension_status(&self) -> Result<crate::claude::hooks::ClaudeHooksStatus> {
        crate::pi::extension::status(&self.paths, self.wake.as_ref())
    }
    pub fn extension(
        &self,
        request: crate::claude::hooks::ClaudeHooksRequest,
    ) -> Result<crate::claude::hooks::ClaudeHooksStatus> {
        crate::pi::extension::manage(&self.paths, self.wake.as_ref(), request)
    }
    /// Upgrades an unedited managed extension; see [`crate::pi::extension::repair`].
    pub fn repair_extension(&self) -> Result<bool> {
        crate::pi::extension::repair(&self.paths, self.wake.as_ref())
    }
}

#[derive(Debug, Clone)]
pub struct GrokBotUseCases {
    paths: crate::grokbot::GrokBotPaths,
}
impl GrokBotUseCases {
    pub fn list(
        &self,
        request: crate::provider_sessions::ProviderListRequest,
    ) -> Result<Vec<crate::provider_sessions::ProviderSessionSummary>> {
        crate::grokbot::list(&self.paths, &request)
    }
    pub fn detail(
        &self,
        request: crate::provider_sessions::ProviderDetailRequest,
    ) -> Result<crate::provider_sessions::ProviderSessionDetail> {
        crate::grokbot::detail(&self.paths, &request)
    }
}
