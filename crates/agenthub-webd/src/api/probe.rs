use crate::{
    linux_adapter,
    state::{AppState, CachedProbeStatus},
};
use agenthub_core::{
    config::Config,
    probe::{redact_probe_event_for_output, ProbeRuntime},
    services::{
        dispatch::{encode, Reply},
        probe::{self as probe_service, ProbeStatusRequest},
        settings as settings_service,
        use_cases::{AgentHubUseCases, LimitU32Request},
    },
};
use serde_json::{json, Value};

pub(super) async fn status(state: &AppState, query: ProbeStatusRequest) -> Reply {
    encode(&probe_status_cached_value(state.clone(), query.refresh.unwrap_or(false)).await)
}

pub(super) async fn settings(state: &AppState) -> Reply {
    settings_reply(state, &state.refresh_config()?)
}

pub(super) async fn save_settings(
    state: &AppState,
    request: settings_service::ProbeSettingsSaveRequest,
) -> Reply {
    let config_path = state.config_path();
    anyhow::ensure!(
        config_path.exists(),
        "config file not found: {}",
        config_path.display()
    );
    let plan = AgentHubUseCases::with_config(&state.config(), state.platform())
        .settings()?
        .save_probe_settings(request)?;
    let config = linux_adapter::apply_probe_settings_save_plan(state, config_path, plan)?;
    settings_reply(state, &config)
}

pub(super) async fn events(state: &AppState, query: LimitU32Request) -> Reply {
    let limit = query
        .limit
        .unwrap_or(state.config().probe.recent_limit as u32)
        .clamp(1, 500);
    let events = state
        .db
        .list_probe_events(limit)?
        .into_iter()
        .map(redact_probe_event_for_output)
        .collect::<Vec<_>>();
    encode(&json!({
        "events": events,
        "limit": limit,
    }))
}

pub(super) async fn start_action(state: &AppState, action: probe_service::ProbeAction) -> Reply {
    let plan = probe_service::plan_probe_action(action)?;
    let id = linux_adapter::start_probe_action_plan(state, plan, state.config_path())?;
    encode(&json!({"job_id": id}))
}

fn probe_runtime(state: &AppState) -> anyhow::Result<ProbeRuntime> {
    Ok(ProbeRuntime::new(
        state.refresh_config()?,
        state.platform().clone(),
    ))
}

async fn probe_status_cached_value(state: AppState, force_refresh: bool) -> Value {
    if force_refresh {
        let value = probe_status_fresh_value(state.clone(), true).await;
        store_probe_status_snapshot(&state, value.clone());
        return probe_service::probe_status_snapshot_view(
            value,
            0,
            false,
            probe_service::ProbeSnapshotStatus::Fresh,
        );
    }

    if let Some(snapshot) = current_probe_status_snapshot(&state) {
        let now = jiff::Timestamp::now().as_second();
        let age = now.saturating_sub(snapshot.refreshed_at_unix).max(0);
        let refreshing = if age >= 2 {
            spawn_probe_status_refresh(state);
            true
        } else {
            is_probe_status_refreshing(&state)
        };
        return probe_service::probe_status_snapshot_view(
            snapshot.value,
            age,
            refreshing,
            probe_service::ProbeSnapshotStatus::Cached,
        );
    }

    let value = probe_status_fresh_value(state.clone(), false).await;
    store_probe_status_snapshot(&state, value.clone());
    probe_service::probe_status_snapshot_view(
        value,
        0,
        false,
        probe_service::ProbeSnapshotStatus::Initial,
    )
}

async fn probe_status_fresh_value(state: AppState, force_refresh: bool) -> Value {
    match async {
        let status = probe_runtime(&state)?
            .status_with_db(&state.db, force_refresh)
            .await?;
        Ok::<_, anyhow::Error>(json!(status))
    }
    .await
    {
        Ok(status) => status,
        Err(err) => json!({
            "label": "Probe",
            "enabled": state.config().probe.enabled,
            "available": false,
            "flavor": "builtin",
            "error": err.to_string(),
        }),
    }
}

fn current_probe_status_snapshot(state: &AppState) -> Option<CachedProbeStatus> {
    state
        .probe_status_cache
        .lock()
        .expect("probe status cache")
        .snapshot
        .clone()
}

fn is_probe_status_refreshing(state: &AppState) -> bool {
    state
        .probe_status_cache
        .lock()
        .expect("probe status cache")
        .refreshing
}

fn store_probe_status_snapshot(state: &AppState, value: Value) {
    let mut cache = state.probe_status_cache.lock().expect("probe status cache");
    cache.snapshot = Some(CachedProbeStatus {
        value,
        refreshed_at_unix: jiff::Timestamp::now().as_second(),
    });
    cache.refreshing = false;
}

pub(crate) fn spawn_probe_status_refresh(state: AppState) {
    {
        let mut cache = state.probe_status_cache.lock().expect("probe status cache");
        if cache.refreshing {
            return;
        }
        cache.refreshing = true;
    }
    tokio::spawn(async move {
        let value = probe_status_fresh_value(state.clone(), false).await;
        store_probe_status_snapshot(&state, value);
    });
}

fn settings_reply(state: &AppState, config: &Config) -> Reply {
    let secret_state = settings_service::ProbeSecretState::from_secret_bytes(
        state
            .db
            .get_secret_setting_bytes(settings_service::PROBE_BARK_DEVICE_KEY_SETTING)?
            .as_deref(),
    );
    encode(
        &AgentHubUseCases::with_config(config, state.platform())
            .settings()?
            .probe_settings_view(secret_state)?,
    )
}
