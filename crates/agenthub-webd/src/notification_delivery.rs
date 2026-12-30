//! Durable Bark delivery claims and bounded retries; credentials stay outside the queue.
use super::{
    async_question_monitor, bark, codex_completion_monitor,
    provider_monitor::{HOOK_READS, HOOK_REREAD_DELAY},
    question_monitor, ProbeBarkOutcome, ProbeBarkRequest,
};
use agenthub_core::{
    claude::{
        ClaudeHandover, ClaudeNotificationContext, ClaudeNotificationState, ClaudePermissionTarget,
    },
    codex,
    config::Config,
    db::{CodexStage, NativeDelivery, NotificationDelivery, NotificationLease, PanelDb},
    native_probe::{self, BackgroundWork, HoldDecision},
    probe::ProbeBuiltEvent,
    services::{probe as probe_service, settings::PROBE_BARK_DEVICE_KEY_SETTING},
};
use anyhow::Result;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::Metadata,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum Source {
    Test,
    GithubCi {
        event: agenthub_core::github_ci::Event,
    },
    Codex {
        event: Box<ProbeBuiltEvent>,
        fingerprint: Option<SourceProof>,
        #[serde(default)]
        original_body: Option<String>,
    },
    Native {
        delivery: NativeDelivery,
    },
    ClaudeHook {
        hook: super::claude_hook::HookEvent,
        proof: Option<SourceProof>,
        verified: bool,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Candidate {
    source: Source,
    request: ProbeBarkRequest,
    event_ms: i64,
    #[serde(default, rename = "chunks", skip_serializing_if = "Option::is_none")]
    legacy_chunks: Option<Vec<String>>,
    instance_id: String,
    target_fingerprint: String,
}

impl Candidate {
    /// Whether this Codex event still lacks the proof of its rollout.
    fn unproven(&self) -> bool {
        matches!(
            self.source,
            Source::Codex {
                fingerprint: None,
                ..
            }
        )
    }

    /// Whether this completion waits for the commands its turn left running.
    fn held(&self) -> bool {
        match &self.source {
            Source::Codex { event, .. } => event.payload[CODEX_BACKGROUND_FIELD] == true,
            Source::Native { delivery } => delivery.event.background,
            Source::ClaudeHook { hook, .. } => hook.background == Some(true),
            Source::Test | Source::GithubCi { .. } => false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct SourceProof {
    identity: String,
    length: u64,
    digest: String,
    #[serde(default)]
    record_count: Option<u64>,
}

fn is_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// Digest of the first `length` bytes, or `None` when there are fewer.
fn prefix_digest(file: &mut std::fs::File, length: u64) -> Result<Option<String>> {
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let count = std::io::copy(&mut file.take(length), &mut digest)?;
    Ok((count == length).then(|| hex::encode(digest.finalize())))
}

/// Proof of what a source holds now.
fn source_proof(path: &Path, record_count: Option<u64>) -> Result<Option<SourceProof>> {
    let Some((mut file, meta)) = open_regular(path)? else {
        return Ok(None);
    };
    let identity = native_probe::file_identity(path)?;
    let length = meta.len();
    Ok(prefix_digest(&mut file, length)?.map(|digest| SourceProof {
        identity,
        length,
        digest,
        record_count,
    }))
}

/// Opens a source that is still the proven file and at most grew since.
/// `None` means it no longer is; an error says nothing about it.
fn open_proven(path: &Path, proof: &SourceProof) -> Result<Option<(std::fs::File, Metadata)>> {
    let Some((mut file, meta)) = open_regular(path)? else {
        return Ok(None);
    };
    match native_probe::file_identity(path) {
        Ok(identity) if identity == proof.identity => {}
        Ok(_) => return Ok(None),
        Err(error) if is_not_found(&error) => return Ok(None),
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let same_file = std::fs::symlink_metadata(path)
            .is_ok_and(|now| (now.dev(), now.ino()) == (meta.dev(), meta.ino()));
        if !same_file {
            return Ok(None);
        }
    }
    let proven = prefix_digest(&mut file, proof.length)?.as_deref() == Some(&proof.digest);
    Ok(proven.then_some((file, meta)))
}

fn same_source(path: &Path, proof: &SourceProof) -> Result<bool> {
    Ok(open_proven(path, proof)?.is_some())
}

/// `None` when the thread has no rollout; an error says nothing about it.
fn codex_fingerprint(config: &Config, event: &ProbeBuiltEvent) -> Result<Option<SourceProof>> {
    let Some(id) = event.thread_id.as_deref() else {
        return Ok(None);
    };
    let paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
    let thread = codex::notification_thread_header(&paths, id)?;
    match thread.and_then(|thread| thread.rollout_path) {
        Some(path) => source_proof(&path, None),
        None => Ok(None),
    }
}

fn claude_proof(
    hook: &super::claude_hook::HookEvent,
    context: &ClaudeNotificationContext,
) -> Result<SourceProof> {
    source_proof(&hook.path, Some(context.stream.record_count))?
        .filter(|proof| proof.identity == context.stream.identity)
        .ok_or_else(|| anyhow::anyhow!("source changed"))
}

fn target_fingerprint(config: &Config, secret: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(config.probe.notifications.server_url.trim().as_bytes());
    hash.update([0]);
    hash.update(secret);
    hex::encode(hash.finalize())
}

fn queued_candidate(
    config: &Config,
    db: &PanelDb,
    source: Source,
    request: ProbeBarkRequest,
    event_ms: i64,
) -> Result<Candidate> {
    let secret = db
        .get_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING)?
        .unwrap_or_default();
    Ok(Candidate {
        source,
        legacy_chunks: None,
        request,
        event_ms,
        instance_id: db.notification_instance_id()?,
        target_fingerprint: target_fingerprint(config, &secret),
    })
}

/// Payload field of a Codex completion whose turn left commands running.
pub(crate) const CODEX_BACKGROUND_FIELD: &str = "background_work";

pub(crate) fn codex_key(event: &ProbeBuiltEvent) -> String {
    async_question_monitor::delivery_key(event)
        .or_else(|| question_monitor::delivery_key(event))
        .unwrap_or_else(|| format!("codex:{}:{}", event.dedupe_namespace, event.dedupe_key))
}

pub(crate) async fn github_ci(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    event: agenthub_core::github_ci::Event,
) -> Result<()> {
    let config = &db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
    let key = event.key();
    if !agenthub_core::github_ci::event_current(db, config, &event)? {
        return Ok(());
    }
    let run = &event.run;
    let (title, body) = run.notification_text(&config.codex.host_label);
    let request = super::ProbeBarkRequest {
        title,
        body: super::notification_format::redacted_summary(&body),
        url: Some(run.html_url.clone()),
        dedupe_key: key.clone(),
        presentation: Some(super::notification_format::Presentation {
            provider: "GitHub CI".into(),
            urgent: false,
        }),
    };
    let candidate = queued_candidate(
        config,
        db,
        Source::GithubCi { event },
        request,
        Timestamp::now().as_millisecond(),
    )?;
    deliver(
        load_config,
        config,
        db,
        &key,
        &candidate,
        &[],
        Duration::from_secs(8),
    )
    .await?;
    Ok(())
}

fn build_codex_candidate(
    config: &Config,
    db: &PanelDb,
    event: &ProbeBuiltEvent,
) -> Result<(String, Candidate)> {
    let key = codex_key(event);
    let title = event
        .payload
        .get("notification_title")
        .unwrap_or(&event.payload["thread_title"])
        .as_str()
        .unwrap_or("");
    let project = if title.trim().is_empty() || matches!(title.trim(), "未命名会话" | "未命名线程")
    {
        let paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
        event
            .thread_id
            .as_deref()
            .and_then(|id| codex::local_thread_summary(&paths, id).ok().flatten())
            .and_then(|thread| thread.cwd)
            .and_then(|cwd| {
                std::path::Path::new(&cwd)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    let origin_ms = match event.payload["question_created_at_ms"]
        .as_i64()
        .or_else(|| event.payload["feedback_completed_at_ms"].as_i64())
        .or_else(|| event.payload["source_log_ts"].as_i64().map(|ts| ts * 1000))
        .or_else(|| event.payload["notification_source_ms"].as_i64())
    {
        Some(ms) => ms,
        None => db
            .notification_first_seen_ms(&event.dedupe_key)?
            .unwrap_or_else(|| Timestamp::now().as_millisecond()),
    };
    let candidate = queued_candidate(
        config,
        db,
        Source::Codex {
            event: Box::new(event.clone()),
            fingerprint: None,
            original_body: Some(event.bark_body.clone()),
        },
        super::notification_format::request(
            "Codex",
            &event.event_type,
            title,
            &project,
            &event.bark_body,
            &event.dedupe_key,
        ),
        origin_ms,
    )?;
    Ok((key, candidate))
}

fn stored_outcome(db: &PanelDb, key: &str) -> Result<Option<ProbeBarkOutcome>> {
    Ok(db
        .notification_delivery_outcome(key)?
        .and_then(|value| serde_json::from_value(value).ok()))
}

/// The outcome of an event this call does not send itself: how far the queue
/// got with it, or a duplicate once it is settled.
fn queued_outcome(db: &PanelDb, key: &str) -> Result<ProbeBarkOutcome> {
    Ok(stored_outcome(db, key)?
        .filter(|outcome| !outcome.sent && !outcome.skipped)
        .unwrap_or_else(|| ProbeBarkOutcome::skipped("dedupe", true, true, true)))
}

/// Claims the event and sends it before returning, unless it has to wait.
pub(crate) async fn codex_with_claims(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    event: &ProbeBuiltEvent,
    feedback_key: Option<&str>,
    passive_sent: bool,
    timeout: Duration,
) -> Result<(bool, bool, ProbeBarkOutcome)> {
    let (feedback_claimed, dedupe_claimed, claimed) =
        claim_codex(load_config, db, event, feedback_key, passive_sent).await?;
    let bark = match claimed {
        ClaimedCodex::Settled(outcome) => outcome,
        ClaimedCodex::Queued { key, candidate } => {
            process(load_config, db, &key, &candidate, timeout, false).await?
        }
    };
    Ok((feedback_claimed, dedupe_claimed, bark))
}

/// Claims the event and leaves sending it to [`retry_pending_with_config`],
/// which replaces the outcome returned here.
pub(crate) async fn queue_codex_with_claims(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    event: &ProbeBuiltEvent,
    feedback_key: Option<&str>,
    passive_sent: bool,
) -> Result<(bool, bool, ProbeBarkOutcome)> {
    let (feedback_claimed, dedupe_claimed, claimed) =
        claim_codex(load_config, db, event, feedback_key, passive_sent).await?;
    let bark = match claimed {
        ClaimedCodex::Settled(outcome) => outcome,
        ClaimedCodex::Queued { .. } => ProbeBarkOutcome {
            status: Some("queued".into()),
            notifications_enabled: true,
            relevant_switch_enabled: true,
            dedupe_key: Some(event.dedupe_key.clone()),
            ..ProbeBarkOutcome::default()
        },
    };
    Ok((feedback_claimed, dedupe_claimed, bark))
}

enum ClaimedCodex {
    /// Not to be sent now, or not at all.
    Settled(ProbeBarkOutcome),
    Queued {
        key: String,
        candidate: Box<Candidate>,
    },
}

async fn claim_codex(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    event: &ProbeBuiltEvent,
    feedback_key: Option<&str>,
    passive_sent: bool,
) -> Result<(bool, bool, ClaimedCodex)> {
    let config = &db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
    let (key, mut candidate) = build_codex_candidate(config, db, event)?;
    let enabled = config.probe.notifications.enabled;
    let switch_enabled = event_enabled(config, &candidate);
    let turn = codex_completion_monitor::turn_claim(event);
    if !enabled || !switch_enabled || passive_sent {
        let (feedback_claimed, dedupe_claimed, _) = db.claim_and_stage_codex_delivery(
            feedback_key,
            turn.as_ref(),
            &event.dedupe_namespace,
            &event.dedupe_key,
            event.ttl_seconds,
            None,
        )?;
        let outcome = if !enabled || !switch_enabled {
            ProbeBarkOutcome::skipped(
                if enabled {
                    "event_switch_disabled"
                } else {
                    "notifications_disabled"
                },
                enabled,
                switch_enabled,
                false,
            )
        } else {
            ProbeBarkOutcome::skipped("dedupe", enabled, true, true)
        };
        return Ok((
            feedback_claimed,
            dedupe_claimed,
            ClaimedCodex::Settled(outcome),
        ));
    }
    let duplicate =
        || ClaimedCodex::Settled(ProbeBarkOutcome::skipped("dedupe", enabled, true, true));
    if feedback_key.is_none() && db.has_probe_dedupe(&event.dedupe_namespace, &event.dedupe_key)? {
        return Ok((true, false, duplicate()));
    }
    if feedback_key.is_some_and(|fk| db.get_setting(fk).ok().flatten().is_some()) {
        let (feedback_claimed, dedupe_claimed, _) = db.claim_and_stage_codex_delivery(
            feedback_key,
            turn.as_ref(),
            &event.dedupe_namespace,
            &event.dedupe_key,
            event.ttl_seconds,
            None,
        )?;
        if !(feedback_claimed && dedupe_claimed) {
            return Ok((feedback_claimed, dedupe_claimed, duplicate()));
        }
    }
    // Only a delivery that reaches staging needs the rollout proof, so the skips above
    // never hash the file. A rollout that cannot be read leaves the proof to the retry.
    let proof_config = config.clone();
    let proof_event = event.clone();
    let proof = agenthub_core::read_tasks::spawn_blocking(move || {
        codex_fingerprint(&proof_config, &proof_event)
    })
    .await?;
    if let Source::Codex { fingerprint, .. } = &mut candidate.source {
        *fingerprint = proof.ok().flatten();
    }
    let candidate_value = serde_json::to_value(&candidate)?;
    let held = candidate.held();
    let (feedback_claimed, dedupe_claimed, staged) = db.claim_and_stage_codex_delivery(
        feedback_key,
        turn.as_ref(),
        &event.dedupe_namespace,
        &event.dedupe_key,
        event.ttl_seconds,
        Some(CodexStage {
            key: &key,
            event_ms: candidate.event_ms,
            payload: &candidate_value,
            held,
        }),
    )?;
    let claimed = if !(feedback_claimed && dedupe_claimed) {
        duplicate()
    } else if held || !staged {
        ClaimedCodex::Settled(queued_outcome(db, &key)?)
    } else {
        ClaimedCodex::Queued {
            key,
            candidate: Box::new(candidate),
        }
    };
    Ok((feedback_claimed, dedupe_claimed, claimed))
}

/// A native event with everything its queue entry needs already read. A
/// caller prepares it before claiming the event, so an unreadable source
/// leaves the event pending instead of ending it unsent.
pub(crate) struct PreparedNative {
    config: Config,
    key: String,
    candidate: Candidate,
    aliases: Vec<String>,
}

pub(crate) async fn prepare_native(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    delivery: &NativeDelivery,
) -> Result<PreparedNative> {
    let config = db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
    let candidate = queued_candidate(
        &config,
        db,
        Source::Native {
            delivery: delivery.clone(),
        },
        super::notification_format::request(
            match delivery.provider {
                native_probe::NativeProvider::Claude => "Claude Code",
                native_probe::NativeProvider::Grok => "Grok",
                native_probe::NativeProvider::GrokBot => "Grok Bot",
                native_probe::NativeProvider::Antigravity => "Antigravity",
                native_probe::NativeProvider::Dsh => "DSH",
                native_probe::NativeProvider::Pi => "Pi",
            },
            &delivery.event.kind,
            &delivery.title,
            "",
            &delivery.event.body,
            &delivery.event_key,
        ),
        delivery.event.timestamp_ms,
    )?;
    let aliases = if delivery.provider == native_probe::NativeProvider::Claude
        && event_enabled(&config, &candidate)
    {
        let (db, delivery) = (db.clone(), delivery.clone());
        agenthub_core::read_tasks::spawn_blocking(move || claude_aliases(&db, &delivery)).await??
    } else {
        vec![]
    };
    Ok(PreparedNative {
        config,
        key: format!("native:{}", delivery.event_key),
        candidate,
        aliases,
    })
}

pub(crate) async fn native(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    prepared: &PreparedNative,
    timeout: Duration,
) -> Result<ProbeBarkOutcome> {
    deliver(
        load_config,
        &prepared.config,
        db,
        &prepared.key,
        &prepared.candidate,
        &prepared.aliases,
        timeout,
    )
    .await
}

fn event_enabled(config: &Config, candidate: &Candidate) -> bool {
    match &candidate.source {
        Source::Test => true,
        Source::GithubCi { .. } => agenthub_core::github_ci::enabled(config),
        Source::ClaudeHook { hook, .. } => {
            native_probe::NativeProvider::Claude.enabled(config)
                && native_probe::NativeProvider::Claude.event_enabled(config, &hook.kind)
        }
        Source::Codex { event, .. } => {
            config.probe.enabled
                && (event.payload["scan_source"] != "logs_2-turn-error"
                    || config.probe.error_monitor.enabled)
                && probe_service::probe_event_bark_switch_enabled(config, &event.kind)
        }
        Source::Native { delivery } => {
            (!delivery.provider.local_only() || cfg!(target_os = "macos"))
                && delivery.provider.enabled(config)
                && delivery
                    .provider
                    .event_enabled(config, &delivery.event.kind)
        }
    }
}

fn claude_aliases_for_context(
    db: &PanelDb,
    context: &agenthub_core::claude::ClaudeNotificationContext,
    prompt: &str,
    kind: &str,
) -> Result<Vec<String>> {
    let Some(turn) = context.prompts.get(prompt) else {
        return Ok(vec![]);
    };
    let mut aliases =
        db.claude_legacy_delivery_keys(&context.stream.session_key, &turn.turn_id, kind)?;
    aliases.push(format!(
        "native:{}",
        context
            .stream
            .prompt_event_key(prompt, kind, &db.notification_instance_id()?)
    ));
    for event in context.stream.events.iter().filter(|e| {
        e.prompt_id.as_deref() == Some(prompt) && native_probe::event_category(e) == kind
    }) {
        aliases.push(format!("native:{}", context.stream.event_key(event)));
        if kind == "authorization" {
            let mut legacy = event.clone();
            legacy.kind = "reply_needed".into();
            aliases.push(format!("native:{}", context.stream.event_key(&legacy)));
        }
    }
    Ok(aliases)
}

/// The keys a hook may have queued the same event under.
fn claude_aliases(db: &PanelDb, delivery: &NativeDelivery) -> Result<Vec<String>> {
    if !super::claude_hook::config_path().is_some_and(super::claude_hook::installed) {
        return Ok(vec![]);
    }
    let Some(context) = agenthub_core::claude::notification_context_for_key(
        &agenthub_core::claude::ClaudePaths::default_for_user()?,
        &delivery.session_key,
    )?
    else {
        return Ok(vec![]);
    };
    let turn = delivery.event.turn_id.split(':').next().unwrap_or("");
    let Some((prompt, _)) = context
        .prompts
        .iter()
        .find(|(_, p)| !p.ambiguous && p.turn_id == turn)
    else {
        return Ok(vec![]);
    };
    claude_aliases_for_context(
        db,
        &context,
        prompt,
        native_probe::event_category(&delivery.event),
    )
}

pub(super) async fn claude_hook(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    hook: super::claude_hook::HookEvent,
    timeout: Duration,
) -> Result<()> {
    let started = Instant::now();
    let config = &db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
    if !native_probe::NativeProvider::Claude.enabled(config)
        || !native_probe::NativeProvider::Claude.event_enabled(config, &hook.kind)
    {
        return Ok(());
    }
    let key = format!(
        "claude-hook:{}",
        hex::encode(Sha256::digest(format!(
            "{}\0{}\0{}\0{}\0{}\0{}",
            db.notification_instance_id()?,
            hook.path.display(),
            hook.identity.as_deref().unwrap_or(""),
            hook.session_id,
            hook.prompt_id.as_deref().unwrap_or(""),
            hook.kind
        )))
    );
    let request =
        super::notification_format::request("Claude Code", &hook.kind, "", "", &hook.body, &key);
    let event_ms = hook.received_ms;
    let proof_hook = hook.clone();
    let proof = agenthub_core::read_tasks::spawn_blocking(move || {
        let context = super::claude_hook::context(&proof_hook).ok()?;
        claude_proof(&proof_hook, &context).ok()
    })
    .await
    .ok()
    .flatten();
    let candidate = queued_candidate(
        config,
        db,
        Source::ClaudeHook {
            hook,
            proof,
            verified: false,
        },
        request,
        event_ms,
    )?;
    // Even a transcript that has not caught up is stored encrypted before resolution.
    if db.stage_notification_delivery(&key, event_ms, &serde_json::to_value(&candidate)?)? {
        let timeout = timeout.saturating_sub(started.elapsed());
        process_claude_hook(load_config, db, &key, &candidate, timeout, HOOK_READS).await?;
    }
    Ok(())
}

/// How long a permission notice waits for the transcript to show its call
/// before it goes out as a plain permission request.
const CLAUDE_PERMISSION_WAIT_MS: i64 = 60_000;

struct ClaudeResolved {
    hook: super::claude_hook::HookEvent,
    context: ClaudeNotificationContext,
    proof: SourceProof,
}

/// Reads the transcript behind a hook event once. The error is the state of
/// an event that cannot be sent now.
fn resolve_claude_hook(
    mut hook: super::claude_hook::HookEvent,
    proof: Option<SourceProof>,
) -> Result<ClaudeResolved, SourceState> {
    let unread = |_| SourceState::Pending("claude_identity_pending");
    let terminal_pending = SourceState::claude(ClaudeNotificationState::Pending);
    let now_ms = Timestamp::now().as_millisecond();
    let observed_records = proof.as_ref().and_then(|p| p.record_count);
    let context = super::claude_hook::context(&hook).map_err(unread)?;
    // A plan or question notifies as a permission prompt as well as
    // through its PermissionRequest; claiming the call under the
    // transcript's own category keeps one claim and the question text
    // instead of a duplicate generic reminder.
    if hook.kind == "authorization" {
        match context.permission_target(
            hook.prompt_id.as_deref().unwrap_or(""),
            hook.tool.as_deref(),
            observed_records,
        ) {
            ClaudePermissionTarget::Question { tool, event } => {
                hook.kind = "reply_needed".into();
                hook.body = event.body.clone();
                hook.tool = Some(tool.into());
            }
            ClaudePermissionTarget::Tool => {}
            ClaudePermissionTarget::Unknown => {
                if now_ms - hook.received_ms < CLAUDE_PERMISSION_WAIT_MS {
                    return Err(SourceState::Pending("claude_identity_pending"));
                }
            }
        }
    }
    match hook.state(&context, observed_records) {
        ClaudeNotificationState::Current => {}
        state => return Err(SourceState::claude(state)),
    }
    // A Stop is no proof that its turn ended: another hook may send Claude
    // back to work. The session's own records decide, as for polling, along
    // with the background tasks the Stop listed.
    if hook.kind == "completion" {
        let prompt = &context.prompts[hook.prompt_id.as_deref().unwrap_or("")];
        let tasks = hook.tasks.as_deref();
        let handover =
            context.completion_handover(&prompt.turn_id, hook.received_ms, now_ms, tasks);
        match handover {
            ClaudeHandover::Send | ClaudeHandover::Hold => {
                hook.background = Some(handover == ClaudeHandover::Hold);
            }
            ClaudeHandover::Wait => return Err(terminal_pending),
            ClaudeHandover::Superseded => return Err(SourceState::Obsolete),
        }
    }
    if hook.idle {
        hook.body = context
            .stream
            .events
            .iter()
            .find(|event| event.kind == "completion" && event.prompt_id == hook.prompt_id)
            .map(|e| e.body.clone())
            .ok_or(terminal_pending)?;
    }
    let proof = match proof {
        Some(proof) if same_source(&hook.path, &proof).map_err(unread)? => proof,
        Some(_) => return Err(SourceState::Pending("claude_identity_pending")),
        None => claude_proof(&hook, &context).map_err(unread)?,
    };
    Ok(ClaudeResolved {
        hook,
        context,
        proof,
    })
}

/// Resolves a hook event to its transcript and sends it. A hook runs before
/// Claude finished writing the turn, so it may read up to `reads` times, but
/// leaves half of its time for sending; whatever is still open then waits in
/// the queue. Returns whether the push server was unreachable.
async fn process_claude_hook(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    key: &str,
    candidate: &Candidate,
    timeout: Duration,
    reads: usize,
) -> Result<bool> {
    let Source::ClaudeHook { hook, proof, .. } = &candidate.source else {
        return Ok(false);
    };
    let Some(lease) = db.claim_notification_delivery(key)? else {
        return Ok(false);
    };
    let started = Instant::now();
    let mut read = 1;
    let resolved = loop {
        let (hook, proof) = (hook.clone(), proof.clone());
        let resolved = agenthub_core::read_tasks::spawn_blocking(move || {
            // The state the owner reported moments ago is what this waits for.
            if read > 1 {
                agenthub_core::claude::refresh_notification_owner();
            }
            resolve_claude_hook(hook, proof)
        })
        .await
        .unwrap_or(Err(SourceState::Pending("claude_identity_pending")));
        if !matches!(resolved, Err(SourceState::Pending(_)))
            || read >= reads
            || started.elapsed() + HOOK_REREAD_DELAY > timeout / 2
        {
            break resolved;
        }
        read += 1;
        tokio::time::sleep(HOOK_REREAD_DELAY).await;
    };
    let ClaudeResolved {
        hook,
        context,
        proof,
    } = match resolved {
        Ok(resolved) => resolved,
        Err(state) => {
            let outcome = match state {
                SourceState::Pending(reason) => pending_outcome(reason),
                _ => ProbeBarkOutcome::skipped("claude_event_obsolete", true, true, true),
            };
            settle(db, &lease, &outcome)?;
            return Ok(false);
        }
    };
    let prompt = hook.prompt_id.as_deref().unwrap_or("");
    let event_ms = if hook.idle {
        let terminal = context
            .stream
            .events
            .iter()
            .find(|e| e.kind == "completion" && e.prompt_id == hook.prompt_id)
            .expect("idle terminal was resolved");
        if !db.claude_idle_after_baseline(&context.stream, terminal)? {
            db.finish_notification_delivery(
                &lease,
                &json!({"sent":false,"skipped":true,"reason":"idle_baseline"}),
            )?;
            return Ok(false);
        }
        terminal.timestamp_ms
    } else {
        candidate.event_ms
    };
    let canonical = format!(
        "native:{}",
        context
            .stream
            .prompt_event_key(prompt, &hook.kind, &db.notification_instance_id()?)
    );
    let title = if context.stream.title == context.stream.id {
        ""
    } else {
        &context.stream.title
    };
    let request = super::notification_format::request(
        "Claude Code",
        &hook.kind,
        title,
        &context.project,
        &hook.body,
        &canonical,
    );
    let kind = hook.kind.clone();
    let aliases = claude_aliases_for_context(db, &context, prompt, &kind)?;
    let candidate = Candidate {
        source: Source::ClaudeHook {
            hook,
            proof: Some(proof),
            verified: true,
        },
        legacy_chunks: None,
        request,
        event_ms,
        instance_id: candidate.instance_id.clone(),
        target_fingerprint: candidate.target_fingerprint.clone(),
    };
    let held = candidate.held();
    let config = &latest_config(load_config)?;
    let staged = if event_enabled(config, &candidate) {
        db.stage_notification_delivery_with_aliases(
            &canonical,
            candidate.event_ms,
            &serde_json::to_value(&candidate)?,
            &aliases,
            held,
        )?
    } else {
        false
    };
    db.finish_notification_delivery(
        &lease,
        &json!({"sent":false,"skipped":true,"reason":"claude_identity_resolved"}),
    )?;
    if staged {
        db.record_probe_event(agenthub_core::db::NewProbeEvent {
            kind: &kind,
            thread_id: Some(&context.stream.id),
            title: Some(&context.stream.title),
            message: Some(&candidate.request.body),
            dedupe_key: Some(&canonical),
            source: "claude_hook",
            payload: json!({"provider":"claude_code","notification_event_key":canonical,"body_source":"claude_hook","body_summary":candidate.request.body,"bark_status":if held {"held"} else {"queued"}}),
        })?;
    }
    if !staged || held {
        return Ok(false);
    }
    let outcome = process(
        load_config,
        db,
        &canonical,
        &candidate,
        timeout
            .saturating_sub(started.elapsed())
            .max(Duration::from_millis(1)),
        true,
    )
    .await?;
    Ok(outcome.unreachable())
}

async fn deliver(
    load_config: &ConfigLoader<'_>,
    config: &Config,
    db: &PanelDb,
    key: &str,
    candidate: &Candidate,
    aliases: &[String],
    timeout: Duration,
) -> Result<ProbeBarkOutcome> {
    let enabled = config.probe.notifications.enabled;
    if !enabled || !event_enabled(config, candidate) {
        return Ok(ProbeBarkOutcome::skipped(
            if enabled {
                "event_switch_disabled"
            } else {
                "notifications_disabled"
            },
            enabled,
            event_enabled(config, candidate),
            false,
        ));
    }
    let held = candidate.held();
    let staged = db.stage_notification_delivery_with_aliases(
        key,
        candidate.event_ms,
        &serde_json::to_value(candidate)?,
        aliases,
        held,
    )?;
    if held || !staged {
        return queued_outcome(db, key);
    }
    process(load_config, db, key, candidate, timeout, false).await
}

pub(super) type ConfigLoader<'a> = dyn Fn() -> Result<Config> + Sync + 'a;

fn latest_config(load_config: &ConfigLoader<'_>) -> Result<Config> {
    // Do not expose configuration paths or values in monitor/job errors.
    load_config().map_err(|_| anyhow::anyhow!("notification configuration unavailable"))
}

/// What the source says about a claimed delivery.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceState {
    Current,
    Obsolete,
    /// Not readable or not settled yet; the queue shows this reason while it
    /// waits.
    Pending(&'static str),
}

impl SourceState {
    fn claude(state: ClaudeNotificationState) -> Self {
        match state {
            ClaudeNotificationState::Current => Self::Current,
            ClaudeNotificationState::Obsolete => Self::Obsolete,
            ClaudeNotificationState::Pending => Self::Pending("claude_terminal_pending"),
        }
    }

    fn read(current: Result<bool>, pending: &'static str) -> Self {
        match current {
            Ok(true) => Self::Current,
            Ok(false) => Self::Obsolete,
            Err(_) => Self::Pending(pending),
        }
    }
}

const SOURCE_PENDING: &str = "source_pending";

fn pending_outcome(reason: &str) -> ProbeBarkOutcome {
    ProbeBarkOutcome {
        skipped: false,
        error_category: Some(SOURCE_PENDING.into()),
        ..ProbeBarkOutcome::skipped(reason, true, true, true)
    }
}

fn confirmation(outcome: &ProbeBarkOutcome) -> Result<Value> {
    let mut value = serde_json::to_value(outcome)?;
    value["retryable"] = json!(outcome.retryable);
    value["retry_after_ms"] = json!(outcome.retry_after_ms);
    value["uncertain"] = json!(outcome.uncertain);
    Ok(value)
}

/// Ends a claim with its outcome. One whose source is pending goes back to the
/// queue without counting as an attempt. `None` when the claim was lost.
fn settle(
    db: &PanelDb,
    lease: &NotificationLease,
    outcome: &ProbeBarkOutcome,
) -> Result<Option<Value>> {
    let report = confirmation(outcome)?;
    if outcome.error_category.as_deref() == Some(SOURCE_PENDING) {
        db.defer_notification_delivery(lease, &report)
    } else {
        db.finish_notification_delivery(lease, &report)
    }
}

/// `revalidate` rereads a source that was just built; retries always do.
async fn process(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    key: &str,
    candidate: &Candidate,
    timeout: Duration,
    revalidate: bool,
) -> Result<ProbeBarkOutcome> {
    let started = Instant::now();
    let mut candidate = candidate.clone();
    let mut latest = None;
    loop {
        let checked_config = latest_config(load_config)?;
        let notifications_enabled = checked_config.probe.notifications.enabled;
        let Some(lease) = db.claim_notification_delivery(key)? else {
            return Ok(stored_outcome(db, key)?.or(latest).unwrap_or_else(|| {
                ProbeBarkOutcome::skipped("dedupe", notifications_enabled, true, true)
            }));
        };
        let recheck = revalidate || lease.chunk_attempts > 1;
        let unproven = candidate.unproven();
        let mut state = source_state(&checked_config, db, &mut candidate, recheck).await;
        if unproven && !candidate.unproven() {
            db.update_notification_payload(&lease, &serde_json::to_value(&candidate)?)?;
        }
        // Source checks can yield while a scan runs. Refresh again before any HTTP
        // request, including another segment of the same queued notification.
        let mut config = latest_config(load_config)?;
        if config.probe.notifications.enabled != notifications_enabled {
            config = db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
        }
        if matches!(&candidate.source, Source::Codex { .. })
            && config.codex.home != checked_config.codex.home
        {
            state = SourceState::Obsolete;
        }
        let config = &config;
        let enabled = config.probe.notifications.enabled;
        let expired = || ProbeBarkOutcome::skipped("delivery_lease_expired", enabled, true, true);
        let secret = db
            .get_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING)?
            .unwrap_or_default();
        let valid_target = candidate.target_fingerprint == target_fingerprint(config, &secret);
        let parts = candidate
            .legacy_chunks
            .as_deref()
            .unwrap_or_else(|| std::slice::from_ref(&candidate.request.body));
        // An interrupted send is queued again without the limits of a test.
        let test_over = matches!(candidate.source, Source::Test)
            && (lease.chunk_attempts > TEST_ATTEMPTS
                || Timestamp::now().as_millisecond() >= candidate.event_ms + TEST_LIFETIME_MS);
        let mut outcome = if !enabled
            || !event_enabled(config, &candidate)
            || !valid_target
            || state == SourceState::Obsolete
        {
            ProbeBarkOutcome::skipped(
                "source_changed_or_disabled",
                enabled,
                false,
                !secret.is_empty(),
            )
        } else if secret.is_empty() {
            ProbeBarkOutcome::skipped("device_key_missing", enabled, true, false)
        } else if test_over {
            ProbeBarkOutcome {
                skipped: false,
                ..ProbeBarkOutcome::skipped("retry_deadline_exceeded", enabled, true, true)
            }
        } else if let SourceState::Pending(reason) = state {
            pending_outcome(reason)
        } else if let Some(chunk) = parts.get(lease.chunk_index) {
            let Some(remaining_ms) = db.begin_notification_send(&lease)? else {
                return Ok(stored_outcome(db, key)?.unwrap_or_else(expired));
            };
            let id = hex::encode(Sha256::digest(format!(
                "{}\0{}\0{}",
                candidate.instance_id, key, lease.chunk_index
            )));
            bark::send_chunk(
                config,
                &secret,
                &candidate.request,
                chunk,
                lease.chunk_index,
                parts.len(),
                &id,
                lease.chunk_attempts,
                timeout
                    .saturating_sub(started.elapsed())
                    .max(Duration::from_millis(1))
                    .min(Duration::from_millis(remaining_ms as u64)),
            )
            .await
        } else {
            ProbeBarkOutcome::skipped("invalid_retry_context", enabled, false, true)
        };
        if matches!(candidate.source, Source::Test) {
            let next_ms =
                Timestamp::now().as_millisecond() + outcome.retry_after_ms.unwrap_or_default();
            outcome.retryable &= lease.chunk_attempts < TEST_ATTEMPTS
                && next_ms < candidate.event_ms + TEST_LIFETIME_MS;
        }
        let Some(value) = settle(db, &lease, &outcome)? else {
            return Ok(stored_outcome(db, key)?.unwrap_or_else(expired));
        };
        let result: ProbeBarkOutcome = serde_json::from_value(value)?;
        if result.status.as_deref() != Some("waiting_retry")
            || !outcome.sent
            || started.elapsed() >= timeout
        {
            return Ok(result);
        }
        latest = Some(result);
    }
}

/// An explicit test keeps its exclusive job waiting, so it ends after this
/// many attempts or this long instead of the queue's lifetime.
const TEST_ATTEMPTS: usize = 3;
const TEST_LIFETIME_MS: i64 = 120_000;

/// Explicit user tests get a fresh identity and use the same durable queue.
pub(crate) async fn test(config_path: &Path, db: &PanelDb) -> Result<ProbeBarkOutcome> {
    let cache = super::monitor_start::DaemonMonitorCache::default();
    let load_config = || cache.load_config(config_path);
    let config = db.sync_notification_channels_from_config(&load_config)?;
    let key = format!("test:{}", uuid::Uuid::new_v4());
    let candidate = queued_candidate(
        &config,
        db,
        Source::Test,
        ProbeBarkRequest {
            url: None,
            presentation: None,
            title: "AgentHub 推送测试".into(),
            body: agenthub_core::probe::bark_test_body().into(),
            dedupe_key: key.clone(),
        },
        Timestamp::now().as_millisecond(),
    )?;
    let mut outcome = deliver(
        &load_config,
        &config,
        db,
        &key,
        &candidate,
        &[],
        Duration::from_secs(8),
    )
    .await?;
    let mut shown_attempt = 0;
    // The monitor may hold the claim; one it lost cannot keep this job.
    while matches!(
        outcome.status.as_deref(),
        Some("waiting_retry" | "retrying")
    ) && Timestamp::now().as_millisecond() < candidate.event_ms + 2 * TEST_LIFETIME_MS
    {
        if shown_attempt != outcome.attempts {
            shown_attempt = outcome.attempts;
            println!("等待重试，已尝试 {} 次。", shown_attempt);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        outcome = process(
            &load_config,
            db,
            &key,
            &candidate,
            Duration::from_secs(8),
            true,
        )
        .await?;
    }
    Ok(outcome)
}

#[cfg(test)]
#[path = "notification_delivery_tests.rs"]
mod tests;

/// Codex and CI events are only read again when `recheck` asks for it: the
/// caller of a first delivery has just read them. A current Codex event that
/// had no proof of its rollout has one afterwards.
async fn source_state(
    config: &Config,
    db: &PanelDb,
    candidate: &mut Candidate,
    recheck: bool,
) -> SourceState {
    // A completion that was held goes out late, so a turn that started since
    // its release still replaces it.
    if candidate.held() && background_work(config, candidate).await == BackgroundWork::Superseded {
        return SourceState::Obsolete;
    }
    match &mut candidate.source {
        Source::ClaudeHook {
            hook,
            proof: Some(proof),
            verified: true,
        } => {
            let (hook, proof) = (hook.clone(), proof.clone());
            SourceState::claude(
                agenthub_core::read_tasks::spawn_blocking(move || {
                    if !same_source(&hook.path, &proof)? {
                        return Ok(ClaudeNotificationState::Obsolete);
                    }
                    let context = super::claude_hook::context(&hook)?;
                    anyhow::Ok(hook.state(&context, proof.record_count))
                })
                .await
                .map_err(anyhow::Error::from)
                .flatten()
                .unwrap_or(ClaudeNotificationState::Pending),
            )
        }
        Source::ClaudeHook { .. } => SourceState::Obsolete,
        Source::Native { delivery }
            if delivery.provider == native_probe::NativeProvider::Claude =>
        {
            match claude_native_state(db, delivery).await {
                // Missing native promptId is not a license to use message uuid as
                // hook identity. Keep it in the existing bounded retry queue.
                Ok(ClaudeNotificationState::Current)
                    if delivery.event.prompt_id.is_none()
                        && super::claude_hook::config_path()
                            .is_some_and(super::claude_hook::installed) =>
                {
                    SourceState::Pending("claude_identity_pending")
                }
                state => SourceState::claude(state.unwrap_or(ClaudeNotificationState::Pending)),
            }
        }
        Source::Native { delivery } => SourceState::read(
            native_source_current(delivery).await,
            "native_source_pending",
        ),
        Source::GithubCi { event } if recheck => {
            let (config, db, event) = (config.clone(), db.clone(), event.clone());
            let current = agenthub_core::read_tasks::spawn_blocking(move || {
                agenthub_core::github_ci::event_current(&db, &config, &event)
            })
            .await
            .map_err(anyhow::Error::from)
            .flatten();
            SourceState::read(current, "ci_source_pending")
        }
        Source::Codex {
            event,
            fingerprint,
            original_body,
        } if recheck => {
            let (config, db) = (config.clone(), db.clone());
            let proof = fingerprint.clone();
            let mut event = (**event).clone();
            event.bark_body = original_body
                .clone()
                .unwrap_or_else(|| candidate.request.body.clone());
            let current = agenthub_core::read_tasks::spawn_blocking(move || {
                codex_source_current(&config, &db, event, proof)
            })
            .await
            .map_err(anyhow::Error::from)
            .flatten()
            .map(|proof| {
                let current = proof.is_some();
                *fingerprint = proof;
                current
            });
            SourceState::read(current, "codex_source_pending")
        }
        Source::Test | Source::GithubCi { .. } | Source::Codex { .. } => SourceState::Current,
    }
}

/// The session behind a polled Claude event, or `None` once the event no
/// longer describes it.
fn claude_native_context(
    delivery: &NativeDelivery,
    instance: &str,
) -> Result<Option<ClaudeNotificationContext>> {
    let Some(context) = agenthub_core::claude::notification_context_for_key(
        &agenthub_core::claude::ClaudePaths::default_for_user()?,
        &delivery.session_key,
    )?
    else {
        return Ok(None);
    };
    let stream = &context.stream;
    let current = stream.id == delivery.thread_id
        && stream.session_key == delivery.session_key
        && (delivery.event.kind != "failure"
            || context.current_turn.as_ref() == Some(&delivery.event.turn_id))
        && stream.events.iter().any(|event| {
            native_probe::same_event(event, &delivery.event)
                && (stream.event_key(&delivery.event) == delivery.event_key
                    || event.prompt_id.as_deref().is_some_and(|p| {
                        stream.prompt_event_key(p, native_probe::event_category(event), instance)
                            == delivery.event_key
                    }))
        });
    Ok(current.then_some(context))
}

async fn claude_native_state(
    db: &PanelDb,
    delivery: &NativeDelivery,
) -> Result<ClaudeNotificationState> {
    use ClaudeNotificationState::*;
    let (delivery, instance) = (delivery.clone(), db.notification_instance_id()?);
    agenthub_core::read_tasks::spawn_blocking(move || {
        Ok(match claude_native_context(&delivery, &instance)? {
            None => Obsolete,
            Some(context)
                if delivery.event.kind == "completion"
                    && context.completion_deferred(
                        &delivery.event.turn_id,
                        Timestamp::now().as_millisecond(),
                    ) =>
            {
                Pending
            }
            Some(_) => Current,
        })
    })
    .await?
}

/// How a polled Claude completion may enter the queue. An event that no longer
/// describes its session is superseded like one another turn took over from.
pub(super) async fn claude_handover(
    db: &PanelDb,
    delivery: &NativeDelivery,
) -> Result<ClaudeHandover> {
    let (delivery, instance) = (delivery.clone(), db.notification_instance_id()?);
    agenthub_core::read_tasks::spawn_blocking(move || {
        let context = claude_native_context(&delivery, &instance)?;
        Ok(context.map_or(ClaudeHandover::Superseded, |context| {
            context.completion_handover(
                &delivery.event.turn_id,
                delivery.event.timestamp_ms,
                Timestamp::now().as_millisecond(),
                None,
            )
        }))
    })
    .await?
}

async fn native_source_current(delivery: &NativeDelivery) -> Result<bool> {
    if delivery.provider.local_only() && !cfg!(target_os = "macos") {
        return Ok(false);
    }
    if delivery.provider == native_probe::NativeProvider::Antigravity {
        return super::antigravity::source_current(delivery).await;
    }
    let target = delivery.clone();
    let scan = agenthub_core::read_tasks::spawn_blocking(move || {
        native_probe::scan_event(
            target.provider,
            &target.session_key,
            &target.thread_id,
            &target.event,
        )
    })
    .await??;
    super::provider_monitor::native_event_current(&scan, delivery)
}

/// `None` when nothing or no regular file is there, or it was replaced while
/// opening it.
fn open_regular(path: &Path) -> Result<Option<(std::fs::File, Metadata)>> {
    let named = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !named.is_file() {
        return Ok(None);
    }
    let file = match agenthub_core::file_stamp::open_regular_nofollow(path) {
        Ok(file) => file,
        Err(error) => {
            let replaced = match std::fs::symlink_metadata(path) {
                Ok(now) => now.file_type().is_symlink(),
                Err(now) => now.kind() == std::io::ErrorKind::NotFound,
            };
            return if replaced || is_not_found(&error) {
                Ok(None)
            } else {
                Err(error)
            };
        }
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (named.dev(), named.ino()) {
            return Ok(None);
        }
    }
    Ok(Some((file, meta)))
}

/// The proof under which the event is still current, or `None` once it no
/// longer is. An event queued while its rollout could not be read has no
/// `proof` yet and gets one here.
fn codex_source_current(
    config: &Config,
    db: &PanelDb,
    event: ProbeBuiltEvent,
    proof: Option<SourceProof>,
) -> Result<Option<SourceProof>> {
    let Some(id) = event.thread_id.as_deref() else {
        return Ok(None);
    };
    let paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
    if codex::codex_task_identity(&paths, id)?
        .suppression_reason()
        .is_some()
    {
        return Ok(None);
    }
    let Some(path) =
        codex::notification_thread_header(&paths, id)?.and_then(|thread| thread.rollout_path)
    else {
        return Ok(None);
    };
    let unproven = proof.is_none();
    let Some(proof) = proof.map_or_else(|| source_proof(&path, None), |proof| Ok(Some(proof)))?
    else {
        return Ok(None);
    };
    let Some((mut file, meta)) = open_proven(&path, &proof)? else {
        return Ok(None);
    };
    let mut tail = String::new();
    if !codex::is_compressed_rollout_path(&path) {
        file.seek(SeekFrom::Start(proof.length))?;
        file.take(2 * 1024 * 1024 + 1).read_to_string(&mut tail)?;
        if !tail.is_empty() && !tail.ends_with('\n') && tail.len() <= 2 * 1024 * 1024 {
            anyhow::bail!("codex tail flush pending");
        }
    } else if meta.len() != proof.length {
        return Ok(None);
    }
    let current = if event.payload["question_tool"] == "request_user_input_async"
        || event.payload["body_source"] == "assistant_question"
    {
        if event.payload["question_tool"] == "request_user_input_async" {
            let _ = codex::rollout_async_questions(&path)?;
        } else {
            let _ = codex::rollout_pending_feedback(&path)?;
        }
        let prepared = async_question_monitor::prepare_event(config, db, event)
            .and_then(|e| question_monitor::prepare_event(config, db, e, false))?;
        prepared.suppression_reason.is_none()
    } else {
        // Without an earlier proof nothing shows what was appended since the
        // event, so its turn must still be the thread's last.
        if unproven
            && (event.turn_id.is_none()
                || codex::background_work(&paths, id, event.turn_id.as_deref())?
                    == BackgroundWork::Superseded)
        {
            return Ok(None);
        }
        let pending_question = event.payload["body_source"] == "request_user_input";
        if pending_question {
            let Some((turn, call)) = event.turn_id.as_deref().zip(
                event.payload["call_id"]
                    .as_str()
                    .or(event.payload["item_id"].as_str()),
            ) else {
                return Ok(None);
            };
            if !matches!(
                codex::rollout_request_user_input_state(&path, turn, call)?,
                codex::RolloutRequestUserInputState::Pending
            ) {
                return Ok(None);
            }
        } else if event.payload["body_source"] == "proposed_plan" {
            let Some(selection) = codex::rollout_hook_stop_message_selection(&path, None)? else {
                return Ok(None);
            };
            if selection.selected_turn_id != event.turn_id
                || !matches!(
                    selection.source.as_str(),
                    "request_user_input" | "proposed_plan"
                )
            {
                return Ok(None);
            }
        }
        // Only append-only, unrelated records may leave an older notification current.
        if tail.len() > 2 * 1024 * 1024 {
            return Ok(None);
        }
        tail.lines()
            .filter(|line| !line.trim().is_empty())
            .all(|line| {
                let Ok(row) = serde_json::from_str::<Value>(line) else {
                    return false;
                };
                let payload = row.get("payload").unwrap_or(&row);
                let kind = payload["type"]
                    .as_str()
                    .or(row["type"].as_str())
                    .unwrap_or("");
                let outer = row["type"].as_str().unwrap_or("");
                let turn = payload["turn_id"].as_str().or(payload["turnId"].as_str());
                !matches!(
                    kind,
                    "task_started"
                        | "turn_started"
                        | "turn/started"
                        | "turn_aborted"
                        | "turn_cancelled"
                        | "turn/aborted"
                        | "turn/cancelled"
                        | "user_message"
                ) && (pending_question || !matches!(kind, "function_call" | "custom_tool_call"))
                    && payload["role"] != "user"
                    && !(outer == "turn_context"
                        && turn.is_some_and(|id| Some(id) != event.turn_id.as_deref()))
            })
    };
    Ok(current.then_some(proof))
}

/// Asks every held completion's session whether its background work is over.
/// A released one is due at once; [`retry_pending_with_config`] sends it.
pub(crate) async fn review_held(db: &PanelDb, load_config: &ConfigLoader<'_>) -> Result<()> {
    let held = db.held_notification_deliveries()?;
    if held.is_empty() {
        return Ok(());
    }
    let config = latest_config(load_config)?;
    let secret = db
        .get_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING)?
        .unwrap_or_default();
    let target = target_fingerprint(&config, &secret);
    for job in held {
        let Ok(mut candidate) = serde_json::from_value::<Candidate>(job.payload) else {
            db.drop_held_notification(&job.event_key, "invalid_retry_context")?;
            continue;
        };
        if !config.probe.notifications.enabled
            || !event_enabled(&config, &candidate)
            || candidate.target_fingerprint != target
        {
            db.drop_held_notification(&job.event_key, "source_changed_or_disabled")?;
            continue;
        }
        let mut decision = hold_decision(&config, &candidate).await;
        let mut changed = false;
        if decision == HoldDecision::Release {
            if let Source::Codex { event, .. } = &candidate.source {
                // The rollout grew while the commands ran, so the send needs a
                // proof of what it holds now, or takes one itself when the
                // rollout cannot be read. Deciding again after taking the
                // proof keeps a turn that started in between out of it.
                let (proof_config, proof_event) = (config.clone(), event.clone());
                let proof = agenthub_core::read_tasks::spawn_blocking(move || {
                    codex_fingerprint(&proof_config, &proof_event)
                })
                .await?;
                if let Source::Codex { fingerprint, .. } = &mut candidate.source {
                    *fingerprint = proof.ok().flatten();
                    changed = true;
                }
                decision = hold_decision(&config, &candidate).await;
            }
        }
        match decision {
            HoldDecision::Keep => {}
            HoldDecision::Drop => {
                db.drop_held_notification(&job.event_key, "superseded_by_new_turn")?;
            }
            HoldDecision::Release => {
                let payload = changed
                    .then(|| serde_json::to_value(&candidate))
                    .transpose()?;
                db.release_held_notification(&job.event_key, payload.as_ref())?;
            }
        }
    }
    Ok(())
}

async fn hold_decision(config: &Config, candidate: &Candidate) -> HoldDecision {
    background_work(config, candidate)
        .await
        .decide(candidate.event_ms, Timestamp::now().as_millisecond())
}

async fn background_work(config: &Config, candidate: &Candidate) -> BackgroundWork {
    let work = match &candidate.source {
        Source::Native { delivery }
            if delivery.provider == native_probe::NativeProvider::Antigravity =>
        {
            super::antigravity::background_work(delivery).await
        }
        Source::Native { delivery } => {
            let delivery = delivery.clone();
            blocking_background_work(move || {
                native_probe::background_work(
                    delivery.provider,
                    &delivery.session_key,
                    &delivery.thread_id,
                    &delivery.event,
                )
            })
            .await
        }
        Source::ClaudeHook { hook, .. } => {
            let hook = hook.clone();
            blocking_background_work(move || super::claude_hook::background_work(&hook)).await
        }
        Source::Codex { event, .. } => {
            let (home, event) = (config.codex.home.clone(), event.clone());
            blocking_background_work(move || {
                let paths = codex::resolve_codex_paths(&home).codex_paths();
                codex::background_work(
                    &paths,
                    event.thread_id.as_deref().unwrap_or_default(),
                    event.turn_id.as_deref(),
                )
            })
            .await
        }
        Source::Test | Source::GithubCi { .. } => Ok(BackgroundWork::Exited),
    };
    // A read error says nothing about the work; the cap still ends the hold.
    work.unwrap_or(BackgroundWork::Unknown)
}

async fn blocking_background_work(
    read: impl FnOnce() -> Result<BackgroundWork> + Send + 'static,
) -> Result<BackgroundWork> {
    agenthub_core::read_tasks::spawn_blocking(read).await?
}

/// One round of the delivery queue. A delivery that fails on its own does not
/// stop the others; an unreachable push server leaves them, uncounted, for the
/// next round. Returns whether it was unreachable.
pub(crate) async fn retry_pending_with_config(
    db: &PanelDb,
    load_config: &ConfigLoader<'_>,
) -> Result<bool> {
    let due = db.due_notification_deliveries(10)?;
    if due.is_empty() {
        return Ok(false);
    }
    db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
    for job in due {
        match retry_one(db, load_config, job).await {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                "queued notification delivery failed: {}",
                super::safe_probe_monitor_error(&error.to_string())
            ),
        }
    }
    Ok(false)
}

/// Returns whether the push server was unreachable.
async fn retry_one(
    db: &PanelDb,
    load_config: &ConfigLoader<'_>,
    job: NotificationDelivery,
) -> Result<bool> {
    let Ok(candidate) = serde_json::from_value::<Candidate>(job.payload) else {
        if let Some(lease) = db.claim_notification_delivery(&job.event_key)? {
            db.finish_notification_delivery(
                &lease,
                &json!({"sent":false,"skipped":true,"reason":"invalid_retry_context"}),
            )?;
        }
        return Ok(false);
    };
    if matches!(
        &candidate.source,
        Source::ClaudeHook {
            verified: false,
            ..
        }
    ) {
        return process_claude_hook(
            load_config,
            db,
            &job.event_key,
            &candidate,
            Duration::from_secs(5),
            1,
        )
        .await;
    }
    let outcome = process(
        load_config,
        db,
        &job.event_key,
        &candidate,
        Duration::from_secs(8),
        true,
    )
    .await?;
    Ok(outcome.unreachable())
}
