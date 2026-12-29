//! Actions only the desktop app has, or answers in its own way. Every other command goes to the
//! table it shares with the service.
use super::plans;
use crate::{
    host::HostBridge,
    overview::DesktopState,
    remote::{self, RemoteConnections},
    services::{probe, settings, threads, updates},
};
use agenthub_core::{
    claude::{self, ClaudePaths},
    codex::CodexPaths,
    db::PanelDb,
    grokbot::{self, GrokBotPaths},
    platform::PlatformPaths,
    services::{
        commands as ids,
        dispatch::{self as shared, blocking, encode, Args, Host, Reply},
        jobs::ThreadRenameRequest,
        probe::{ProbeAction, ProbeStatusRequest},
        use_cases::{job_detail, list_jobs, LimitU32Request},
    },
};
use anyhow::{anyhow, Error};
use serde::Serialize;

#[derive(Clone, Copy)]
pub(crate) struct DispatchContext<'a> {
    pub(crate) state: &'a DesktopState,
    pub(crate) remote: &'a RemoteConnections,
    pub(crate) host: &'a HostBridge,
    pub(crate) isolated: bool,
}

impl Host for DesktopState {
    const OWNER: &'static str = "desktop";
    fn platform(&self) -> &PlatformPaths {
        DesktopState::platform(self)
    }
    fn db(&self) -> &PanelDb {
        &self.db
    }
    fn codex_paths(&self) -> CodexPaths {
        DesktopState::codex_paths(self)
    }
}

fn reply<T: Serialize>(result: Result<T, String>) -> Reply {
    encode(&result.map_err(Error::msg)?)
}

fn error_text(command: &str, error: Error) -> String {
    match command {
        ids::CLEANUP_UNIFIED_DRY_RUN if error.is::<tokio::task::JoinError>() => {
            "全平台清理预览任务未完成".into()
        }
        ids::CLEANUP_UNIFIED_EXECUTE if error.is::<tokio::task::JoinError>() => {
            "全平台清理任务未完成".into()
        }
        _ => error.to_string(),
    }
}

pub(crate) async fn dispatch(
    ctx: DispatchContext<'_>,
    command: &str,
    args_json: &str,
) -> Result<String, String> {
    let args = Args::Desktop(args_json);
    let reply = match answer(ctx, command, args).await {
        Some(reply) => reply,
        None => shared::dispatch(ctx.state, command, args)
            .await
            .unwrap_or_else(|| Err(anyhow!("unsupported desktop command: {command}"))),
    };
    reply
        .map(|json| Box::<str>::from(json).into())
        .map_err(|error| error_text(command, error))
}

macro_rules! desktop_actions {
    ($ctx:ident, $state:ident, $args:ident; $($id:ident => $reply:expr,)*) => {
        #[cfg(test)]
        pub(crate) const DESKTOP_COMMANDS: &[&str] = &[$(ids::$id),*];

        async fn answer($ctx: DispatchContext<'_>, command: &str, $args: Args<'_>) -> Option<Reply> {
            let $state = $ctx.state;
            Some(match command {
                $(ids::$id => $reply.await,)*
                _ => return None,
            })
        }
    };
}

