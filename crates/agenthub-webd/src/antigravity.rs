//! Local-only, allowlisted access to the already running Antigravity App.
use agenthub_core::{
    antigravity::{self, sessions::AntigravityPaths},
    db::NativeDelivery,
    native_probe::{BackgroundWork, NativeScan, NativeStreamSnapshot},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::Duration,
};

const SERVICE: &str = "/exa.language_server_pb.LanguageServerService/";
const LIMIT: usize = agenthub_core::resource_limits::ANTIGRAVITY_LOCAL_RPC_BYTES;
#[derive(Clone, Debug, PartialEq, Eq)]
struct SlimExecMeta {
    execution_id: String,
    last_step_idx: Option<u64>,
    termination_reason: String,
    proceeded_with_auto_continue: bool,
}

impl SlimExecMeta {
    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            execution_id: value["executionId"].as_str()?.to_owned(),
            last_step_idx: value["lastStepIdx"].as_u64(),
            termination_reason: value["terminationReason"].as_str().unwrap_or("").to_owned(),
            proceeded_with_auto_continue: value["proceededWithAutoContinue"].as_bool()
                == Some(true),
        })
    }

    fn to_value(&self) -> Value {
        json!({
            "executionId": self.execution_id,
            "lastStepIdx": self.last_step_idx,
            "terminationReason": self.termination_reason,
            "proceededWithAutoContinue": self.proceeded_with_auto_continue,
        })
    }
}

type SnapshotCacheEntry = (String, String, NativeStreamSnapshot, std::time::Instant);
type MetaCacheEntry = (String, String, Vec<SlimExecMeta>, std::time::Instant);

static CACHE: tokio::sync::Mutex<VecDeque<SnapshotCacheEntry>> =
    tokio::sync::Mutex::const_new(VecDeque::new());
static META_CACHE: tokio::sync::Mutex<VecDeque<MetaCacheEntry>> =
    tokio::sync::Mutex::const_new(VecDeque::new());

pub(crate) async fn evict_idle_cache(max_idle: Duration) {
    let now = std::time::Instant::now();
    let mut evicted = false;
    {
        let mut cache = CACHE.lock().await;
        let before = cache.len();
        cache.retain(|(_, _, _, touched)| now.saturating_duration_since(*touched) < max_idle);
        if cache.capacity() > cache.len().saturating_mul(4).max(16) {
            cache.shrink_to_fit();
        }
        evicted |= cache.len() < before;
    }
    {
        let mut meta_cache = META_CACHE.lock().await;
        let before = meta_cache.len();
        meta_cache.retain(|(_, _, _, touched)| now.saturating_duration_since(*touched) < max_idle);
        if meta_cache.capacity() > meta_cache.len().saturating_mul(4).max(16) {
            meta_cache.shrink_to_fit();
        }
        evicted |= meta_cache.len() < before;
    }
    if evicted {
        agenthub_core::note_cache_eviction();
    }
}
type Endpoint = antigravity::sessions::DiscoveredAntigravityEndpoint;

fn client() -> Result<reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(cached) = CLIENT.get() {
        return Ok(cached.clone());
    }
    let built = agenthub_core::http_client_builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?;
    Ok(CLIENT.get_or_init(|| built).clone())
}
async fn query(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    method: &str,
    body: Value,
) -> Result<Value> {
    ensure!(
        matches!(
            method,
            "GetAllCascadeTrajectories"
                | "GetCascadeTrajectory"
                | "GetCascadeTrajectorySteps"
                | "GetCascadeTrajectoryExecutorMetadatas"
        ),
        "unsupported Antigravity read method"
    );
    let url = format!("http://127.0.0.1:{port}{SERVICE}{method}");
    let mut response = client
        .post(url)
        .header("x-codeium-csrf-token", token)
        .header("Connect-Protocol-Version", "1")
        .json(&body)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Antigravity read unavailable"))?;
    ensure!(
        response.status().is_success()
            && response.content_length().is_none_or(|n| n <= LIMIT as u64),
        "Antigravity response unavailable"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("Antigravity read unavailable"))?
    {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= LIMIT,
            "Antigravity response exceeds limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid Antigravity response"))
}
async fn connect_all() -> Result<(reqwest::Client, Vec<(Endpoint, u16, Value)>)> {
    if !cfg!(target_os = "macos") {
        anyhow::bail!("Antigravity notifications require the local Mac App");
    }
    let client = client()?;
    let normalize_summaries = |mut value: Value| -> Option<Value> {
        if value.is_object() && value.get("trajectorySummaries").is_none() {
            value["trajectorySummaries"] = json!({});
        }
        value["trajectorySummaries"].is_object().then_some(value)
    };
    match antigravity::sessions::get_cached_live_endpoints() {
        Some(Ok(cached)) => {
            let mut instances = Vec::new();
            let mut all_alive = true;
            for endpoint in cached {
                if endpoint.pid > 0 && !agenthub_core::platform::pid_is_alive(endpoint.pid) {
                    all_alive = false;
                    break;
                }
                let mut connected = false;
                for &port in &endpoint.ports {
                    if let Ok(value) = query(
                        &client,
                        port,
                        &endpoint.token,
                        "GetAllCascadeTrajectories",
                        json!({"excludeSubtrajectories":false}),
                    )
                    .await
                    {
                        if let Some(normalized) = normalize_summaries(value) {
                            instances.push((endpoint.clone(), port, normalized));
                            connected = true;
                            break;
                        }
                    }
                }
                if !connected {
                    all_alive = false;
                    break;
                }
            }
            if all_alive && !instances.is_empty() {
                return Ok((client, instances));
            }
        }
        Some(Err(())) => {
            anyhow::bail!("Antigravity native API unavailable");
        }
        None => {}
    }
    let candidates =
        agenthub_core::read_tasks::spawn_blocking(antigravity::sessions::discover_host_endpoints)
            .await?;
    if candidates.is_empty() {
        antigravity::sessions::record_endpoint_failure(false);
        anyhow::bail!("Antigravity native owner unavailable");
    }
    let mut instances = Vec::new();
    let mut verified = Vec::new();
    for endpoint in candidates {
        if endpoint.pid > 0 && !agenthub_core::platform::pid_is_alive(endpoint.pid) {
            continue;
        }
        for &port in &endpoint.ports {
            if let Ok(value) = query(
                &client,
                port,
                &endpoint.token,
                "GetAllCascadeTrajectories",
                json!({"excludeSubtrajectories":false}),
            )
            .await
            {
                if let Some(normalized) = normalize_summaries(value) {
                    verified.push(Endpoint {
                        pid: endpoint.pid,
                        ports: vec![port],
                        token: endpoint.token.clone(),
                    });
                    instances.push((endpoint, port, normalized));
                    break;
                }
            }
        }
    }
    if !instances.is_empty() {
        antigravity::sessions::record_verified_live_endpoints(verified);
        return Ok((client, instances));
    }
    antigravity::sessions::record_endpoint_failure(true);
    anyhow::bail!("Antigravity native API unavailable")
}

