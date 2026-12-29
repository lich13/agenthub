//! The one table of actions the service and the desktop app answer the same way: decode the
//! arguments, run the use case, encode the reply. A host keeps an arm of its own only where its
//! behaviour differs and hands every other command to [`dispatch`].
use crate::{
    antigravity::sessions::{self as antigravity, AntigravityPaths},
    archive::hidden_scan,
    claude::{self, hooks, ClaudePaths},
    codex::{account_scope, subagents, CodexPaths},
    db::PanelDb,
    dsh::{sessions as dsh, DshPaths},
    grok::{self, GrokPaths},
    native_probe::NativeProvider,
    pi::{sessions as pi, PiPaths},
    platform::PlatformPaths,
    provider_sessions::{ProviderRenameRequest, ProviderSessionRequest},
    read_tasks,
    services::{
        cleanup::{self, UnifiedCleanupPaths},
        commands,
        sessions::SessionBatchExecuteRequest,
        settings::ProbeSettingsSaveRequest,
        threads::{self, ThreadDetailRequest},
        use_cases::{
            AgentHubUseCases, ClaudeRenameRequest, GrokRenameRequest, PageWindowOptions,
            QueryLimitRequest,
        },
    },
};
use anyhow::{anyhow, bail, ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, value::RawValue, Map, Value};

pub type Reply = Result<Box<RawValue>>;

/// What the shared actions need from the host that runs them.
pub trait Host: Clone + Send + Sync + 'static {
    /// Identity that owns the resumable scans started on this host.
    const OWNER: &'static str;
    fn platform(&self) -> &PlatformPaths;
    fn db(&self) -> &PanelDb;
    fn codex_paths(&self) -> CodexPaths;
    fn cleanup_paths(&self) -> Result<UnifiedCleanupPaths> {
        UnifiedCleanupPaths::default_for_codex(self.codex_paths())
    }
    /// Records a mutation. Only the service keeps a business audit.
    fn audit(&self, _action: &str, _target: &str, _detail: Value) -> Result<()> {
        Ok(())
    }
}

/// Arguments as a host receives them. Both hosts take the same request types and differ in what a
/// caller may leave out: the service still answers every form protocol 2 clients have sent, while
/// the desktop ABI has always required the `request` wrapper.
#[derive(Clone, Copy)]
pub enum Args<'a> {
    Rpc(&'a Value),
    Desktop(&'a str),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrappedRequest<T> {
    request: T,
}

#[derive(Deserialize)]
struct OptionalWrappedRequest<T> {
    request: Option<T>,
}

#[derive(Deserialize)]
struct OptionalPageWindow {
    options: Option<PageWindowOptions>,
}

#[derive(Deserialize)]
struct SettingsPatch {
    settings: ProbeSettingsSaveRequest,
}

/// Arguments of a command that takes none.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

impl Args<'_> {
    /// The whole object.
    pub fn all<T: DeserializeOwned>(self) -> Result<T> {
        match self {
            Self::Rpc(value) => Ok(T::deserialize(value)?),
            Self::Desktop(text) => {
                let text = text.trim();
                serde_json::from_str(if text.is_empty() { "{}" } else { text })
                    .map_err(|error| anyhow!("invalid command arguments: {error}"))
            }
        }
    }

    /// The whole object; service clients may send null instead.
    pub fn all_or_default<T: DeserializeOwned + Default>(self) -> Result<T> {
        match self {
            Self::Rpc(Value::Null) => Ok(T::default()),
            _ => self.all(),
        }
    }

    /// The object under `request`; service clients may send it unwrapped.
    pub fn request<T: DeserializeOwned>(self) -> Result<T> {
        match self {
            Self::Rpc(value) => Args::Rpc(value.get("request").unwrap_or(value)).all(),
            Self::Desktop(_) => Ok(self.all::<WrappedRequest<T>>()?.request),
        }
    }

    /// The object under `request`, or none at all.
    pub fn request_or_default<T: DeserializeOwned + Default>(self) -> Result<T> {
        match self {
            Self::Rpc(value) if !(value.is_null() || value == &json!({})) => self.request(),
            _ => self.wrapped_or_default(),
        }
    }

    /// The object under `request` alone: whatever else the caller sent is not a filter.
    pub fn wrapped_or_default<T: DeserializeOwned + Default>(self) -> Result<T> {
        match self {
            Self::Rpc(value) => optional_field(value, "request"),
            Self::Desktop(_) => Ok(self
                .all::<OptionalWrappedRequest<T>>()?
                .request
                .unwrap_or_default()),
        }
    }

    /// One required string field.
    pub fn text(self, key: &str) -> Result<String> {
        match self {
            Self::Rpc(value) => value
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("{key} is required")),
            Self::Desktop(_) => match self.all::<Map<String, Value>>()?.remove(key) {
                Some(Value::String(text)) => Ok(text),
                Some(_) => bail!("invalid command arguments: `{key}` must be a string"),
                None => bail!("invalid command arguments: missing field `{key}`"),
            },
        }
    }

    /// `id` and the page window under `options`.
    pub fn thread_window(self) -> Result<ThreadDetailRequest> {
        let id = self.text("id")?;
        let options: PageWindowOptions = match self {
            Self::Rpc(value) => optional_field(value, "options")?,
            Self::Desktop(_) => self
                .all::<OptionalPageWindow>()?
                .options
                .unwrap_or_default(),
        };
        Ok(ThreadDetailRequest {
            id,
            limit: options.limit,
            full: options.full,
            before: options.before,
        })
    }

    /// The settings patch under `settings`; service clients may send it unwrapped.
    pub fn settings(self) -> Result<ProbeSettingsSaveRequest> {
        match self {
            Self::Rpc(value) => Args::Rpc(value.get("settings").unwrap_or(value)).all(),
            Self::Desktop(_) => Ok(self.all::<SettingsPatch>()?.settings),
        }
    }

    /// Nothing, for the command that rejects what others ignore.
    fn none(self, command: &str) -> Result<()> {
        match self {
            Self::Rpc(value) => ensure!(
                value.is_null() || value == &json!({}),
                "{command} 不接受参数"
            ),
            Self::Desktop(_) => {
                self.all::<Option<NoArgs>>()?;
            }
        }
        Ok(())
    }
}

