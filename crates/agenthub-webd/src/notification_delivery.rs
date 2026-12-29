//! Durable Bark delivery claims and bounded retries; credentials stay outside the queue.
use super::{async_question_monitor, bark, question_monitor, ProbeBarkOutcome, ProbeBarkRequest};
use agenthub_core::{
    claude::{
        ClaudeHandover, ClaudeNotificationContext, ClaudeNotificationState, ClaudePermissionTarget,
    },
    codex,
    config::Config,
    db::{CodexStage, NativeDelivery, PanelDb},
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
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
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

#[derive(Clone, Serialize, Deserialize)]
struct SourceProof {
    identity: String,
    length: u64,
    digest: String,
    #[serde(default)]
    record_count: Option<u64>,
}

fn codex_path(config: &Config, event: &ProbeBuiltEvent) -> Option<PathBuf> {
    let paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
    codex::notification_thread_header(&paths, event.thread_id.as_deref()?)
        .ok()??
        .rollout_path
}

fn prefix_digest_checked(path: &Path, length: u64) -> Result<Option<String>> {
    let Some((mut file, _)) = open_regular_nofollow_checked(path)? else {
        return Ok(None);
    };
    prefix_digest_from_open_file(&mut file, length)
}

fn prefix_digest(path: &Path, length: u64) -> Option<String> {
    prefix_digest_checked(path, length).ok().flatten()
}

fn same_source_checked(path: &Path, proof: &SourceProof) -> Result<bool> {
    let identity = match native_probe::file_identity(path) {
        Ok(id) => id,
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(err),
    };
    if identity != proof.identity {
        return Ok(false);
    }
    Ok(prefix_digest_checked(path, proof.length)?.as_deref() == Some(&proof.digest))
}

fn codex_fingerprint(config: &Config, event: &ProbeBuiltEvent) -> Option<SourceProof> {
    let path = codex_path(config, event)?;
    let identity = native_probe::file_identity(&path).ok()?;
    let length = std::fs::metadata(&path).ok()?.len();
    let digest = prefix_digest(&path, length)?;
    Some(SourceProof {
        identity,
        length,
        digest,
        record_count: None,
    })
}

fn claude_proof(
    hook: &super::claude_hook::HookEvent,
    context: &agenthub_core::claude::ClaudeNotificationContext,
) -> Result<SourceProof> {
    let length = std::fs::metadata(&hook.path)?.len();
    anyhow::ensure!(
        native_probe::file_identity(&hook.path).ok().as_deref() == Some(&context.stream.identity),
        "source changed"
    );
    Ok(SourceProof {
        identity: context.stream.identity.clone(),
        length,
        digest: prefix_digest(&hook.path, length)
            .ok_or_else(|| anyhow::anyhow!("source proof pending"))?,
        record_count: Some(context.stream.record_count),
    })
}

fn same_source(path: &Path, proof: &SourceProof) -> bool {
    native_probe::file_identity(path).ok().as_deref() == Some(&proof.identity)
        && prefix_digest(path, proof.length).as_deref() == Some(&proof.digest)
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

fn existing_codex_outcome(db: &PanelDb, key: &str, enabled: bool) -> Result<ProbeBarkOutcome> {
    Ok(db
        .notification_delivery_outcome(key)?
        .and_then(|v| serde_json::from_value(v).ok())
        .filter(|v: &ProbeBarkOutcome| !v.sent && !v.skipped)
        .unwrap_or_else(|| ProbeBarkOutcome::skipped("dedupe", enabled, true, true)))
}

pub(crate) async fn codex_with_claims(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    event: &ProbeBuiltEvent,
    feedback_key: Option<&str>,
    passive_sent: bool,
    timeout: Duration,
) -> Result<(bool, bool, ProbeBarkOutcome)> {
    let config = &db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
    let (key, mut candidate) = build_codex_candidate(config, db, event)?;
    let enabled = config.probe.notifications.enabled;
    let switch_enabled = event_enabled(config, &candidate);
    if !enabled || !switch_enabled || passive_sent {
        let (feedback_claimed, dedupe_claimed, _) = db.claim_and_stage_codex_delivery(
            feedback_key,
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
        return Ok((feedback_claimed, dedupe_claimed, outcome));
    }
    if feedback_key.is_none() && db.has_probe_dedupe(&event.dedupe_namespace, &event.dedupe_key)? {
        return Ok((
            true,
            false,
            ProbeBarkOutcome::skipped("dedupe", enabled, true, true),
        ));
    }
    if feedback_key.is_some_and(|fk| db.get_setting(fk).ok().flatten().is_some()) {
        let (feedback_claimed, dedupe_claimed, _) = db.claim_and_stage_codex_delivery(
            feedback_key,
            &event.dedupe_namespace,
            &event.dedupe_key,
            event.ttl_seconds,
            None,
        )?;
        if !(feedback_claimed && dedupe_claimed) {
            return Ok((
                feedback_claimed,
                dedupe_claimed,
                ProbeBarkOutcome::skipped("dedupe", enabled, true, true),
            ));
        }
    }
    // Only a delivery that reaches staging needs the rollout proof, so the skips above
    // never hash the file. Staging must still follow this step: a retry treats a
    // candidate without proof as a changed source.
    let proof_config = config.clone();
    let proof_event = event.clone();
    let proof = agenthub_core::read_tasks::spawn_blocking(move || {
        codex_fingerprint(&proof_config, &proof_event)
    })
    .await?;
    if let Source::Codex { fingerprint, .. } = &mut candidate.source {
        *fingerprint = proof;
    }
    let candidate_value = serde_json::to_value(&candidate)?;
    let held = event.payload[CODEX_BACKGROUND_FIELD] == true;
    let (feedback_claimed, dedupe_claimed, staged) = db.claim_and_stage_codex_delivery(
        feedback_key,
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
    if !(feedback_claimed && dedupe_claimed) {
        return Ok((
            feedback_claimed,
            dedupe_claimed,
            ProbeBarkOutcome::skipped("dedupe", enabled, true, true),
        ));
    }
    if held || !staged {
        return Ok((
            feedback_claimed,
            dedupe_claimed,
            existing_codex_outcome(db, &key, enabled)?,
        ));
    }
    let bark = process(load_config, db, &key, &candidate, timeout, false).await?;
    Ok((feedback_claimed, dedupe_claimed, bark))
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
        process_claude_hook(load_config, db, &key, &candidate, timeout).await?;
    }
    Ok(())
}

/// Claims the delivery queue gives a source that is not ready yet.
const CLAUDE_HOOK_ATTEMPTS: usize = 3;

async fn process_claude_hook(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    key: &str,
    candidate: &Candidate,
    timeout: Duration,
) -> Result<()> {
    let Source::ClaudeHook { hook, proof, .. } = &candidate.source else {
        return Ok(());
    };
    let Some(lease) = db.claim_notification_delivery(key)? else {
        return Ok(());
    };
    let started = Instant::now();
    let hook = hook.clone();
    let original_proof = proof.clone();
    let last_attempt = lease.chunk_attempts >= CLAUDE_HOOK_ATTEMPTS;
    let resolved = agenthub_core::read_tasks::spawn_blocking(move || -> Result<_> {
        let mut hook = hook;
        let context = super::claude_hook::context(&hook)?;
        // A plan or question notifies as a permission prompt as well as
        // through its PermissionRequest; claiming the call under the
        // transcript's own category keeps one claim and the question text
        // instead of a duplicate generic reminder.
        if hook.kind == "authorization" {
            match context.permission_target(
                hook.prompt_id.as_deref().unwrap_or(""),
                hook.tool.as_deref(),
                original_proof.as_ref().and_then(|p| p.record_count),
            ) {
                ClaudePermissionTarget::Question { tool, event } => {
                    hook.kind = "reply_needed".into();
                    hook.body = event.body.clone();
                    hook.tool = Some(tool.into());
                }
                ClaudePermissionTarget::Tool => {}
                // The retry queue reads the transcript again once it shows
                // the call; the last attempt keeps the permission category.
                ClaudePermissionTarget::Unknown if !last_attempt => {
                    anyhow::bail!("permission call pending")
                }
                ClaudePermissionTarget::Unknown => {}
            }
        }
        let state = hook.state(
            &context,
            original_proof.as_ref().and_then(|p| p.record_count),
        );
        // Without a list of the work behind it, the session's own records
        // tell whether this completion ends the thread.
        let unlisted = hook.kind == "completion"
            && hook.background.is_none()
            && state == ClaudeNotificationState::Current;
        let state = match hook
            .prompt_id
            .as_ref()
            .and_then(|id| context.prompts.get(id))
        {
            Some(prompt) if unlisted => {
                let now_ms = Timestamp::now().as_millisecond();
                match context.completion_handover(&prompt.turn_id, hook.received_ms, now_ms) {
                    ClaudeHandover::Send => state,
                    ClaudeHandover::Hold => {
                        hook.background = Some(true);
                        state
                    }
                    // An idle prompt can appear while delegated agents still
                    // run; a Stop is the owner's own word that the turn ended.
                    ClaudeHandover::Wait if hook.idle => ClaudeNotificationState::Pending,
                    ClaudeHandover::Wait => state,
                    ClaudeHandover::Superseded => ClaudeNotificationState::Obsolete,
                }
            }
            _ => state,
        };
        if hook.idle && state == ClaudeNotificationState::Current {
            hook.body = context
                .stream
                .events
                .iter()
                .find(|event| event.kind == "completion" && event.prompt_id == hook.prompt_id)
                .map(|e| e.body.clone())
                .ok_or_else(|| anyhow::anyhow!("terminal evidence pending"))?;
        }
        let proof = match original_proof {
            Some(proof) => {
                anyhow::ensure!(same_source(&hook.path, &proof), "source changed");
                proof
            }
            None => claude_proof(&hook, &context)?,
        };
        Ok((hook, context, proof, state))
    })
    .await;
    let (hook, context, proof, state) = match resolved {
        Ok(Ok(value)) => value,
        _ => {
            db.finish_notification_delivery(&lease, &json!({"sent":false,"skipped":false,"retryable":true,"uncertain":false,"reason":"claude_identity_pending","error_category":"source_pending"}))?;
            return Ok(());
        }
    };
    if state != ClaudeNotificationState::Current {
        let outcome = claude_source_outcome(state, true, true);
        let mut value = serde_json::to_value(&outcome)?;
        value["retryable"] = json!(outcome.retryable);
        db.finish_notification_delivery(&lease, &value)?;
        return Ok(());
    }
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
            return Ok(());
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
    let held = matches!(&candidate.source, Source::ClaudeHook { hook, .. } if hook.background == Some(true));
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
    if staged && !held {
        process(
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
    }
    Ok(())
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
    let held =
        matches!(&candidate.source, Source::Native { delivery } if delivery.event.background);
    let staged = db.stage_notification_delivery_with_aliases(
        key,
        candidate.event_ms,
        &serde_json::to_value(candidate)?,
        aliases,
        held,
    )?;
    if held || !staged {
        return Ok(db
            .notification_delivery_outcome(key)?
            .and_then(|v| serde_json::from_value(v).ok())
            .filter(|v: &ProbeBarkOutcome| !v.sent && !v.skipped)
            .unwrap_or_else(|| ProbeBarkOutcome::skipped("dedupe", enabled, true, true)));
    }
    process(load_config, db, key, candidate, timeout, false).await
}

pub(super) type ConfigLoader<'a> = dyn Fn() -> Result<Config> + Sync + 'a;

fn latest_config(load_config: &ConfigLoader<'_>) -> Result<Config> {
    // Do not expose configuration paths or values in monitor/job errors.
    load_config().map_err(|_| anyhow::anyhow!("notification configuration unavailable"))
}

async fn process(
    load_config: &ConfigLoader<'_>,
    db: &PanelDb,
    key: &str,
    candidate: &Candidate,
    timeout: Duration,
    revalidate: bool,
) -> Result<ProbeBarkOutcome> {
    let started = Instant::now();
    let mut latest = None;
    loop {
        let checked_config = latest_config(load_config)?;
        let Some(lease) = db.claim_notification_delivery(key)? else {
            return Ok(db
                .notification_delivery_outcome(key)?
                .and_then(|v| serde_json::from_value(v).ok())
                .or(latest)
                .unwrap_or_else(|| {
                    ProbeBarkOutcome::skipped(
                        "dedupe",
                        checked_config.probe.notifications.enabled,
                        true,
                        true,
                    )
                }));
        };
        let claude_state = claude_source_state(db, candidate).await;
        let native_state = if claude_state.is_some() {
            None
        } else {
            native_source_state(candidate).await
        };
        let current_check = if claude_state.is_none()
            && native_state.is_none()
            && (revalidate || lease.chunk_attempts > 1)
        {
            Some(current_state(&checked_config, db, candidate).await)
        } else {
            None
        };
        let valid_source = match claude_state {
            Some(state) => state != ClaudeNotificationState::Obsolete,
            None if native_state.is_some() => !matches!(native_state, Some(Ok(false))),
            None => !matches!(current_check, Some(Ok(false))),
        };
        // Source checks can yield while a scan runs. Refresh again before any HTTP
        // request, including another segment of the same queued notification.
        let mut config = latest_config(load_config)?;
        if config.probe.notifications.enabled != checked_config.probe.notifications.enabled {
            config = db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
        }
        let valid_source = valid_source
            && (!matches!(&candidate.source, Source::Codex { .. })
                || config.codex.home == checked_config.codex.home);
        let config = &config;
        let secret = db
            .get_secret_setting_bytes(PROBE_BARK_DEVICE_KEY_SETTING)?
            .unwrap_or_default();
        let valid_target = candidate.target_fingerprint == target_fingerprint(config, &secret);
        let parts = candidate
            .legacy_chunks
            .as_deref()
            .unwrap_or_else(|| std::slice::from_ref(&candidate.request.body));
        let outcome = if !config.probe.notifications.enabled
            || !event_enabled(config, candidate)
            || !valid_target
            || !valid_source
        {
            ProbeBarkOutcome::skipped(
                "source_changed_or_disabled",
                config.probe.notifications.enabled,
                false,
                !secret.is_empty(),
            )
        } else if secret.is_empty() {
            ProbeBarkOutcome::skipped(
                "device_key_missing",
                config.probe.notifications.enabled,
                true,
                false,
            )
        } else if claude_state == Some(ClaudeNotificationState::Pending)
            || matches!(native_state, Some(Err(_)))
            || matches!(current_check, Some(Err(_)))
        {
            let mut outcome = claude_source_outcome(ClaudeNotificationState::Pending, true, true);
            if native_state.is_some() {
                outcome.reason = Some("native_source_pending".into());
            } else if current_check.is_some() {
                outcome.reason = Some(
                    if matches!(&candidate.source, Source::GithubCi { .. }) {
                        "ci_source_pending"
                    } else {
                        "codex_source_pending"
                    }
                    .into(),
                );
            }
            outcome
        } else if matches!(&candidate.source, Source::Native { delivery } if delivery.provider == native_probe::NativeProvider::Claude && delivery.event.prompt_id.is_none())
            && super::claude_hook::config_path().is_some_and(super::claude_hook::installed)
        {
            // Missing native promptId is not a license to use message uuid as
            // hook identity. Keep it in the existing bounded retry queue.
            let mut pending =
                ProbeBarkOutcome::skipped("claude_identity_pending", true, true, true);
            pending.skipped = false;
            pending.retryable = true;
            pending.error_category = Some("source_pending".into());
            pending
        } else if let Some(chunk) = parts.get(lease.chunk_index) {
            let Some(remaining_ms) = db.notification_delivery_lease_remaining_ms(&lease)? else {
                return Ok(db
                    .notification_delivery_outcome(key)?
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_else(|| {
                        ProbeBarkOutcome::skipped(
                            "delivery_lease_expired",
                            config.probe.notifications.enabled,
                            true,
                            true,
                        )
                    }));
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
            ProbeBarkOutcome::skipped(
                "invalid_retry_context",
                config.probe.notifications.enabled,
                false,
                true,
            )
        };
        let chunk_accepted = outcome.sent;
        let mut confirmation = serde_json::to_value(&outcome)?;
        confirmation["retryable"] = json!(outcome.retryable);
        confirmation["retry_after_ms"] = json!(outcome.retry_after_ms);
        confirmation["uncertain"] = json!(outcome.uncertain);
        let Some(value) = db.finish_notification_delivery(&lease, &confirmation)? else {
            return Ok(db
                .notification_delivery_outcome(key)?
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_else(|| {
                    ProbeBarkOutcome::skipped(
                        "delivery_lease_expired",
                        config.probe.notifications.enabled,
                        true,
                        true,
                    )
                }));
        };
        let result: ProbeBarkOutcome = serde_json::from_value(value)?;
        if result.status.as_deref() != Some("waiting_retry")
            || !chunk_accepted
            || started.elapsed() >= timeout
        {
            return Ok(result);
        }
        latest = Some(result);
    }
}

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
    while matches!(
        outcome.status.as_deref(),
        Some("waiting_retry" | "retrying")
    ) {
        if shown_attempt != outcome.attempts {
            shown_attempt = outcome.attempts;
            println!("等待重试，已尝试 {} 次。", shown_attempt);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        retry_pending_with_config(db, &load_config).await?;
        if let Some(value) = db.notification_delivery_outcome(&key)? {
            outcome = serde_json::from_value(value)?;
        }
    }
    Ok(outcome)
}

#[cfg(test)]
#[path = "notification_delivery_tests.rs"]
mod tests;

fn claude_source_outcome(
    state: ClaudeNotificationState,
    enabled: bool,
    configured: bool,
) -> ProbeBarkOutcome {
    let mut outcome = ProbeBarkOutcome::skipped(
        if state == ClaudeNotificationState::Pending {
            "claude_terminal_pending"
        } else {
            "claude_event_obsolete"
        },
        enabled,
        false,
        configured,
    );
    if state == ClaudeNotificationState::Pending {
        outcome.skipped = false;
        outcome.retryable = true;
        outcome.error_category = Some("source_pending".into());
    }
    outcome
}

async fn claude_source_state(
    db: &PanelDb,
    candidate: &Candidate,
) -> Option<ClaudeNotificationState> {
    use ClaudeNotificationState::*;
    match &candidate.source {
        Source::ClaudeHook {
            hook,
            proof,
            verified,
        } => {
            let (hook, proof, verified) = (hook.clone(), proof.clone(), *verified);
            Some(
                agenthub_core::read_tasks::spawn_blocking(move || {
                    if !verified {
                        return Obsolete;
                    }
                    let Some(p) = proof.as_ref() else {
                        return Obsolete;
                    };
                    match same_source_checked(&hook.path, p) {
                        Ok(true) => {}
                        Ok(false) => return Obsolete,
                        Err(_) => return Pending,
                    }
                    let Ok(context) = super::claude_hook::context(&hook) else {
                        return Pending;
                    };
                    hook.state(&context, p.record_count)
                })
                .await
                .unwrap_or(Pending),
            )
        }
        Source::Native { delivery }
            if delivery.provider == native_probe::NativeProvider::Claude =>
        {
            Some(claude_native_state(db, delivery).await.unwrap_or(Pending))
        }
        _ => None,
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
                    && context.completion_deferred(&delivery.event.turn_id) =>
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
            )
        }))
    })
    .await?
}