use antigravity::sessions::{
    collect_subagents_by_root, decode_file_uri, is_subtrajectory,
    live_item_is_running as summary_is_active,
};

fn decode_local_file_uri(uri: &str) -> Option<std::path::PathBuf> {
    let path = std::path::PathBuf::from(decode_file_uri(uri));
    path.is_absolute().then_some(path)
}

fn has_open_file_handle(path: &std::path::Path) -> bool {
    agenthub_core::platform::sanitized_lsof_command(agenthub_core::platform::default_lsof_bin())
        .args(["-nP", "-Fp", "--"])
        .arg(path)
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.contains(&b'p'))
}

fn inspect_task_log(log_uri: &str) -> Option<antigravity::TaskLiveness> {
    let path = decode_local_file_uri(log_uri)?;
    let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file())?;
    let last_activity_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);
    Some(antigravity::TaskLiveness {
        active: has_open_file_handle(&path),
        last_activity_ms,
    })
}

fn parse_ps_etime_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (days, rest) = match trimmed.split_once('-') {
        Some((d, r)) => (d.parse::<i64>().ok()?, r),
        None => (0, trimmed),
    };
    let parts: Vec<i64> = rest
        .split(':')
        .map(|p| p.parse::<i64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let (hours, mins, secs) = match parts.as_slice() {
        [m, s] => (0, *m, *s),
        [h, m, s] => (*h, *m, *s),
        _ => return None,
    };
    if days < 0 || hours < 0 || !(0..60).contains(&mins) || !(0..60).contains(&secs) {
        return None;
    }
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hours.checked_mul(3_600)?)?
        .checked_add(mins.checked_mul(60)?)?
        .checked_add(secs)?;
    total_secs.checked_mul(1_000)
}