desktop_actions! { ctx, state, args;
    THREADS_ARCHIVE => blocking(state, args.text("threadId"), |state, id| {
        threads::archive_thread_with_state(state, &id)
    }),
    THREADS_RESTORE => blocking(state, args.text("threadId"), |state, id| {
        threads::restore_thread_with_state(state, &id)
    }),
    THREADS_RENAME => async {
        let request: ThreadRenameRequest = args.all()?;
        encode(&threads::rename_thread_with_state(state, request.thread_id, request.name).await?)
    },
    CLAUDE_OWNERSHIP_DIAGNOSTICS => blocking(state, args.text("sessionKey"), |_, key| {
        claude::claude_ownership_diagnostics(&ClaudePaths::default_for_user()?, &key)
    }),
    GROKBOT_LIST => blocking(state, args.wrapped_or_default(), |_, request| {
        grokbot::list(&GrokBotPaths::default_for_user()?, &request)
    }),
    GROKBOT_DETAIL => blocking(state, args.request(), |_, request| {
        grokbot::detail(&GrokBotPaths::default_for_user()?, &request)
    }),
    PLANS_SAVE => async { reply(plans::savePlanMarkdown(args.request()?).await) },

    JOBS_LIST => blocking(state, args.all(), |state, request: LimitU32Request| {
        list_jobs(&state.db, request.limit)
    }),
    JOBS_DETAIL => blocking(state, args.all(), |state, request| job_detail(&state.db, &request)),
    GITHUB_CI_STATUS => blocking(state, args.all(), |state, request| {
        probe::desktop_github_ci_status(state, request).map_err(Error::msg)
    }),
    PROBE_STATUS => async {
        let refresh = args.all::<ProbeStatusRequest>()?.refresh.unwrap_or(false);
        encode(&probe::desktop_probe_status_with_options(state, refresh).await?)
    },
    PROBE_SETTINGS_GET => blocking(state, Ok(()), |state, ()| {
        settings::probe_settings_with_state(state)
    }),
    PROBE_SETTINGS_SAVE => blocking(state, args.settings(), settings::probe_save_settings_with_state),
    PROBE_EVENTS => blocking(state, args.all(), |state, request: LimitU32Request| {
        settings::probe_events_with_state(state, request.limit)
    }),
    PROBE_BARK_TEST => blocking(state, Ok(ProbeAction::BarkTest), settings::probe_action_with_state),
    PROBE_INSTALL_HOOKS => {
        blocking(state, Ok(ProbeAction::InstallHooks), settings::probe_action_with_state)
    },
    PROBE_REMOVE_HOOKS => {
        blocking(state, Ok(ProbeAction::RemoveHooks), settings::probe_action_with_state)
    },
    UPDATES_STATUS => blocking(state, Ok(()), |state, ()| {
        updates::desktop_update_status_with_state(state, None, None)
    }),
    UPDATES_CHECK => async { reply(updates::check_update_status(state).await) },
    UPDATES_INSTALL => async {
        reply(updates::install_update_and_restart(state, ctx.host, ctx.isolated).await)
    },

    REMOTE_GET => async { reply(remote::remoteGet(ctx.remote).await) },
    REMOTE_SSH_HOSTS => async { reply(remote::remoteSshHosts().await) },
    REMOTE_SSH_DELETE => async { reply(remote::remoteSshDelete(ctx.remote, args.request()?).await) },
    REMOTE_VERIFY => async { reply(remote::remoteVerify(ctx.remote, args.request()?).await) },
    REMOTE_SAVE => async { reply(remote::remoteSave(ctx.remote, args.request()?).await) },
    REMOTE_INSTALL => async { reply(remote::remoteInstall(ctx.remote, args.request()?).await) },
    REMOTE_REMOVE => async { reply(remote::remoteRemove(ctx.remote, args.request()?)) },
    REMOTE_SELECT => async { reply(remote::remoteSelect(ctx.remote, args.request()?).await) },
    // Forwarded as it came: the reply belongs to the selected machine.
    REMOTE_INVOKE => async {
        remote::remoteInvokeRaw(ctx.remote, args.request()?).await.map_err(Error::msg)
    },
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

    #[tokio::test]
    async fn an_unfinished_cleanup_task_is_reported_without_its_panic() {
        for (command, expected) in [
            ("cleanup.unifiedDryRun", "全平台清理预览任务未完成"),
            ("cleanup.unifiedExecute", "全平台清理任务未完成"),
        ] {
            let task = tokio::spawn(async { panic!("fixture") });
            assert_eq!(
                error_text(command, task.await.unwrap_err().into()),
                expected
            );
            assert_eq!(error_text(command, anyhow!("refused")), "refused");
        }
    }
}