async fn native_source_state(candidate: &Candidate) -> Option<Result<bool>> {
    let Source::Native { delivery } = &candidate.source else {
        return None;
    };
    if delivery.provider == native_probe::NativeProvider::Claude {
        return None;
    }
    if delivery.provider.local_only() && !cfg!(target_os = "macos") {
        return Some(Ok(false));
    }
    Some(
        if delivery.provider == native_probe::NativeProvider::Antigravity {
            super::antigravity::source_current(delivery).await
        } else {
            let target = delivery.clone();
            agenthub_core::read_tasks::spawn_blocking(move || {
                native_probe::scan_event(
                    target.provider,
                    &target.session_key,
                    &target.thread_id,
                    &target.event,
                )
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|result| result)
            .and_then(|scan| super::provider_monitor::native_event_current(&scan, delivery))
        },
    )
}

#[cfg(test)]
async fn current(config: &Config, db: &PanelDb, candidate: &Candidate) -> bool {
    current_state(config, db, candidate).await.unwrap_or(false)
}

async fn current_state(config: &Config, db: &PanelDb, candidate: &Candidate) -> Result<bool> {
    let (config, db, candidate) = (config.clone(), db.clone(), candidate.clone());
    agenthub_core::read_tasks::spawn_blocking(move || {
        current_snapshot_state(&config, &db, &candidate)
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|res| res)
}

fn open_regular_nofollow_checked(
    path: &Path,
) -> Result<Option<(std::fs::File, std::fs::Metadata)>> {
    let lmeta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !lmeta.is_file() || lmeta.file_type().is_symlink() {
        return Ok(None);
    }
    let file = match agenthub_core::file_stamp::open_regular_nofollow(path) {
        Ok(file) => file,
        Err(err) => {
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::NotFound)
                || matches!(
                    std::fs::symlink_metadata(path),
                    Err(meta_err) if meta_err.kind() == std::io::ErrorKind::NotFound
                )
                || std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
            {
                return Ok(None);
            }
            return Err(err);
        }
    };
    let fmeta = file.metadata()?;
    if !fmeta.is_file() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (fmeta.dev(), fmeta.ino()) != (lmeta.dev(), lmeta.ino()) {
            return Ok(None);
        }
    }
    Ok(Some((file, fmeta)))
}

