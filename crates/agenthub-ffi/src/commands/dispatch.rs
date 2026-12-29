use crate::{
    host::HostBridge,
    overview::DesktopState,
    remote::{self, RemoteConnections},
    services::{
        probe as probe_service, settings as settings_service, threads as thread_service,
        updates as update_service,
    },
};
use agenthub_core::{
    archive::hidden_scan::HiddenScanRequest,
    claude::{
        hooks::{ClaudeHooksRequest, ProviderHooksRequest, ProviderHooksStatusRequest},
        ClaudeDeleteRequest, ClaudeDetailRequest,
    },
    codex::subagents::SubagentDetailRequest,
    grok::GrokDeleteRequest,
    provider_sessions::{
        ProviderDetailRequest, ProviderListRequest, ProviderRenameRequest, ProviderSessionRequest,
    },
    services::{
        cleanup::UnifiedCleanupExecuteRequest,
        jobs::ThreadRenameRequest,
        plans::PlanSaveRequest,
        probe::{ProbeAction, ProbeStatusRequest},
        remote::*,
        search::SessionSearchRequest,
        sessions::{SessionBatchExecuteRequest, SessionBatchRequest},
        settings::ProbeSettingsSaveRequest,
        use_cases::{
            AgentHubUseCases, ClaudeRenameRequest, GrokRenameRequest, JobDetailRequest,
            LimitU32Request, PageWindowOptions, QueryLimitRequest,
        },
    },
    user_message::SessionAttachmentRequest,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WrappedRequest<T> {
    pub(crate) request: T,
}

#[derive(Default, Deserialize)]
struct OptionalWrappedRequest<T> {
    request: Option<T>,
}

/// Arguments of a command that takes none: `{}`, `null`, or nothing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadDetailArgs {
    id: String,
    options: Option<PageWindowOptions>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadIdArgs {
    thread_id: String,
}

#[derive(Deserialize)]
struct ProbeSettingsSaveArgs {
    settings: ProbeSettingsSaveRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrokDetailArgs {
    id: String,
    limit: Option<usize>,
    before: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdOnlyArgs {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionKeyOnlyArgs {
    session_key: String,
}

fn parse_args<T: DeserializeOwned>(args_json: &str) -> Result<T, String> {
    let trimmed = args_json.trim();
    let effective = if trimmed.is_empty() { "{}" } else { trimmed };
    serde_json::from_str(effective).map_err(|err| format!("invalid command arguments: {err}"))
}

fn encode<T: Serialize>(result: Result<T, String>) -> Result<String, String> {
    result.and_then(|val| serde_json::to_string(&val).map_err(|err| err.to_string()))
}

pub(crate) struct DispatchContext<'a> {
    pub(crate) state: &'a DesktopState,
    pub(crate) remote: &'a RemoteConnections,
    pub(crate) host: &'a HostBridge,
    pub(crate) isolated: bool,
}

use agenthub_core::services::commands as ids;
mod connections;
mod conversations;
mod maintenance;
mod providers;

macro_rules! desktop_handlers {
    ($( $id:path => $domain:ident::$handler:ident, )*) => {
        #[cfg(test)]
        pub(crate) const REGISTERED_COMMAND_ENTRIES: &[(&str, &str)] = &[
            $(($id, concat!("dispatch::", stringify!($domain), "::", stringify!($handler))),)*
        ];
        pub(crate) async fn dispatch(ctx: DispatchContext<'_>, command: &str, args_json: &str) -> Result<String, String> {
            match command {
                $($id => $domain::$handler(ctx, args_json).await,)*
                _ => Err(format!("unsupported desktop command: {command}")),
            }
        }
    };
}

desktop_handlers! {
    ids::SYSTEM_CAPABILITIES => maintenance::system_capabilities,
    ids::THREADS_LIST => conversations::threads_list,
    ids::THREADS_DETAIL => conversations::threads_detail,
    ids::THREADS_SUBAGENT_DETAIL => conversations::threads_subagent_detail,
    ids::THREADS_BLOCKS => conversations::threads_blocks,
    ids::THREADS_ARCHIVE => conversations::threads_archive,
    ids::THREADS_RESTORE => conversations::threads_restore,
    ids::THREADS_RENAME => conversations::threads_rename,
    ids::THREADS_ACCOUNT_SCOPE_STATUS => conversations::threads_account_scope_status,
    ids::THREADS_ACCOUNT_SCOPE_CLEAR => conversations::threads_account_scope_clear,
    ids::JOBS_LIST => maintenance::jobs_list,
    ids::JOBS_DETAIL => maintenance::jobs_detail,
    ids::PROBE_STATUS => maintenance::probe_status,
    ids::GITHUB_CI_STATUS => maintenance::github_ci_status,
    ids::PROBE_SETTINGS_GET => maintenance::probe_settings_get,
    ids::PROBE_SETTINGS_SAVE => maintenance::probe_settings_save,
    ids::PROBE_EVENTS => maintenance::probe_events,
    ids::PROBE_BARK_TEST => maintenance::probe_bark_test,
    ids::PROBE_INSTALL_HOOKS => maintenance::probe_install_hooks,
    ids::PROBE_REMOVE_HOOKS => maintenance::probe_remove_hooks,
    ids::CLAUDE_HOOKS_STATUS => providers::claude_hooks_status,
    ids::CLAUDE_HOOKS => providers::claude_hooks,
    ids::UPDATES_STATUS => maintenance::updates_status,
    ids::UPDATES_CHECK => maintenance::updates_check,
    ids::UPDATES_INSTALL => maintenance::updates_install,
    ids::CLEANUP_UNIFIED_DRY_RUN => maintenance::cleanup_unified_dry_run,
    ids::CLEANUP_UNIFIED_EXECUTE => maintenance::cleanup_unified_execute,
    ids::CLEANUP_HIDDEN_DRY_RUN => maintenance::cleanup_hidden_dry_run,
    ids::GROK_LIST => providers::grok_list,
    ids::GROK_DETAIL => providers::grok_detail,
    ids::GROK_RENAME => providers::grok_rename,
    ids::GROK_DELETE_PREVIEW => providers::grok_delete_preview,
    ids::GROK_DELETE_EXECUTE => providers::grok_delete_execute,
    ids::CLAUDE_LIST => providers::claude_list,
    ids::CLAUDE_DETAIL => providers::claude_detail,
    ids::CLAUDE_OWNERSHIP_DIAGNOSTICS => providers::claude_ownership_diagnostics,
    ids::CLAUDE_RENAME => providers::claude_rename,
    ids::CLAUDE_DELETE_PREVIEW => providers::claude_delete_preview,
    ids::CLAUDE_DELETE_EXECUTE => providers::claude_delete_execute,
    ids::ANTIGRAVITY_LIST => providers::antigravity_list,
    ids::ANTIGRAVITY_DETAIL => providers::antigravity_detail,
    ids::ANTIGRAVITY_RENAME => providers::antigravity_rename,
    ids::ANTIGRAVITY_ARCHIVE => providers::antigravity_archive,
    ids::ANTIGRAVITY_RESTORE => providers::antigravity_restore,
    ids::DSH_LIST => providers::dsh_list,
    ids::DSH_DETAIL => providers::dsh_detail,
    ids::DSH_RENAME => providers::dsh_rename,
    ids::DSH_ARCHIVE => providers::dsh_archive,
    ids::DSH_RESTORE => providers::dsh_restore,
    ids::PI_LIST => providers::pi_list,
    ids::PI_DETAIL => providers::pi_detail,
    ids::PI_RENAME => providers::pi_rename,
    ids::PI_EXTENSION_STATUS => providers::pi_extension_status,
    ids::PI_EXTENSION => providers::pi_extension,
    ids::GROKBOT_LIST => providers::grokbot_list,
    ids::GROKBOT_DETAIL => providers::grokbot_detail,
    ids::SESSIONS_SEARCH => conversations::sessions_search,
    ids::SESSIONS_ATTACHMENT_READ => conversations::sessions_attachment_read,
    ids::SESSIONS_BULK_PREVIEW => conversations::sessions_bulk_preview,
    ids::SESSIONS_BULK_EXECUTE => conversations::sessions_bulk_execute,
    ids::PLANS_SAVE => conversations::plans_save,
    ids::REMOTE_GET => connections::remote_get,
    ids::REMOTE_SSH_HOSTS => connections::remote_ssh_hosts,
    ids::REMOTE_SSH_DELETE => connections::remote_ssh_delete,
    ids::REMOTE_VERIFY => connections::remote_verify,
    ids::REMOTE_SAVE => connections::remote_save,
    ids::REMOTE_INSTALL => connections::remote_install,
    ids::REMOTE_REMOVE => connections::remote_remove,
    ids::REMOTE_SELECT => connections::remote_select,
    ids::REMOTE_INVOKE => connections::remote_invoke,
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenthub_core::{
        config::Config,
        crypto::SecretBox,
        db::PanelDb,
        platform::{PlatformKind, PlatformPaths},
    };
    use serde_json::{json, Value};

    struct Desktop {
        root: tempfile::TempDir,
        state: DesktopState,
        remote: RemoteConnections,
        host: std::sync::Arc<HostBridge>,
    }

    impl Desktop {
        /// An empty home for every provider this module reads.
        fn new() -> Self {
            static PROVIDER_ROOTS: std::sync::LazyLock<tempfile::TempDir> =
                std::sync::LazyLock::new(|| {
                    let root = tempfile::tempdir().unwrap();
                    for name in [
                        "GROK_HOME",
                        "CLAUDE_CONFIG_DIR",
                        "DSH_HOME",
                        "PI_CODING_AGENT_DIR",
                        "ANTIGRAVITY_HOME",
                        "ANTIGRAVITY_CLI_HOME",
                    ] {
                        let home = root.path().join(name);
                        std::fs::create_dir(&home).unwrap();
                        std::env::set_var(name, home);
                    }
                    root
                });
            std::sync::LazyLock::force(&PROVIDER_ROOTS);
            let root = tempfile::tempdir().unwrap();
            let mut config = Config::for_platform_kind_with_home(PlatformKind::Macos, root.path());
            config.codex.home = root.path().join(".codex");
            std::fs::create_dir_all(config.codex.home.join("sessions")).unwrap();
            config.paths.db_path = root.path().join("panel.sqlite");
            let db = PanelDb::open_with_secret_box(
                &config.paths.db_path,
                SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap();
            Self {
                remote: RemoteConnections::load(root.path()).unwrap(),
                host: HostBridge::new(Default::default()),
                state: DesktopState::new(config, db, PlatformPaths::macos(root.path())),
                root,
            }
        }

        async fn call(&self, command: &str, args: &str) -> Result<Value, String> {
            let ctx = DispatchContext {
                state: &self.state,
                remote: &self.remote,
                host: &self.host,
                isolated: true,
            };
            dispatch(ctx, command, args)
                .await
                .map(|text| serde_json::from_str(&text).unwrap())
        }

        fn audit_rows(&self) -> i64 {
            rusqlite::Connection::open(self.root.path().join("panel.sqlite"))
                .unwrap()
                .query_row("SELECT COUNT(*) FROM audit_log", [], |row| row.get(0))
                .unwrap()
        }
    }

    #[tokio::test]
    async fn arguments_need_the_request_wrapper_and_absent_targets_are_null() {
        let desktop = Desktop::new();
        for (command, args) in [
            ("grok.list", ""),
            ("claude.list", " {} "),
            ("jobs.list", r#"{"limit":1}"#),
            ("dsh.list", ""),
            ("dsh.list", "{}"),
            ("dsh.list", r#"{"request":null}"#),
            ("dsh.list", r#"{"request":{"limit":1}}"#),
            ("dsh.list", r#"{"other":1}"#),
            ("pi.list", r#"{"request":{"archived":false}}"#),
            ("threads.list", r#"{"other":1}"#),
        ] {
            let result = desktop.call(command, args).await;
            assert!(result == Ok(json!([])), "{command} {args}");
        }
        for (command, args) in [
            ("threads.detail", r#"{"id":" absent "}"#),
            ("threads.detail", r#"{"id":"absent","options":null}"#),
            ("threads.blocks", r#"{"id":"absent","options":{"limit":1}}"#),
            ("jobs.detail", r#"{"id":"absent"}"#),
        ] {
            assert_eq!(
                desktop.call(command, args).await,
                Ok(Value::Null),
                "{command}"
            );
        }
        for args in ["", "null", r#"{"other":1}"#] {
            for command in ["system.capabilities", "threads.accountScopeStatus"] {
                assert!(
                    desktop.call(command, args).await.is_ok(),
                    "{command} {args}"
                );
            }
        }
        for (command, args, expected) in [
            ("grok.list", "null", "invalid type: null"),
            ("jobs.list", "null", "invalid type: null"),
            ("dsh.list", "null", "invalid type: null"),
            (
                "dsh.list",
                r#"{"request":{"path":"/"}}"#,
                "unknown field `path`",
            ),
            ("dsh.detail", "", "missing field `request`"),
            (
                "dsh.detail",
                r#"{"sessionKey":"k"}"#,
                "unknown field `sessionKey`",
            ),
            (
                "dsh.detail",
                r#"{"request":{"sessionKey":"k"},"path":"/"}"#,
                "unknown field `path`",
            ),
            (
                "dsh.rename",
                r#"{"request":{"sessionKey":"k"}}"#,
                "missing field `title`",
            ),
            (
                "pi.extension",
                r#"{"request":{"action":"upgrade"}}"#,
                "unknown variant `upgrade`",
            ),
            (
                "pi.extensionStatus",
                r#"{"path":"/"}"#,
                "unknown field `path`",
            ),
            (
                "grok.deleteExecute",
                r#"{"id":"x","confirmed":false}"#,
                "unknown field `id`",
            ),
            ("grok.detail", "{}", "missing field `id`"),
            ("grok.deletePreview", "{}", "missing field `id`"),
            (
                "claude.deletePreview",
                r#"{"id":"x"}"#,
                "missing field `sessionKey`",
            ),
            ("claude.hooksStatus", r#"["grok"]"#, "must be a JSON object"),
            ("threads.detail", "{}", "missing field `id`"),
            (
                "threads.archive",
                r#"{"thread_id":"x"}"#,
                "missing field `threadId`",
            ),
            (
                "sessions.search",
                r#"{"provider":"codex"}"#,
                "unknown field `provider`",
            ),
            ("sessions.bulkExecute", "{}", "missing field `request`"),
            ("cleanup.unifiedExecute", "{}", "missing field `request`"),
            (
                "cleanup.unifiedDryRun",
                r#"{"request":{"all":1}}"#,
                "unknown field `all`",
            ),
            (
                "cleanup.hiddenDryRun",
                r#"{"mode":"start"}"#,
                "unknown field `mode`",
            ),
            (
                "system.capabilities.",
                "",
                "unsupported desktop command: system.capabilities.",
            ),
        ] {
            let error = desktop.call(command, args).await.unwrap_err();
            assert!(error.contains(expected), "{command} {args}: {error}");
            assert!(
                command.ends_with('.') || error.starts_with("invalid command arguments: "),
                "{command}: {error}"
            );
        }
        for (command, args, expected) in [
            ("jobs.detail", r#"{"id":" "}"#, "job_id is required"),
            ("threads.detail", r#"{"id":" "}"#, "thread_id is required"),
            (
                "grok.deleteExecute",
                r#"{"request":{"id":"x","confirmed":false}}"#,
                "Grok deletion requires confirmation",
            ),
        ] {
            assert_eq!(desktop.call(command, args).await, Err(expected.into()));
        }
    }

    #[tokio::test]
    async fn cleanup_previews_name_their_scopes_and_scans_belong_to_the_desktop() {
        let desktop = Desktop::new();
        for (args, scopes) in [
            ("", 6),
            (r#"{"request":null}"#, 6),
            (r#"{"request":{"scopes":["pi_empty"]}}"#, 1),
        ] {
            let plan = desktop.call("cleanup.unifiedDryRun", args).await.unwrap();
            assert_eq!(plan["scopes"].as_array().unwrap().len(), scopes, "{args}");
        }
        let started = desktop
            .call("cleanup.hiddenDryRun", r#"{"request":{"mode":"start"}}"#)
            .await
            .unwrap();
        for (owner, allowed) in [("desktop", true), ("ssh-administrator", false)] {
            let poll = agenthub_core::archive::hidden_scan::request(
                desktop.state.codex_paths(),
                owner.into(),
                serde_json::from_value(json!({"mode": "poll", "scanId": started["scan"]["id"]}))
                    .unwrap(),
            );
            assert_eq!(poll.await.is_ok(), allowed, "{owner}");
        }
    }

    #[tokio::test]
    async fn desktop_mutations_leave_no_business_audit() {
        let desktop = Desktop::new();
        let result = desktop
            .call(
                "sessions.bulkExecute",
                r#"{"request":{"provider":"grok","operation":"delete","confirmed":true,
                    "items":[{"sessionKey":"00000000-0000-4000-8000-000000000009"}]}}"#,
            )
            .await
            .unwrap();
        assert_eq!(result["items"][0]["status"], "succeeded");
        desktop
            .call(
                "cleanup.unifiedExecute",
                r#"{"request":{"confirmed":true,"scopes":["pi_empty"],
                    "targets":[{"scope":"pi_empty","id":"absent/session.jsonl"}]}}"#,
            )
            .await
            .unwrap();
        desktop.call("threads.accountScopeClear", "").await.unwrap();
        assert_eq!(desktop.audit_rows(), 0);
    }

    #[test]
    fn pi_extension_arguments_parse_strictly() {
        for empty in ["", "  ", "{}", "null"] {
            assert!(parse_args::<Option<NoArgs>>(empty).is_ok(), "{empty:?}");
        }
        assert!(parse_args::<Option<NoArgs>>(r#"{"path":"/tmp"}"#).is_err());
        // A missing confirmation parses as unconfirmed, which the use case refuses.
        let request: WrappedRequest<ClaudeHooksRequest> =
            parse_args(r#"{"request":{"action":"install"}}"#).unwrap();
        assert!(!request.request.confirmed);
        for invalid in [
            "{}",
            r#"{"request":{"action":"install","confirmed":true,"path":"/tmp/x.ts"}}"#,
            r#"{"request":{"action":"upgrade","confirmed":true}}"#,
        ] {
            assert!(
                parse_args::<WrappedRequest<ClaudeHooksRequest>>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn provider_hooks_arguments_name_the_provider_and_nothing_else() {
        let status: ProviderHooksStatusRequest = parse_args(r#"{"provider":"grok"}"#).unwrap();
        assert_eq!(
            status.provider,
            agenthub_core::claude::hooks::HookProvider::Grok
        );
        for invalid in [
            "",
            "{}",
            r#"{"provider":"codex"}"#,
            r#"{"provider":"claude","path":"/tmp/settings.json"}"#,
        ] {
            assert!(
                parse_args::<ProviderHooksStatusRequest>(invalid).is_err(),
                "{invalid}"
            );
        }
        let change: ProviderHooksRequest = parse_args(
            r#"{"provider":"antigravity","request":{"action":"install","confirmed":true}}"#,
        )
        .unwrap();
        assert!(change.request.confirmed);
        for invalid in [
            r#"{"request":{"action":"install","confirmed":true}}"#,
            r#"{"provider":"claude"}"#,
            r#"{"provider":"claude","request":{"action":"install","confirmed":true},"path":"/tmp"}"#,
            r#"{"provider":"claude","request":{"action":"install","confirmed":true,"path":"/tmp"}}"#,
        ] {
            assert!(
                parse_args::<ProviderHooksRequest>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn provider_hooks_arguments_given_as_arrays_are_rejected() {
        assert!(parse_args::<ProviderHooksStatusRequest>(r#"["grok"]"#).is_err());
        for invalid in [
            r#"["claude",{"action":"install","confirmed":true}]"#,
            r#"{"provider":"claude","request":["install",true]}"#,
            r#"["claude",["install",true]]"#,
        ] {
            assert!(
                parse_args::<ProviderHooksRequest>(invalid).is_err(),
                "{invalid}"
            );
        }
    }
}
