use crate::{host::HostBridge, overview::DesktopState, remote::RemoteConnections};
use agenthub_core::github_ci::{Event, Request, Snapshot};
use agenthub_core::services::remote::{MachineTarget, RemoteInvokeRequest};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};
use tokio::{task::AbortHandle, time::Instant};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CiNotificationPayload {
    pub(crate) identifier: String,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) html_url: String,
}

#[derive(Default)]
struct Observer {
    source: Option<(u64, u64, i64)>,
    baseline_ms: i64,
    last_scan_ms: i64,
    repositories: BTreeSet<u64>,
    repository_observed_ms: BTreeMap<u64, i64>,
    runs: HashMap<(u64, u64), (u64, bool)>,
}

impl Observer {
    fn observe(&mut self, revision: u64, snapshot: &Snapshot) -> Vec<Event> {
        let repositories = &snapshot.monitored_repositories;
        let filter_bots = snapshot.filter_bots;
        let Some(account) = snapshot
            .account
            .as_ref()
            .filter(|_| snapshot.enabled && snapshot.baseline_ms > 0)
        else {
            *self = Self::default();
            return Vec::new();
        };
        let source = (revision, account.id, snapshot.baseline_ms);
        let initial = self.source != Some(source);
        if !initial && snapshot.last_scan_ms < self.last_scan_ms {
            return Vec::new();
        }
        if initial {
            self.source = Some(source);
            self.baseline_ms = snapshot.last_scan_ms;
            self.runs.clear();
            self.repositories.clear();
        }
        let mut events = Vec::new();
        let runs = snapshot
            .runs
            .iter()
            .map(|run| {
                let key = (run.repository_id, run.id);
                let eligible = run.notification_kind().is_some();
                let repository_baseline = snapshot
                    .repository_baselines_ms
                    .get(&run.repository_id)
                    .copied()
                    .unwrap_or(0);
                let source_baseline = repository_baseline.max(if run.is_bot {
                    snapshot.bot_baseline_ms
                } else {
                    0
                });
                let observed_ms = self
                    .repository_observed_ms
                    .get(&run.repository_id)
                    .copied()
                    .unwrap_or(0);
                let finished_ms = run
                    .updated_at
                    .parse::<jiff::Timestamp>()
                    .map_or(0, |time| time.as_millisecond());
                if !initial
                    && self.repositories.contains(&run.repository_id)
                    && eligible
                    && agenthub_core::github_ci::matches_run_filter(run, repositories, filter_bots)
                    && self.runs.get(&key).map_or_else(
                        || finished_ms > self.baseline_ms.max(source_baseline),
                        |(attempt, completed)| {
                            (*attempt != run.run_attempt || !completed)
                                && (observed_ms >= source_baseline
                                    || finished_ms > source_baseline
                                    || (run.is_bot
                                        && *attempt == run.run_attempt
                                        && !completed
                                        && observed_ms >= repository_baseline
                                        && finished_ms.div_euclid(1000)
                                            == snapshot.bot_baseline_ms.div_euclid(1000)))
                        },
                    )
                {
                    events.push(Event {
                        observed_ms: snapshot.last_scan_ms,
                        account: account.clone(),
                        run: run.clone(),
                    });
                }
                (key, (run.run_attempt, run.status == "completed"))
            })
            .collect();
        self.repositories = snapshot.scanned_repository_ids.clone();
        self.repository_observed_ms = snapshot.repository_observed_ms.clone();
        self.runs = runs;
        self.last_scan_ms = snapshot.last_scan_ms;
        events
    }
}

pub(crate) fn format_payloads(machine: &str, events: &[Event]) -> Vec<CiNotificationPayload> {
    events
        .iter()
        .map(|event| {
            let (title, body) = event.run.notification_text(machine);
            let identifier = format!("{}#agenthub-ci:{}", event.run.html_url, event.key());
            CiNotificationPayload {
                identifier,
                title,
                body,
                html_url: event.run.html_url.clone(),
            }
        })
        .collect()
}

/// The selected machine has CI monitoring off, so its snapshots hold nothing to observe. A write
/// sent from here may turn it on and ends the pause at once; anything else is noticed within a
/// minute.
#[derive(Clone, Copy)]
struct Paused {
    until: Instant,
    revision: u64,
    writes: u64,
}

impl Paused {
    fn holds(&self, now: Instant, revision: u64, writes: u64) -> bool {
        now < self.until && (self.revision, self.writes) == (revision, writes)
    }
}

pub(crate) fn start(
    state: DesktopState,
    remote: RemoteConnections,
    host: Arc<HostBridge>,
    isolated: bool,
) -> AbortHandle {
    tokio::spawn(async move {
        let mut observer = Observer::default();
        let mut paused: Option<Paused> = None;
        let mut maintenance_at = Instant::now();
        let mut interval = tokio::time::interval(Duration::from_secs(
            agenthub_core::github_ci::ACTIVE_POLL_SECONDS as u64,
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if host.is_closing() {
                break;
            }
            if Instant::now() >= maintenance_at {
                let _ = agenthub_core::read_tasks::spawn_blocking(|| {
                    agenthub_core::evict_idle_detail_caches(
                        agenthub_core::resource_limits::DETAIL_CACHE_IDLE_TTL,
                    );
                })
                .await;
                maintenance_at = Instant::now() + Duration::from_secs(60);
            }
            // Parallel preview isolation suppresses duplicate CI push notifications.
            if isolated {
                continue;
            }
            let source = remote.view();
            let writes = remote.finished_writes();
            if paused.is_some_and(|paused| paused.holds(Instant::now(), source.revision, writes)) {
                continue;
            }
            paused = None;
            let config = state.config();
            let result = if source.target == MachineTarget::Remote {
                Some(
                    remote
                        .invoke_raw(&RemoteInvokeRequest {
                            revision: source.revision,
                            command: "github.ci.status".into(),
                            args: serde_json::json!({ "cached_only": true }),
                        })
                        .await
                        .and_then(|raw| {
                            serde_json::from_str::<Snapshot>(raw.get())
                                .map_err(|_| "CI 状态不可用".into())
                        }),
                )
            } else if !agenthub_core::github_ci::enabled(&config) {
                observer = Observer::default();
                None
            } else {
                let state_clone = state.clone();
                Some(
                    agenthub_core::read_tasks::spawn_blocking(move || {
                        agenthub_core::services::use_cases::AgentHubUseCases::with_config(
                            &config,
                            state_clone.platform(),
                        )
                        .github_ci(
                            &state_clone.db,
                            Request {
                                cached_only: true,
                                ..Default::default()
                            },
                        )
                        .map_err(|_| "CI 状态不可用".to_string())
                    })
                    .await
                    .unwrap_or_else(|_| Err("CI 状态不可用".into())),
                )
            };
            if remote.is_current(source.revision) {
                if let Some(Ok(snapshot)) = result {
                    if !snapshot.enabled {
                        paused = Some(Paused {
                            until: Instant::now() + Duration::from_secs(60),
                            revision: source.revision,
                            writes,
                        });
                    }
                    let machine = source
                        .active_machine_name
                        .as_deref()
                        .filter(|_| source.target == MachineTarget::Remote)
                        .unwrap_or("本机");
                    let events = observer.observe(source.revision, &snapshot);
                    if !events.is_empty() {
                        if let Ok(json) = serde_json::to_string(&format_payloads(machine, &events))
                        {
                            host.deliver_ci_notifications(&json);
                        }
                    }
                }
            }
        }
    })
    .abort_handle()
}

#[cfg(test)]
#[path = "ci_notifications_tests.rs"]
mod tests;