fn prefix_digest_from_open_file(file: &mut std::fs::File, length: u64) -> Result<Option<String>> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = file.take(length);
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 32768];
    let mut count = 0;
    loop {
        let size = reader.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        count += size as u64;
        digest.update(&buffer[..size]);
    }
    Ok((count == length).then(|| hex::encode(digest.finalize())))
}

fn current_snapshot_state(config: &Config, db: &PanelDb, candidate: &Candidate) -> Result<bool> {
    match &candidate.source {
        Source::Test => Ok(true),
        Source::GithubCi { event } => agenthub_core::github_ci::event_current(db, config, event),
        Source::Native { .. } => unreachable!("native source checked above"),
        Source::ClaudeHook { .. } => unreachable!("Claude source checked above"),
        Source::Codex {
            event,
            fingerprint,
            original_body,
        } => {
            let Some(id) = event.thread_id.as_deref() else {
                return Ok(false);
            };
            let paths = codex::resolve_codex_paths(&config.codex.home).codex_paths();
            if codex::codex_task_identity(&paths, id)?
                .suppression_reason()
                .is_some()
            {
                return Ok(false);
            }
            let Some(proof) = fingerprint else {
                return Ok(false);
            };
            let Some(thread) = codex::notification_thread_header(&paths, id)? else {
                return Ok(false);
            };
            let Some(path) = thread.rollout_path else {
                return Ok(false);
            };
            let Some((mut file, meta)) = open_regular_nofollow_checked(&path)? else {
                return Ok(false);
            };
            let cur_identity = match native_probe::file_identity(&path) {
                Ok(identity) => identity,
                Err(err)
                    if err
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::NotFound) =>
                {
                    return Ok(false);
                }
                Err(err) => return Err(err),
            };
            if cur_identity != proof.identity {
                return Ok(false);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let still_same = std::fs::symlink_metadata(&path).ok().is_some_and(|m| {
                    !m.file_type().is_symlink() && (m.dev(), m.ino()) == (meta.dev(), meta.ino())
                });
                if !still_same {
                    return Ok(false);
                }
            }
            let Some(digest) = prefix_digest_from_open_file(&mut file, proof.length)? else {
                return Ok(false);
            };
            if digest != proof.digest {
                return Ok(false);
            }
            let mut tail = String::new();
            if !codex::is_compressed_rollout_path(&path) {
                file.seek(SeekFrom::Start(proof.length))?;
                file.take(2 * 1024 * 1024 + 1).read_to_string(&mut tail)?;
                if !tail.is_empty() && !tail.ends_with('\n') && tail.len() <= 2 * 1024 * 1024 {
                    anyhow::bail!("codex tail flush pending");
                }
            } else if meta.len() != proof.length {
                return Ok(false);
            }
            let mut event = (**event).clone();
            event.bark_body = original_body
                .clone()
                .unwrap_or_else(|| candidate.request.body.clone());
            if event.payload["question_tool"] == "request_user_input_async"
                || event.payload["body_source"] == "assistant_question"
            {
                if event.payload["question_tool"] == "request_user_input_async" {
                    let _ = codex::rollout_async_questions(&path)?;
                } else {
                    let _ = codex::rollout_pending_feedback(&path)?;
                }
                let prepared = async_question_monitor::prepare_event(config, db, event)
                    .and_then(|e| question_monitor::prepare_event(config, db, e))?;
                Ok(prepared.suppression_reason.is_none() && event_enabled(config, candidate))
            } else {
                let pending_question = event.payload["body_source"] == "request_user_input";
                if pending_question {
                    let Some((turn, call)) = event.turn_id.as_deref().zip(
                        event.payload["call_id"]
                            .as_str()
                            .or(event.payload["item_id"].as_str()),
                    ) else {
                        return Ok(false);
                    };
                    if !matches!(
                        codex::rollout_request_user_input_state(&path, turn, call)?,
                        codex::RolloutRequestUserInputState::Pending
                    ) {
                        return Ok(false);
                    }
                } else if event.payload["body_source"] == "proposed_plan" {
                    let Some(selection) = codex::rollout_hook_stop_message_selection(&path, None)?
                    else {
                        return Ok(false);
                    };
                    if selection.selected_turn_id != event.turn_id
                        || !matches!(
                            selection.source.as_str(),
                            "request_user_input" | "proposed_plan"
                        )
                    {
                        return Ok(false);
                    }
                }
                // Only append-only, unrelated records may leave an older notification current.
                if tail.len() > 2 * 1024 * 1024 {
                    return Ok(false);
                }
                Ok(tail
                    .lines()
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
                        ) && (pending_question
                            || !matches!(kind, "function_call" | "custom_tool_call"))
                            && payload["role"] != "user"
                            && !(outer == "turn_context"
                                && turn.is_some_and(|id| Some(id) != event.turn_id.as_deref()))
                    }))
            }
        }
    }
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
        let mut proven = false;
        if decision == HoldDecision::Release {
            if let Source::Codex { event, .. } = &candidate.source {
                // The rollout grew while the commands ran, so the send needs a
                // proof of what it holds now. Deciding again after taking the
                // proof keeps a turn that started in between out of it.
                let (proof_config, proof_event) = (config.clone(), event.clone());
                let proof = agenthub_core::read_tasks::spawn_blocking(move || {
                    codex_fingerprint(&proof_config, &proof_event)
                })
                .await?;
                if let (Some(proof), Source::Codex { fingerprint, .. }) =
                    (proof, &mut candidate.source)
                {
                    *fingerprint = Some(proof);
                    proven = true;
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
                let payload = proven
                    .then(|| serde_json::to_value(&candidate))
                    .transpose()?;
                db.release_held_notification(&job.event_key, payload.as_ref())?;
            }
        }
    }
    Ok(())
}