fn optional_field<T: DeserializeOwned + Default>(value: &Value, key: &str) -> Result<T> {
    value
        .get(key)
        .map_or_else(|| Ok(T::default()), |field| Args::Rpc(field).all())
}

pub fn encode<T: Serialize>(value: &T) -> Reply {
    Ok(serde_json::value::to_raw_value(value)?)
}

/// Runs `work` on the bounded read pool, which outlives a caller that stops waiting.
pub async fn blocking<H: Host, A: Send + 'static, T: Serialize + Send + 'static>(
    host: &H,
    args: Result<A>,
    work: impl FnOnce(&H, A) -> Result<T> + Send + 'static,
) -> Reply {
    let (host, args) = (host.clone(), args?);
    encode(&read_tasks::spawn_blocking(move || work(&host, args)).await??)
}

fn forget_cursor<H: Host>(host: &H, provider: NativeProvider, id: &str, gone: bool) {
    if gone {
        let _ = host
            .db()
            .delete_native_probe_stream_cursors(provider, &[id.to_owned()]);
    }
}

macro_rules! shared_actions {
    ($host:ident, $args:ident; $($id:ident => $reply:expr,)*) => {
        /// The commands of the table, for the contract tests of both hosts.
        pub const SHARED_COMMANDS: &[&str] = &[$(commands::$id),*];

        /// Answers a shared command, or `None` for one the calling host has to know itself.
        pub async fn dispatch<H: Host>($host: &H, command: &str, $args: Args<'_>) -> Option<Reply> {
            Some(match command {
                $(commands::$id => $reply.await,)*
                _ => return None,
            })
        }
    };
}