fn read_ps_process_table() -> Option<String> {
    let bin = if std::path::Path::new("/bin/ps").is_file() {
        "/bin/ps"
    } else {
        "ps"
    };
    let out = std::process::Command::new(bin)
        .args(["-ww", "-axo", "pid=,ppid=,etime=,command="])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn normalize_ws(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn command_looks_like_daemon(norm_cmd: &str) -> bool {
    let lower = norm_cmd.to_ascii_lowercase();
    lower.starts_with("nohup ")
        || lower.contains(" nohup ")
        || lower.contains(" --daemon")
        || lower.ends_with(" &")
}

fn process_command_matches_spec(proc_cmd: &str, spec_cmd: &str) -> bool {
    let norm_proc = normalize_ws(proc_cmd);
    let norm_spec = normalize_ws(spec_cmd);
    if norm_proc.is_empty() || norm_spec.is_empty() || command_looks_like_daemon(&norm_proc) {
        return false;
    }
    if norm_proc.contains(&norm_spec) {
        return true;
    }
    // Compound shell pipelines (`cd dir && cargo test -p foo`) spawn subcommands as descendants.
    norm_spec
        .split(['&', ';', '|', '\n'])
        .map(normalize_ws)
        .filter(|seg| seg.len() >= 6 && !seg.starts_with("cd "))
        .any(|seg| norm_proc.contains(&seg))
}

type ProcessRow = (u32, u32, i64, String);

fn parse_process_table(table: &str) -> Vec<ProcessRow> {
    let mut rows: Vec<ProcessRow> = Vec::new();
    for line in table.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let Some((pid_str, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Some(pid) = pid_str.parse::<u32>().ok() else {
            continue;
        };
        let rest = rest.trim_start();
        let Some((ppid_str, rest)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let Some(ppid) = ppid_str.parse::<u32>().ok() else {
            continue;
        };
        let rest = rest.trim_start();
        let Some((etime_str, cmd)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let Some(elapsed_ms) = parse_ps_etime_ms(etime_str) else {
            continue;
        };
        let cmd = cmd.trim();
        if !cmd.is_empty() {
            rows.push((pid, ppid, elapsed_ms, cmd.to_owned()));
        }
    }

    rows
}

#[cfg(test)]
fn ps_table_matches_untracked_commands(
    table: &str,
    root_pid: u32,
    specs: &[antigravity::UntrackedCommandSpec],
    now_ms: i64,
) -> bool {
    process_rows_match(&parse_process_table(table), root_pid, specs, now_ms)
}

fn process_rows_match(
    rows: &[ProcessRow],
    root_pid: u32,
    specs: &[antigravity::UntrackedCommandSpec],
    now_ms: i64,
) -> bool {
    if root_pid == 0 || specs.is_empty() {
        return false;
    }
    const MAX_COMMAND_AGE_MS: i64 = agenthub_core::native_probe::BACKGROUND_HOLD_CAP_MS;
    const EARLY_CLOCK_SLACK_MS: i64 = 5_000;
    const LATE_SPAWN_WINDOW_MS: i64 = 15_000;
    let mut descendants = BTreeSet::new();
    let mut frontier = BTreeSet::from([root_pid]);
    for _ in 0..16 {
        let mut next_frontier = BTreeSet::new();
        for &(pid, ppid, _, _) in rows {
            if pid != root_pid && frontier.contains(&ppid) && descendants.insert(pid) {
                next_frontier.insert(pid);
            }
        }
        if next_frontier.is_empty() {
            break;
        }
        frontier = next_frontier;
    }
    if descendants.is_empty() {
        return false;
    }

    rows.iter().any(|(pid, _, elapsed_ms, cmd)| {
        if !descendants.contains(pid) || *elapsed_ms > MAX_COMMAND_AGE_MS {
            return false;
        }
        let start_ms = now_ms.saturating_sub(*elapsed_ms);
        specs.iter().any(|spec| {
            start_ms >= spec.created_ms.saturating_sub(EARLY_CLOCK_SLACK_MS)
                && start_ms <= spec.moved_ms.saturating_add(LATE_SPAWN_WINDOW_MS)
                && process_command_matches_spec(cmd, &spec.command_line)
        })
    })
}

// One lazy snapshot belongs to one root load, including all inspected children.
// A table that cannot be read proves no command ended; the next load retries.
#[derive(Default)]
struct ProcessSnapshot(Option<Option<Vec<ProcessRow>>>);
impl ProcessSnapshot {
    async fn may_run(
        &mut self,
        root_pid: u32,
        specs: Vec<antigravity::UntrackedCommandSpec>,
        now_ms: i64,
    ) -> bool {
        if root_pid == 0 || specs.is_empty() {
            return false;
        }
        let cached = self.0.take();
        let (rows, matched) = agenthub_core::read_tasks::spawn_blocking(move || {
            let rows = cached.unwrap_or_else(|| {
                read_ps_process_table().map(|table| parse_process_table(&table))
            });
            let matched = rows
                .as_deref()
                .is_none_or(|rows| process_rows_match(rows, root_pid, &specs, now_ms));
            (rows, matched)
        })
        .await
        .unwrap_or((None, true));
        self.0 = Some(rows);
        matched
    }
}

async fn fetch_incremental_executor_metadatas(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    id: &str,
    trajectory_id: &str,
) -> Result<Option<Vec<Value>>> {
    let mut cached: Vec<SlimExecMeta> = {
        let cache = META_CACHE.lock().await;
        cache
            .iter()
            .find(|(cid, tid, _, _)| cid == id && tid == trajectory_id)
            .map(|(_, _, metas, _)| metas.clone())
            .unwrap_or_default()
    };
    let mut start_offset = cached.len().saturating_sub(1);
    let mut retried_from_zero = false;

    loop {
        cached.truncate(start_offset);
        let mut cursor = start_offset;
        let mut diverged = false;
        loop {
            if cached.len() >= 20_000 {
                return Ok(None);
            }
            let page = query(
                client,
                port,
                token,
                "GetCascadeTrajectoryExecutorMetadatas",
                json!({"cascadeId": id, "executorMetadataOffset": cursor}),
            )
            .await?;
            let Some(batch) = page["executorMetadata"]
                .as_array()
                .or_else(|| page["executorMetadatas"].as_array())
                .filter(|b| !b.is_empty())
            else {
                if cursor == start_offset && start_offset > 0 && !retried_from_zero {
                    diverged = true;
                }
                break;
            };
            let mut parsed_batch = Vec::with_capacity(batch.len());
            for raw in batch {
                let Some(slim) = SlimExecMeta::from_value(raw) else {
                    return Ok(None);
                };
                parsed_batch.push(slim);
            }
            if cursor == start_offset && start_offset > 0 && !retried_from_zero {
                // Verify overlap continuity when possible by ensuring no duplicate pre-anchor ID.
                if cached
                    .last()
                    .is_some_and(|prev| prev.execution_id == parsed_batch[0].execution_id)
                {
                    diverged = true;
                    break;
                }
            }
            cursor += parsed_batch.len();
            cached.extend(parsed_batch);
        }
        if diverged {
            retried_from_zero = true;
            start_offset = 0;
            cached.clear();
            continue;
        }
        break;
    }

    let serialized: Vec<Value> = cached.iter().map(SlimExecMeta::to_value).collect();
    {
        let mut cache = META_CACHE.lock().await;
        cache.retain(|(cid, _, _, _)| cid != id);
        cache.push_back((
            id.to_owned(),
            trajectory_id.to_owned(),
            cached,
            std::time::Instant::now(),
        ));
        while cache.len() > 32 || cache.iter().map(|(_, _, m, _)| m.len()).sum::<usize>() > 32_768 {
            cache.pop_front();
        }
    }
    Ok(Some(serialized))
}

async fn fetch_incremental_turn_trajectory(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    id: &str,
    summary: &Value,
) -> Result<Option<Value>> {
    let Some(total) = summary["stepCount"]
        .as_u64()
        .filter(|&n| n > 0 && n <= 200_000)
    else {
        return Ok(None);
    };
    let Some(turn_offset) = summary["lastUserInputStepIndex"]
        .as_u64()
        .filter(|&off| off < total)
    else {
        return Ok(None);
    };
    let cached_unsettled_offset = {
        let cache = CACHE.lock().await;
        cache
            .iter()
            .find(|(key, _, _, _)| key == id)
            .map(|(_, _, s, _)| s.settled_count)
            .filter(|&settled| settled < turn_offset && turn_offset - settled <= 256)
    };
    let start_offset = cached_unsettled_offset.unwrap_or(turn_offset);
    let total_usize = total as usize;
    let offset_usize = start_offset as usize;
    let mut steps = Vec::new();
    while offset_usize + steps.len() < total_usize && steps.len() < 50_000 {
        let more = query(
            client,
            port,
            token,
            "GetCascadeTrajectorySteps",
            json!({"cascadeId": id, "stepOffset": offset_usize + steps.len()}),
        )
        .await?;
        let Some(batch) = more["steps"].as_array().filter(|b| !b.is_empty()) else {
            break;
        };
        steps.extend(batch.iter().cloned());
    }
    if offset_usize + steps.len() != total_usize {
        return Ok(None);
    }
    let trajectory_id = summary["trajectoryId"].as_str().unwrap_or("");
    let Some(metas) =
        fetch_incremental_executor_metadatas(client, port, token, id, trajectory_id).await?
    else {
        return Ok(None);
    };
    Ok(Some(json!({
        "status": summary["status"],
        "stepOffset": start_offset,
        "numTotalSteps": total,
        "trajectory": {
            "cascadeId": id,
            "trajectoryId": summary["trajectoryId"],
            "steps": steps,
            "executorMetadatas": metas,
        }
    })))
}

async fn fetch_probe_trajectory(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    id: &str,
    summary: &Value,
) -> Result<Value> {
    if let Ok(Some(incremental)) =
        fetch_incremental_turn_trajectory(client, port, token, id, summary).await
    {
        return Ok(incremental);
    }
    fetch_complete_trajectory(client, port, token, id).await
}

async fn fetch_complete_trajectory(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    id: &str,
) -> Result<Value> {
    let mut response = query(
        client,
        port,
        token,
        "GetCascadeTrajectory",
        json!({"cascadeId": id, "disableRehydration": true}),
    )
    .await?;
    let total = response["numTotalSteps"].as_u64().unwrap_or_else(|| {
        response["trajectory"]["steps"]
            .as_array()
            .map_or(0, Vec::len) as u64
    }) as usize;
    let mut current_len = response["trajectory"]["steps"]
        .as_array()
        .map_or(0, Vec::len);
    while current_len < total && current_len < 50_000 {
        let more = query(
            client,
            port,
            token,
            "GetCascadeTrajectorySteps",
            json!({"cascadeId": id, "stepOffset": current_len}),
        )
        .await?;
        let Some(batch) = more["steps"].as_array().filter(|b| !b.is_empty()) else {
            break;
        };
        if let Some(steps) = response["trajectory"]["steps"].as_array_mut() {
            steps.extend(batch.iter().cloned());
            current_len = steps.len();
        } else {
            break;
        }
    }
    anyhow::ensure!(current_len >= total, "Antigravity trajectory is incomplete");
    Ok(response)
}
async fn scan_offline_stores(
    only: Option<&str>,
    include_primary_offline: bool,
) -> Result<NativeScan> {
    let target = only.map(str::to_owned);
    agenthub_core::read_tasks::spawn_blocking(move || -> Result<NativeScan> {
        let paths = AntigravityPaths::default_for_user()?;
        let mut combined = NativeScan::default();
        let mut seen_ids = BTreeSet::new();
        if let Some(cli) = paths.cli_store() {
            if cli.home.is_dir() {
                match antigravity::sessions::scan_offline_store(&cli, target.as_deref()) {
                    Ok(cli_scan) => {
                        for s in cli_scan.streams {
                            seen_ids.insert(s.id.clone());
                            combined.streams.push(s);
                        }
                        combined.errors += cli_scan.errors;
                    }
                    Err(_) => combined.errors += 1,
                }
            }
        }
        if include_primary_offline && paths.home.is_dir() {
            let primary = AntigravityPaths::offline(paths.home);
            match antigravity::sessions::scan_offline_store(&primary, target.as_deref()) {
                Ok(p_scan) => {
                    for s in p_scan.streams {
                        if seen_ids.insert(s.id.clone()) {
                            combined.streams.push(s);
                        }
                    }
                    combined.errors += p_scan.errors;
                }
                Err(_) => combined.errors += 1,
            }
        }
        Ok(combined)
    })
    .await?
}

/// Whether an offline read of the hook's conversation can stop: it found the
/// conversation with an event or nothing left unsettled. Stop may run before
/// the store holds the conversation, or while it is being written, so a
/// missing or unreadable conversation is read again.
fn offline_target_settled(scan: &NativeScan) -> bool {
    scan.streams
        .first()
        .is_some_and(|s| !s.events.is_empty() || s.settled_count == s.record_count)
}

async fn scan_offline_one_with_retry(
    cascade_id: &str,
    include_primary_offline: bool,
) -> Result<NativeScan> {
    let mut last_scan = NativeScan::default();
    for attempt in 0..8 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let scan = scan_offline_stores(Some(cascade_id), include_primary_offline).await?;
        let settled = offline_target_settled(&scan);
        last_scan = scan;
        if settled {
            break;
        }
    }
    Ok(last_scan)
}

/// The command line's store alone, without asking the running app.
pub(crate) async fn scan_cli() -> Result<NativeScan> {
    scan_offline_stores(None, false).await
}

pub(crate) async fn scan() -> Result<NativeScan> {
    match connect_all().await {
        Ok((client, instances)) => {
            let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
            for (_, _, summaries) in &instances {
                if let Some(map) = summaries["trajectorySummaries"].as_object() {
                    for (id, summary) in map {
                        if !is_subtrajectory(id, summary) {
                            *id_counts.entry(id.clone()).or_insert(0) += 1;
                        }
                    }
                }
            }
            let ambiguous_ids: BTreeSet<String> = id_counts
                .into_iter()
                .filter_map(|(id, count)| (count > 1).then_some(id))
                .collect();
            let mut live_scan = NativeScan {
                streams: Vec::new(),
                errors: ambiguous_ids.len(),
                needs_followup: false,
            };
            for (endpoint, port, mut summaries) in instances {
                if !ambiguous_ids.is_empty() {
                    if let Some(map) = summaries["trajectorySummaries"].as_object_mut() {
                        for amb in &ambiguous_ids {
                            map.remove(amb);
                        }
                    }
                }
                match scan_at(
                    &client,
                    port,
                    &endpoint.token,
                    endpoint.pid,
                    &summaries,
                    None,
                )
                .await
                {
                    Ok(part) => {
                        live_scan.streams.extend(part.streams);
                        live_scan.errors += part.errors;
                    }
                    Err(_) => {
                        live_scan.errors += 1;
                    }
                }
            }
            let cli_scan = scan_offline_stores(None, false).await?;
            if !cli_scan.streams.is_empty() {
                let cli_ids: BTreeSet<String> =
                    cli_scan.streams.iter().map(|s| s.id.clone()).collect();
                live_scan.streams.retain(|s| !cli_ids.contains(&s.id));
                live_scan.streams.extend(cli_scan.streams);
            }
            live_scan.errors += cli_scan.errors;
            Ok(live_scan)
        }
        Err(_) => scan_offline_stores(None, !cfg!(target_os = "macos")).await,
    }
}

/// The running app instance that has a conversation loaded.
struct LiveOwner {
    client: reqwest::Client,
    endpoint: Endpoint,
    port: u16,
    summaries: Value,
}

enum Owner {
    Live(LiveOwner),
    /// Several instances have it loaded; none of them can be trusted.
    Several,
    /// No instance among these process IDs has it loaded.
    None(BTreeSet<u32>),
}

/// Fails when no instance answers.
async fn session_owner(cascade_id: &str) -> Result<Owner> {
    let (client, instances) = connect_all().await?;
    let answered = instances.iter().map(|(server, _, _)| server.pid).collect();
    let mut matching = instances
        .into_iter()
        .filter(|(_, _, value)| value["trajectorySummaries"].get(cascade_id).is_some());
    Ok(match (matching.next(), matching.next()) {
        (Some((endpoint, port, summaries)), None) => Owner::Live(LiveOwner {
            client,
            endpoint,
            port,
            summaries,
        }),
        (Some(_), Some(_)) => Owner::Several,
        (None, _) => Owner::None(answered),
    })
}

pub(crate) async fn scan_one(cascade_id: &str) -> Result<NativeScan> {
    if AntigravityPaths::is_cli_only_session_default(cascade_id) {
        return scan_offline_one_with_retry(cascade_id, false).await;
    }
    let LiveOwner {
        client,
        endpoint,
        port,
        mut summaries,
    } = match session_owner(cascade_id).await {
        Ok(Owner::Live(owner)) => owner,
        Ok(Owner::Several) => {
            return Ok(NativeScan {
                errors: 1,
                ..Default::default()
            })
        }
        Ok(Owner::None(_)) | Err(_) => {
            return scan_offline_one_with_retry(cascade_id, !cfg!(target_os = "macos")).await
        }
    };
    let mut last_scan = NativeScan::default();
    for attempt in 0..8 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            summaries = query(
                &client,
                port,
                &endpoint.token,
                "GetAllCascadeTrajectories",
                json!({"excludeSubtrajectories": false}),
            )
            .await?;
        }
        let scan = scan_at(
            &client,
            port,
            &endpoint.token,
            endpoint.pid,
            &summaries,
            Some(cascade_id),
        )
        .await?;
        let settled = scan
            .streams
            .first()
            .is_some_and(|s| !s.events.is_empty() || s.settled_count == s.record_count);
        last_scan = scan;
        if settled {
            break;
        }
    }
    Ok(last_scan)
}

async fn fetch_subagent_trajectory(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    id: &str,
    summary: Option<&Value>,
) -> Result<Vec<Value>> {
    let mut response = fetch_complete_trajectory(client, port, token, id).await?;
    let steps = response["trajectory"]["steps"]
        .as_array_mut()
        .context("Antigravity subagent trajectory is unavailable")?;
    anyhow::ensure!(
        !steps.is_empty()
            && summary
                .and_then(|value| value["stepCount"].as_u64())
                .is_none_or(|total| steps.len() as u64 >= total),
        "Antigravity subagent trajectory is incomplete"
    );
    Ok(std::mem::take(steps))
}

async fn inspect_background_tasks(
    processes: &mut ProcessSnapshot,
    pid: u32,
    work: &antigravity::TurnPendingWork,
    now_ms: i64,
) -> (BTreeMap<String, antigravity::TaskLiveness>, bool) {
    let mut tasks = BTreeMap::new();
    let mut has_active_child_processes = false;
    let pending_logs = work.task_logs();
    if !pending_logs.is_empty() {
        tasks = agenthub_core::read_tasks::spawn_blocking(move || {
            pending_logs
                .into_iter()
                .filter_map(|(tid, uri)| inspect_task_log(&uri).map(|l| (tid, l)))
                .collect()
        })
        .await
        .unwrap_or_default();
    }
    let untracked_specs = work.untracked_commands(&tasks);
    if !untracked_specs.is_empty() {
        has_active_child_processes = processes.may_run(pid, untracked_specs, now_ms).await;
    }
    (tasks, has_active_child_processes)
}

type ChildrenByParent<'a> = BTreeMap<&'a str, Vec<&'a str>>;

fn index_children_by_parent(summaries: &serde_json::Map<String, Value>) -> ChildrenByParent<'_> {
    let mut children: ChildrenByParent<'_> = BTreeMap::new();
    for (id, summary) in summaries {
        if let Some(parent) = antigravity::sessions::live_parent(id, summary) {
            children.entry(parent).or_default().push(id);
        }
    }
    children
}

/// Only the current turn's steps are loaded from the app; its database knows
/// the commands that earlier turns left running.
async fn commands_still_running(id: &str) -> Result<Vec<Value>> {
    let id = id.to_owned();
    agenthub_core::read_tasks::spawn_blocking(move || {
        let store = AntigravityPaths::default_for_user()?;
        antigravity::sessions::running_command_steps(&store, &id)
    })
    .await?
}

#[allow(clippy::too_many_arguments)]
async fn load_trajectory_with_context(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    pid: u32,
    id: &str,
    summary: &Value,
    summaries: &serde_json::Map<String, Value>,
    children_by_parent: &ChildrenByParent<'_>,
    mut subagents: BTreeMap<String, antigravity::SubagentLiveness>,
    now_ms: i64,
    inspect_background: bool,
) -> Result<(Value, antigravity::TrajectoryLivenessContext)> {
    let mut processes = ProcessSnapshot::default();
    let has_active_subagents = subagents.values().any(|s| s.active);
    let response = fetch_probe_trajectory(client, port, token, id, summary).await?;
    let mut tasks = BTreeMap::new();
    let mut has_active_child_processes = false;
    let root_mod_ms = agenthub_core::native_probe::timestamp(&summary["lastModifiedTime"])
        .or_else(|| agenthub_core::native_probe::timestamp(&summary["createdTime"]))
        .unwrap_or(0);
    let max_sub_mod_ms = subagents
        .values()
        .filter_map(|s| s.last_modified_ms)
        .max()
        .unwrap_or(0);
    let recent_activity = root_mod_ms == 0
        || root_mod_ms
            .max(max_sub_mod_ms)
            .ge(&now_ms.saturating_sub(agenthub_core::native_probe::BACKGROUND_HOLD_CAP_MS));
    let mut earlier_tasks = Vec::new();
    if inspect_background && recent_activity {
        if response["stepOffset"].as_u64().unwrap_or(0) > 0 {
            earlier_tasks = commands_still_running(id).await?;
        }
        if let Some(steps) = response["trajectory"]["steps"].as_array() {
            let summary_traj_id = summary["trajectoryId"].as_str().unwrap_or("");
            let work =
                antigravity::collect_turn_pending_work(id, summary_traj_id, &earlier_tasks, steps);
            (tasks, has_active_child_processes) =
                inspect_background_tasks(&mut processes, pid, &work, now_ms).await;

            let mut queue: VecDeque<String> = work.subagent_ids().map(str::to_owned).collect();
            let mut visited: BTreeSet<String> = queue.iter().cloned().collect();
            visited.insert(id.to_owned());
            struct InspectedSubagent {
                id: String,
                work: antigravity::TurnPendingWork,
                tasks: BTreeMap<String, antigravity::TaskLiveness>,
                active_children: bool,
                children: BTreeSet<String>,
            }
            let mut inspected_subagents: Vec<InspectedSubagent> = Vec::new();

            while let Some(sub_id) = queue.pop_front() {
                if subagents.get(&sub_id).is_some_and(|s| s.active) {
                    continue;
                }
                let sub_summary = summaries.get(&sub_id);
                let sub_steps =
                    fetch_subagent_trajectory(client, port, token, &sub_id, sub_summary).await?;
                let sub_traj_id = sub_summary
                    .and_then(|s| s["trajectoryId"].as_str())
                    .unwrap_or("")
                    .to_owned();
                let work =
                    antigravity::collect_turn_pending_work(&sub_id, &sub_traj_id, &[], &sub_steps);
                let (sub_tasks, sub_active_children) =
                    inspect_background_tasks(&mut processes, pid, &work, now_ms).await;
                let mut children: BTreeSet<String> =
                    work.subagent_ids().map(str::to_owned).collect();
                let settled_senders: BTreeSet<&str> = sub_steps
                    .iter()
                    .filter(|s| s["type"] == "CORTEX_STEP_TYPE_SYSTEM_MESSAGE")
                    .filter_map(|s| {
                        s["systemMessage"]["agentMessage"]["sender"]
                            .as_str()
                            .or_else(|| s["systemMessage"]["sender"].as_str())
                            .filter(|v| !v.is_empty())
                    })
                    .collect();
                for child in children_by_parent
                    .get(sub_id.as_str())
                    .into_iter()
                    .flatten()
                {
                    if !settled_senders.contains(child) {
                        children.insert((*child).to_owned());
                    }
                }
                for child_id in &children {
                    if let Some(child_summary) = summaries.get(child_id) {
                        subagents.entry(child_id.clone()).or_insert_with(|| {
                            antigravity::SubagentLiveness {
                                active: summary_is_active(child_summary),
                                unsettled_background: false,
                                last_modified_ms: agenthub_core::native_probe::timestamp(
                                    &child_summary["lastModifiedTime"],
                                )
                                .or_else(|| {
                                    agenthub_core::native_probe::timestamp(
                                        &child_summary["createdTime"],
                                    )
                                }),
                            }
                        });
                    }
                    if visited.insert(child_id.clone()) {
                        queue.push_back(child_id.clone());
                    }
                }
                inspected_subagents.push(InspectedSubagent {
                    id: sub_id.clone(),
                    work,
                    tasks: sub_tasks,
                    active_children: sub_active_children,
                    children,
                });
            }

            for item in inspected_subagents.into_iter().rev() {
                let child_unsettled = item.children.iter().any(|cid| {
                    subagents
                        .get(cid)
                        .is_some_and(|s| s.active || s.unsettled_background)
                });
                if child_unsettled
                    || item.work.is_unsettled(
                        &item.id,
                        &subagents,
                        &item.tasks,
                        item.active_children,
                        Some(now_ms),
                    )
                {
                    subagents.entry(item.id).or_default().unsettled_background = true;
                }
            }
        }
    }
    let ctx = antigravity::TrajectoryLivenessContext {
        has_active_subagents,
        has_active_child_processes,
        now_ms: Some(now_ms),
        subagents,
        tasks,
        earlier_tasks,
    };
    Ok((response, ctx))
}

/// Loads a conversation from its instance with everything its state depends on.
async fn load_live_conversation(
    owner: &LiveOwner,
    cascade_id: &str,
) -> Result<(Value, Value, antigravity::TrajectoryLivenessContext)> {
    let summaries = owner.summaries["trajectorySummaries"]
        .as_object()
        .context("missing Antigravity summaries")?;
    let summary = summaries
        .get(cascade_id)
        .context("missing Antigravity session")?;
    let subagents = collect_subagents_by_root(summaries)
        .remove(cascade_id)
        .unwrap_or_default();
    let (response, ctx) = load_trajectory_with_context(
        &owner.client,
        owner.port,
        &owner.endpoint.token,
        owner.endpoint.pid,
        cascade_id,
        summary,
        summaries,
        &index_children_by_parent(summaries),
        subagents,
        jiff::Timestamp::now().as_millisecond(),
        true,
    )
    .await?;
    Ok((summary.clone(), response, ctx))
}

pub(crate) async fn diagnose(cascade_id: &str, db: &agenthub_core::db::PanelDb) -> Result<Value> {
    let db_cursor = db.native_probe_stream_cursor(
        agenthub_core::native_probe::NativeProvider::Antigravity,
        cascade_id,
    )?;
    if !AntigravityPaths::is_cli_only_session_default(cascade_id) {
        match session_owner(cascade_id).await {
            Ok(Owner::Live(owner)) => {
                let (summary, response, ctx) = load_live_conversation(&owner, cascade_id).await?;
                return antigravity::diagnose_trajectory(
                    cascade_id, &summary, &response, &ctx, db_cursor,
                );
            }
            Ok(Owner::Several) => {
                anyhow::bail!("Antigravity session {cascade_id} is loaded in multiple instances")
            }
            Ok(Owner::None(_)) | Err(_) => {}
        }
    }
    let offline = scan_offline_stores(Some(cascade_id), true).await?;
    let stream = offline
        .streams
        .into_iter()
        .next()
        .with_context(|| format!("missing Antigravity session {cascade_id}"))?;
    Ok(json!({
        "cascadeId": cascade_id,
        "mode": "offline",
        "recordCount": stream.record_count,
        "settledCount": stream.settled_count,
        "cursor": db_cursor,
        "eventsCount": stream.events.len(),
    }))
}
/// Whether an event was read from the conversation's files, not from the app.
fn is_offline_event(delivery: &NativeDelivery) -> bool {
    delivery.event.turn_id.starts_with("cli-")
        || AntigravityPaths::is_cli_only_session_default(&delivery.thread_id)
}

/// The app's records of a held completion whose app has quit. `None` while
/// that is not certain: a server that does not answer may still have it.
fn read_records_after_exit(
    store: &AntigravityPaths,
    running: Option<BTreeSet<u32>>,
    answered: &BTreeSet<u32>,
    delivery: &NativeDelivery,
) -> Result<Option<NativeScan>> {
    if !running.is_some_and(|running| running.is_subset(answered)) {
        return Ok(None);
    }
    let stream =
        antigravity::sessions::offline_app_stream(store, &delivery.thread_id, &delivery.event)?;
    Ok(stream.map(|stream| NativeScan {
        streams: vec![stream],
        ..Default::default()
    }))
}

async fn records_after_exit(
    delivery: &NativeDelivery,
    answered: BTreeSet<u32>,
) -> Result<Option<NativeScan>> {
    let delivery = delivery.clone();
    agenthub_core::read_tasks::spawn_blocking(move || {
        read_records_after_exit(
            &AntigravityPaths::default_for_user()?,
            antigravity::sessions::running_server_ids(),
            &answered,
            &delivery,
        )
    })
    .await?
}

fn work_after_exit(
    records: Option<&NativeScan>,
    delivery: &NativeDelivery,
) -> Result<BackgroundWork> {
    Ok(match records {
        Some(records) if super::provider_monitor::native_event_current(records, delivery)? => {
            BackgroundWork::Exited
        }
        Some(_) => BackgroundWork::Superseded,
        None => BackgroundWork::Unknown,
    })
}

/// The background work the turn behind a held completion left running.
pub(crate) async fn background_work(delivery: &NativeDelivery) -> Result<BackgroundWork> {
    let id = delivery.thread_id.as_str();
    if is_offline_event(delivery) {
        let (id, event) = (id.to_owned(), delivery.event.clone());
        return agenthub_core::read_tasks::spawn_blocking(move || {
            let paths = AntigravityPaths::default_for_user()?;
            let store = AntigravityPaths::offline(paths.store_for_id(&id).home);
            antigravity::sessions::offline_background_work(&store, &id, &event)
        })
        .await?;
    }
    let answered = match session_owner(id).await {
        Ok(Owner::Live(owner)) => {
            let (summary, response, ctx) = load_live_conversation(&owner, id).await?;
            return antigravity::background_work(id, &summary, &response, &ctx, &delivery.event);
        }
        Ok(Owner::Several) => return Ok(BackgroundWork::Unknown),
        Ok(Owner::None(answered)) => answered,
        Err(_) => BTreeSet::new(),
    };
    let records = records_after_exit(delivery, answered).await?;
    work_after_exit(records.as_ref(), delivery)
}

pub(crate) async fn source_current(delivery: &NativeDelivery) -> Result<bool> {
    if is_offline_event(delivery) {
        let scan = scan_offline_stores(
            Some(&delivery.thread_id),
            !cfg!(target_os = "macos")
                && !AntigravityPaths::is_cli_only_session_default(&delivery.thread_id),
        )
        .await?;
        return super::provider_monitor::native_event_current(&scan, delivery);
    }
    let (answered, unavailable) = match session_owner(&delivery.thread_id).await {
        Ok(Owner::Live(owner)) => return live_source_current(&owner, delivery).await,
        Ok(Owner::Several) => anyhow::bail!("Antigravity native owner ambiguous across instances"),
        Ok(Owner::None(answered)) => (answered, None),
        Err(error) => (BTreeSet::new(), Some(error)),
    };
    // A completion held for a command outlives the app that ran it.
    if delivery.event.background {
        let records = records_after_exit(delivery, answered)
            .await?
            .context("Antigravity native owner unavailable")?;
        return super::provider_monitor::native_event_current(&records, delivery);
    }
    unavailable.map_or(Ok(false), Err)
}

async fn live_source_current(owner: &LiveOwner, delivery: &NativeDelivery) -> Result<bool> {
    let scan = scan_at(
        &owner.client,
        owner.port,
        &owner.endpoint.token,
        owner.endpoint.pid,
        &owner.summaries,
        Some(&delivery.thread_id),
    )
    .await?;
    super::provider_monitor::native_event_current(&scan, delivery)
}

async fn scan_at(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    pid: u32,
    value: &Value,
    only: Option<&str>,
) -> Result<NativeScan> {
    let summaries = value["trajectorySummaries"]
        .as_object()
        .context("missing Antigravity summaries")?;
    ensure!(
        summaries.len() <= 5000,
        "Antigravity source inventory exceeds limit"
    );
    let (host_paths, disk_subagents) = agenthub_core::read_tasks::spawn_blocking(|| {
        let paths = AntigravityPaths::default_for_user().ok();
        let subs = paths
            .as_ref()
            .map(AntigravityPaths::collect_all_known_subagents)
            .unwrap_or_default();
        (paths, subs)
    })
    .await
    .unwrap_or_default();
    let subagents_by_root = collect_subagents_by_root(summaries);
    let children_by_parent = index_children_by_parent(summaries);
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let mut scan = NativeScan::default();
    for (id, summary) in summaries {
        if is_subtrajectory(id, summary) {
            continue;
        }
        if only.is_some_and(|target| target != id) {
            continue;
        }
        if host_paths
            .as_ref()
            .is_some_and(|p| p.should_exclude_from_desktop_live_scan(id, &disk_subagents))
        {
            continue;
        }
        let subagents = subagents_by_root.get(id).cloned().unwrap_or_default();
        let has_active_subagents = subagents.values().any(|s| s.active);
        let signature = hex::encode(Sha256::digest(serde_json::to_vec(&json!([
            pid,
            summary,
            has_active_subagents
        ]))?));
        let is_active = summary_is_active(summary) || has_active_subagents;
        // Revalidation (`only.is_some()`) always obtains fresh native terminal / interaction state.
        // Settled idle streams (including idle trailing questions / awaiting /plan) reuse CACHE until
        // `summary` or subagent liveness changes `signature`.
        let cached = if only.is_none() && !is_active {
            let mut cache = CACHE.lock().await;
            cache
                .iter_mut()
                .find(|(key, sig, s, _)| {
                    key == id
                        && sig == &signature
                        && s.record_count == s.settled_count
                        && !s.events.iter().any(|e| e.kind == "authorization")
                })
                .map(|(_, _, s, touched)| {
                    *touched = std::time::Instant::now();
                    s.clone()
                })
        } else {
            None
        };
        if let Some(snapshot) = cached {
            scan.streams.push(snapshot);
            continue;
        }
        if antigravity::identity(id, summary).is_err() {
            scan.errors += 1;
            continue;
        }
        let result = load_trajectory_with_context(
            client,
            port,
            token,
            pid,
            id,
            summary,
            summaries,
            &children_by_parent,
            subagents,
            now_ms,
            !is_active,
        )
        .await
        .and_then(|(response, ctx)| {
            antigravity::snapshot_with_context(id, summary, &response, &ctx)
        });
        match result {
            Ok(snapshot) => {
                let mut cache = CACHE.lock().await;
                cache.retain(|(key, _, _, _)| key != id);
                cache.push_back((
                    id.clone(),
                    signature,
                    snapshot.clone(),
                    std::time::Instant::now(),
                ));
                while cache.len() > 64
                    || cache
                        .iter()
                        .map(|(_, _, s, _)| {
                            s.events
                                .iter()
                                .map(|e| e.body.len() + e.turn_id.len() + 256)
                                .sum::<usize>()
                        })
                        .sum::<usize>()
                        > 32 * 1024 * 1024
                {
                    cache.pop_front();
                }
                scan.streams.push(snapshot);
            }
            Err(_) => scan.errors += 1,
        }
    }
    Ok(scan)
}

#[cfg(test)]
mod tests;