async fn hold_decision(config: &Config, candidate: &Candidate) -> HoldDecision {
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
        .decide(candidate.event_ms, Timestamp::now().as_millisecond())
}

async fn blocking_background_work(
    read: impl FnOnce() -> Result<BackgroundWork> + Send + 'static,
) -> Result<BackgroundWork> {
    agenthub_core::read_tasks::spawn_blocking(read).await?
}

pub(crate) async fn retry_pending_with_config(
    db: &PanelDb,
    load_config: &ConfigLoader<'_>,
) -> Result<()> {
    db.sync_notification_channels_from_config(&|| latest_config(load_config))?;
    for job in db.due_notification_deliveries(10)? {
        let candidate = match serde_json::from_value::<Candidate>(job.payload) {
            Ok(candidate) => candidate,
            Err(_) => {
                if let Some(lease) = db.claim_notification_delivery(&job.event_key)? {
                    db.finish_notification_delivery(
                        &lease,
                        &json!({"sent":false,"skipped":true,"reason":"invalid_retry_context"}),
                    )?;
                }
                continue;
            }
        };
        if matches!(
            &candidate.source,
            Source::ClaudeHook {
                verified: false,
                ..
            }
        ) {
            process_claude_hook(
                load_config,
                db,
                &job.event_key,
                &candidate,
                Duration::from_secs(5),
            )
            .await?;
            continue;
        }
        process(
            load_config,
            db,
            &job.event_key,
            &candidate,
            Duration::from_secs(8),
            true,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
async fn retry_pending(config: &Config, db: &PanelDb) -> Result<()> {
    retry_pending_with_config(db, &|| Ok(config.clone())).await
}
