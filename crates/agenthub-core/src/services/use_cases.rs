use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    config::Config,
    db::JobRecord,
    platform::PlatformPaths,
    services::{
        jobs::{self, ThreadRenameRequest, ThreadStateAction, ThreadStateActionPlan},
        probe::ProbeUseCases,
        settings::SettingsUseCases,
        system::{self, HostSurface, SystemCapabilitiesResponse},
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
        crate::github_ci::status(db, self.config_required()?, request)
    }

    pub fn threads(self) -> ThreadUseCases {
        ThreadUseCases
    }

    pub fn pi(self) -> Result<PiUseCases> {
        Ok(PiUseCases {
            paths: crate::pi::PiPaths::default_for_user()?,
            wake: crate::pi::extension::Wake::for_platform(self.platform),
        })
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

    pub fn settings(self) -> Result<SettingsUseCases<'a>> {
        Ok(SettingsUseCases::new(self.config_required()?))
    }

    pub fn probe(self) -> ProbeUseCases<'a> {
        ProbeUseCases::new(self.platform)
    }

    pub fn capabilities(self) -> SystemCapabilitiesResponse {
        let host_surface = HostSurface::default_for_platform(self.platform);
        SystemCapabilitiesResponse {
            api_version: system::API_VERSION,
            host_surface,
            capabilities: system::system_capabilities_for_surface(host_surface),
        }
    }

    fn config_required(self) -> Result<&'a Config> {
        self.config
            .ok_or_else(|| anyhow::anyhow!("config is required for this AgentHub use case"))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThreadUseCases;

impl ThreadUseCases {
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

pub fn list_jobs(db: &crate::db::PanelDb, limit: Option<u32>) -> Result<Vec<JobResponse>> {
    let jobs = db.list_jobs(limit.unwrap_or(50).min(200))?;
    Ok(jobs.into_iter().map(job_response).collect())
}

pub fn job_detail(
    db: &crate::db::PanelDb,
    request: &JobDetailRequest,
) -> Result<Option<JobResponse>> {
    let id = request.id.trim();
    anyhow::ensure!(!id.is_empty(), "job_id is required");
    Ok(db
        .job_with_output(id, request.include_output.unwrap_or(true))?
        .map(job_response))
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

pub struct PiUseCases {
    paths: crate::pi::PiPaths,
    wake: crate::pi::extension::Wake,
}

impl PiUseCases {
    pub fn extension_status(&self) -> Result<crate::claude::hooks::ClaudeHooksStatus> {
        crate::pi::extension::status(&self.paths, Some(&self.wake))
    }
    pub fn extension(
        &self,
        request: crate::claude::hooks::ClaudeHooksRequest,
    ) -> Result<crate::claude::hooks::ClaudeHooksStatus> {
        crate::pi::extension::manage(&self.paths, Some(&self.wake), request)
    }
    /// Upgrades an unedited managed extension; see [`crate::pi::extension::repair`].
    pub fn repair_extension(&self) -> Result<bool> {
        crate::pi::extension::repair(&self.paths, Some(&self.wake))
    }
}
