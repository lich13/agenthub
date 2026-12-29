use crate::overview::DesktopState;
use agenthub_core::probe::{ProbeRuntime, ProbeStatus};
use anyhow::Result;

pub async fn desktop_probe_status_with_state(state: &DesktopState) -> Result<ProbeStatus> {
    let config = state.refresh_config()?;
    ProbeRuntime::new(config, state.platform().clone())
        .status_with_db(&state.db)
        .await
}

pub(crate) fn desktop_github_ci_status(
    state: &DesktopState,
    request: agenthub_core::github_ci::Request,
) -> std::result::Result<agenthub_core::github_ci::Snapshot, String> {
    let config = state.config();
    agenthub_core::services::use_cases::AgentHubUseCases::with_config(&config, state.platform())
        .github_ci(&state.db, request)
        .map_err(|error| error.to_string())
}