shared_actions! { host, args;
    SYSTEM_CAPABILITIES => async { encode(&AgentHubUseCases::new(host.platform()).capabilities()) },

    THREADS_LIST => blocking(host, args.all(), |host, query| {
        let plan = threads::plan_threads_list_request(query)?;
        threads::load_thread_read_model_inputs(&host.codex_paths(), &plan)
    }),
    THREADS_DETAIL => blocking(host, args.thread_window(), |host, request| {
        let plan = threads::plan_thread_detail_request(request)?;
        threads::read_window_thread_detail(&host.codex_paths(), &plan)
    }),
    THREADS_BLOCKS => blocking(host, args.thread_window(), |host, request| {
        let plan = threads::plan_thread_blocks_request(&request.id, request.limit, request.before)?;
        threads::read_thread_blocks_page(&host.codex_paths(), &plan)
    }),
    THREADS_SUBAGENT_DETAIL => blocking(host, args.request(), |host, request| {
        subagents::read_subagent_detail(&host.codex_paths(), &request)
    }),
    THREADS_ACCOUNT_SCOPE_STATUS => blocking(host, Ok(()), |host, ()| {
        Ok(account_scope::status(&host.codex_paths()))
    }),
    THREADS_ACCOUNT_SCOPE_CLEAR => blocking(host, Ok(()), |host, ()| {
        let result = account_scope::clear(&host.codex_paths())?;
        host.audit("codex_account_scope.clear", "codex_account_scope", json!({
            "cleared_threads": result.cleared_threads,
            "cleared_files": result.cleared_files,
            "remaining_files": result.remaining_files,
            "skipped_threads": result.items.len(),
        }))?;
        Ok(result)
    }),

    SESSIONS_SEARCH => blocking(host, args.request(), |host, request| {
        AgentHubUseCases::new(host.platform()).search(host.codex_paths())?.search(request)
    }),
    SESSIONS_ATTACHMENT_READ => blocking(host, args.request(), |host, request| {
        AgentHubUseCases::new(host.platform()).sessions(host.codex_paths())?.attachment_read(request)
    }),
    SESSIONS_BULK_PREVIEW => blocking(host, args.request(), |host, request| {
        AgentHubUseCases::new(host.platform()).sessions(host.codex_paths())?.bulk_preview(request)
    }),
    SESSIONS_BULK_EXECUTE => blocking(host, args.request(), |host, request: SessionBatchExecuteRequest| {
        let (provider, operation) = (request.provider, request.operation);
        host.audit("sessions.bulkExecute.requested", "sessions", json!({
            "provider": provider,
            "operation": operation,
            "count": request.items.len(),
        }))?;
        let result = AgentHubUseCases::new(host.platform())
            .sessions(host.codex_paths())?
            .bulk_execute(request)?;
        let _ = host.db().prune_cursors_after_batch_execute(provider, operation, &result);
        let count = |status: &str| result.items.iter().filter(|item| item.status == status).count();
        host.audit("sessions.bulkExecute.completed", "sessions", json!({
            "succeeded": count("succeeded"),
            "blocked": count("blocked"),
            "failed": count("failed"),
        }))?;
        Ok(result)
    }),

    CLEANUP_UNIFIED_DRY_RUN => blocking(host, args.wrapped_or_default(), |host, request| {
        cleanup::dry_run_unified_with_capability(&host.cleanup_paths()?, &request)
    }),
    CLEANUP_UNIFIED_EXECUTE => blocking(host, args.request(), |host, request| {
        let (result, deleted_streams) =
            cleanup::execute_unified_with_deleted_streams(&host.cleanup_paths()?, request)?;
        let _ = host.db().prune_cursors_after_unified_cleanup(&deleted_streams);
        host.audit("unified_cleanup.execute", "unified_cleanup", json!({
            "deleted_count": result.deleted_count,
            "deleted_bytes": result.deleted_bytes,
            "failed_count": result.failed_count,
        }))?;
        Ok(result)
    }),
    CLEANUP_HIDDEN_DRY_RUN => async {
        let request = args.request()?;
        encode(&hidden_scan::request(host.codex_paths(), H::OWNER.into(), request).await?)
    },

    GROK_LIST => blocking(host, args.all_or_default(), |_, query: QueryLimitRequest| {
        grok::list_grok_sessions(&GrokPaths::default_for_user()?, query.limit.unwrap_or(100), query.q.as_deref())
    }),
    GROK_DETAIL => blocking(host, args.text("id").and_then(|id| Ok((id, args.all()?))), |_, (id, page): (_, PageWindowOptions)| {
        grok::grok_session_page(&GrokPaths::default_for_user()?, &id, None, page.limit, page.before.as_deref(), None)
    }),
    GROK_RENAME => async {
        let request: GrokRenameRequest = args.all()?;
        encode(&grok::rename_grok_session(&GrokPaths::default_for_user()?, &request.id, &request.title).await?)
    },
    GROK_DELETE_PREVIEW => blocking(host, args.text("id"), |_, id| {
        grok::preview_grok_delete(&GrokPaths::default_for_user()?, &id)
    }),
    GROK_DELETE_EXECUTE => blocking(host, args.request(), |host, request| {
        let result = grok::execute_grok_delete(&GrokPaths::default_for_user()?, request)?;
        forget_cursor(host, NativeProvider::Grok, &result.id, result.deleted && result.residuals.is_empty());
        Ok(result)
    }),

    CLAUDE_LIST => blocking(host, args.all_or_default(), |_, query: QueryLimitRequest| {
        claude::list_claude_sessions(&ClaudePaths::default_for_user()?, query.limit.unwrap_or(100), query.q.as_deref())
    }),
    CLAUDE_DETAIL => blocking(host, args.all(), |_, request| {
        claude::claude_session_detail(&ClaudePaths::default_for_user()?, &request)
    }),
    CLAUDE_RENAME => blocking(host, args.all(), |_, request: ClaudeRenameRequest| {
        claude::rename_claude_session(&ClaudePaths::default_for_user()?, &request.session_key, &request.title)
    }),
    CLAUDE_DELETE_PREVIEW => blocking(host, args.text("sessionKey"), |_, key| {
        claude::preview_claude_delete(&ClaudePaths::default_for_user()?, &key)
    }),
    CLAUDE_DELETE_EXECUTE => blocking(host, args.request(), |host, request| {
        let result = claude::execute_claude_delete(&ClaudePaths::default_for_user()?, request)?;
        forget_cursor(host, NativeProvider::Claude, &result.session_key, result.deleted && result.residuals.is_empty());
        Ok(result)
    }),
    CLAUDE_HOOKS_STATUS => blocking(host, args.all(), |host, request: hooks::ProviderHooksStatusRequest| {
        AgentHubUseCases::new(host.platform()).probe().provider_hooks_status(request.provider)
    }),
    CLAUDE_HOOKS => blocking(host, args.all(), |host, request: hooks::ProviderHooksRequest| {
        AgentHubUseCases::new(host.platform()).probe().manage_provider_hooks(request.provider, request.request)
    }),

    ANTIGRAVITY_LIST => blocking(host, args.request_or_default(), |_, request| {
        antigravity::list_sessions(&AntigravityPaths::default_for_user()?, &request)
    }),
    ANTIGRAVITY_DETAIL => blocking(host, args.request(), |_, request| {
        antigravity::session_detail(&AntigravityPaths::default_for_user()?, &request)
    }),
    ANTIGRAVITY_RENAME => blocking(host, args.request(), |_, request: ProviderRenameRequest| {
        antigravity::rename_session(&AntigravityPaths::default_for_user()?, &request.session_key, &request.title)
    }),
    ANTIGRAVITY_ARCHIVE => blocking(host, args.request(), |_, request: ProviderSessionRequest| {
        antigravity::set_archived(&AntigravityPaths::default_for_user()?, &request.session_key, true)
    }),
    ANTIGRAVITY_RESTORE => blocking(host, args.request(), |_, request: ProviderSessionRequest| {
        antigravity::set_archived(&AntigravityPaths::default_for_user()?, &request.session_key, false)
    }),

    DSH_LIST => blocking(host, args.request_or_default(), |_, request| {
        dsh::list_sessions(&DshPaths::default_for_user()?, &request)
    }),
    DSH_DETAIL => blocking(host, args.request(), |_, request| {
        dsh::session_detail(&DshPaths::default_for_user()?, &request)
    }),
    DSH_RENAME => blocking(host, args.request(), |_, request: ProviderRenameRequest| {
        dsh::rename_session(&DshPaths::default_for_user()?, &request.session_key, &request.title)
    }),
    DSH_ARCHIVE => blocking(host, args.request(), |_, request: ProviderSessionRequest| {
        dsh::set_archived(&DshPaths::default_for_user()?, &request.session_key, true)
    }),
    DSH_RESTORE => blocking(host, args.request(), |_, request: ProviderSessionRequest| {
        dsh::set_archived(&DshPaths::default_for_user()?, &request.session_key, false)
    }),

    PI_LIST => blocking(host, args.request_or_default(), |_, request| {
        pi::list_sessions(&PiPaths::default_for_user()?, &request)
    }),
    PI_DETAIL => blocking(host, args.request(), |_, request| {
        pi::session_detail(&PiPaths::default_for_user()?, &request)
    }),
    PI_RENAME => blocking(host, args.request(), |_, request: ProviderRenameRequest| {
        pi::rename_session(&PiPaths::default_for_user()?, &request.session_key, &request.title)
    }),
    PI_EXTENSION_STATUS => blocking(host, args.none(commands::PI_EXTENSION_STATUS), |host, ()| {
        AgentHubUseCases::new(host.platform()).pi()?.extension_status()
    }),
    PI_EXTENSION => blocking(host, args.request(), |host, request| {
        AgentHubUseCases::new(host.platform()).pi()?.extension(request)
    }),
}
