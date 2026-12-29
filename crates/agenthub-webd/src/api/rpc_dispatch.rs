use super::{
    api_error, archive_thread, get_probe_events, get_probe_settings, get_probe_status, ok,
    patch_probe_settings, rename_thread, restore_thread, start_probe_action, start_update_action,
    system_capabilities, system_update_status, thread_blocks, thread_detail, ApiResponse,
};
use crate::{
    api::payload::{
        rpc_nested_payload_or_empty, rpc_payload, rpc_required_string, rpc_wrapped_payload,
    },
    state::AppState,
};
use agenthub_core::services::{
    commands as rpc_commands,
    probe::{self as probe_service},
    updates::UpdateAction,
    use_cases::{JobDetailRequest, LimitU32Request, QueryLimitRequest},
};
use serde_json::Value;

mod conversations;
mod maintenance;
mod providers;

macro_rules! remote_handlers {
    ($( $id:path => $handler:path, )*) => {
        #[cfg(test)]
        const HANDLED_COMMANDS: &[&str] = &[$($id),*];
        pub(crate) async fn rpc_dispatch(state: AppState, command: String, args: Value) -> ApiResponse {
            match command.as_str() {
                $($id => $handler(state, args).await,)*
                _ => Err(api_error("不支持的远程操作")),
            }
        }
    };
}

remote_handlers! {
    rpc_commands::GITHUB_CI_STATUS => maintenance::handle_github_ci_status,
    rpc_commands::THREADS_SUBAGENT_DETAIL => conversations::handle_threads_subagent_detail,
    rpc_commands::SESSIONS_ATTACHMENT_READ => conversations::handle_sessions_attachment_read,
    rpc_commands::SESSIONS_SEARCH => conversations::handle_sessions_search,
    rpc_commands::SESSIONS_BULK_PREVIEW => conversations::handle_sessions_bulk_preview,
    rpc_commands::SESSIONS_BULK_EXECUTE => conversations::handle_sessions_bulk_execute,
    rpc_commands::GROK_LIST => providers::handle_grok_list,
    rpc_commands::GROK_DETAIL => providers::handle_grok_detail,
    rpc_commands::GROK_RENAME => providers::handle_grok_rename,
    rpc_commands::GROK_DELETE_PREVIEW => providers::handle_grok_delete_preview,
    rpc_commands::GROK_DELETE_EXECUTE => providers::handle_grok_delete_execute,
    rpc_commands::CLAUDE_LIST => providers::handle_claude_list,
    rpc_commands::CLAUDE_DETAIL => providers::handle_claude_detail,
    rpc_commands::CLAUDE_RENAME => providers::handle_claude_rename,
    rpc_commands::CLAUDE_DELETE_PREVIEW => providers::handle_claude_delete_preview,
    rpc_commands::CLAUDE_DELETE_EXECUTE => providers::handle_claude_delete_execute,
    rpc_commands::CLAUDE_HOOKS_STATUS => providers::handle_claude_hooks_status,
    rpc_commands::CLAUDE_HOOKS => providers::handle_claude_hooks,
    rpc_commands::ANTIGRAVITY_LIST => providers::handle_antigravity_list,
    rpc_commands::ANTIGRAVITY_DETAIL => providers::handle_antigravity_detail,
    rpc_commands::ANTIGRAVITY_RENAME => providers::handle_antigravity_rename,
    rpc_commands::ANTIGRAVITY_ARCHIVE => providers::handle_antigravity_archive,
    rpc_commands::ANTIGRAVITY_RESTORE => providers::handle_antigravity_restore,
    rpc_commands::DSH_LIST => providers::handle_dsh_list,
    rpc_commands::DSH_DETAIL => providers::handle_dsh_detail,
    rpc_commands::DSH_RENAME => providers::handle_dsh_rename,
    rpc_commands::DSH_ARCHIVE => providers::handle_dsh_archive,
    rpc_commands::DSH_RESTORE => providers::handle_dsh_restore,
    rpc_commands::PI_LIST => providers::handle_pi_list,
    rpc_commands::PI_DETAIL => providers::handle_pi_detail,
    rpc_commands::PI_RENAME => providers::handle_pi_rename,
    rpc_commands::PI_EXTENSION_STATUS => providers::handle_pi_extension_status,
    rpc_commands::PI_EXTENSION => providers::handle_pi_extension,
    rpc_commands::PROBE_STATUS => maintenance::handle_probe_status,
    rpc_commands::PROBE_SETTINGS_GET => maintenance::handle_probe_settings_get,
    rpc_commands::PROBE_SETTINGS_SAVE => maintenance::handle_probe_settings_save,
    rpc_commands::PROBE_EVENTS => maintenance::handle_probe_events,
    rpc_commands::PROBE_BARK_TEST => maintenance::handle_probe_bark_test,
    rpc_commands::PROBE_INSTALL_HOOKS => maintenance::handle_probe_install_hooks,
    rpc_commands::PROBE_REMOVE_HOOKS => maintenance::handle_probe_remove_hooks,
    rpc_commands::CLEANUP_UNIFIED_DRY_RUN => maintenance::handle_cleanup_unified_dry_run,
    rpc_commands::CLEANUP_UNIFIED_EXECUTE => maintenance::handle_cleanup_unified_execute,
    rpc_commands::CLEANUP_HIDDEN_DRY_RUN => maintenance::handle_cleanup_hidden_dry_run,
    rpc_commands::UPDATES_STATUS => maintenance::handle_updates_status,
    rpc_commands::UPDATES_CHECK => maintenance::handle_updates_check,
    rpc_commands::UPDATES_INSTALL => maintenance::handle_updates_install,
    rpc_commands::UPDATES_PRUNE => maintenance::handle_updates_prune,
    rpc_commands::THREADS_LIST => conversations::handle_threads_list,
    rpc_commands::THREADS_DETAIL => conversations::handle_threads_detail,
    rpc_commands::THREADS_BLOCKS => conversations::handle_threads_blocks,
    rpc_commands::THREADS_ARCHIVE => conversations::handle_threads_archive,
    rpc_commands::THREADS_RESTORE => conversations::handle_threads_restore,
    rpc_commands::THREADS_RENAME => conversations::handle_threads_rename,
    rpc_commands::THREADS_ACCOUNT_SCOPE_STATUS => conversations::handle_threads_account_scope_status,
    rpc_commands::THREADS_ACCOUNT_SCOPE_CLEAR => conversations::handle_threads_account_scope_clear,
    rpc_commands::SYSTEM_CAPABILITIES => maintenance::handle_system_capabilities,
    rpc_commands::JOBS_LIST => maintenance::handle_jobs_list,
    rpc_commands::JOBS_DETAIL => maintenance::handle_jobs_detail,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;
    fn state() -> AppState {
        let (config, root) = super::super::test_support::sandboxed_test_config();
        AppState::new(
            config,
            agenthub_core::db::PanelDb::open_with_secret_box(
                ":memory:",
                agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap(),
        )
        .with_test_sandbox(root)
    }
    #[tokio::test]
    async fn attachments_reject_client_paths() {
        let error = rpc_dispatch(state(), "sessions.attachmentRead".into(), json!({"request":{"provider":"codex","sessionKey":"example","messageId":"m","attachmentId":"a","path":"/etc/passwd"}})).await.unwrap_err();
        assert!(error.message.contains("unknown field `path`"));
    }
    #[tokio::test]
    async fn unconfirmed_delete_and_unknown_commands_are_rejected() {
        let st = state();
        let error = rpc_dispatch(
            st.clone(),
            "grok.deleteExecute".into(),
            json!({"request":{"id":"fixture-grok-session","confirmed":false}}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.message, "Grok deletion requires confirmation");
        assert_eq!(
            rpc_dispatch(st.clone(), "unknown.command".into(), json!({}))
                .await
                .unwrap_err()
                .message,
            "不支持的远程操作"
        );
        assert!(st.db.list_jobs(10).unwrap().is_empty());
        assert!(st.db.due_notification_deliveries(10).unwrap().is_empty());
    }
    #[tokio::test]
    async fn pi_extension_status_takes_no_arguments_and_changes_need_confirmation() {
        let st = state();
        let agent = std::env::temp_dir().join(format!("agenthub-rpc-pi-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&agent).unwrap();
        let _env =
            crate::api::test_support::AsyncEnvGuard::set_many(&[("PI_CODING_AGENT_DIR", &agent)])
                .await;
        let path = agent.join("extensions/agenthub-status.ts");
        for args in [Value::Null, json!({})] {
            let raw = rpc_dispatch(st.clone(), "pi.extensionStatus".into(), args)
                .await
                .unwrap();
            let status: Value = serde_json::from_str(raw.get()).unwrap();
            assert_eq!(status["installed"], false);
            assert_eq!(status["managedCount"], 0);
            assert_eq!(status["changed"], false);
            assert_eq!(status["configPath"], path.display().to_string());
        }
        assert!(rpc_dispatch(
            st.clone(),
            "pi.extensionStatus".into(),
            json!({"path": "/tmp"})
        )
        .await
        .is_err());
        for args in [
            json!({"request": {"action": "install"}}),
            json!({"request": {"action": "install", "confirmed": false}}),
            json!({"request": {"action": "status", "confirmed": true}}),
            json!({"request": {"action": "install", "confirmed": true, "path": "/tmp/x.ts"}}),
            json!({}),
        ] {
            assert!(
                rpc_dispatch(st.clone(), "pi.extension".into(), args.clone())
                    .await
                    .is_err(),
                "{args}"
            );
        }
        assert!(!path.exists());
        let raw = rpc_dispatch(
            st.clone(),
            "pi.extension".into(),
            json!({"request": {"action": "install", "confirmed": true}}),
        )
        .await
        .unwrap();
        let status: Value = serde_json::from_str(raw.get()).unwrap();
        assert_eq!(status["installed"], true);
        assert_eq!(status["changed"], true);
        // The extension wakes this instance's monitor with its own config.
        let wake = |instance: &AppState| {
            let platform = instance.platform();
            format!(
                "const WAKE: string[] | null = [{}, \"--config\", {}, \"pi-hook\"];",
                serde_json::to_string(&platform.daemon_binary()).unwrap(),
                serde_json::to_string(&platform.config_file).unwrap()
            )
        };
        let rendered = std::fs::read_to_string(&path).unwrap();
        assert!(rendered.contains(&wake(&st)));
        assert!(rendered.contains(
            "[\"/usr/local/bin/agenthub-webd\", \"--config\", \"/etc/agenthub-webd/config.toml\", \"pi-hook\"]"
        ));
        let named = st
            .clone()
            .with_config_path("/etc/agenthub-webd-example/config.toml".into());
        let raw = rpc_dispatch(named.clone(), "pi.extensionStatus".into(), Value::Null)
            .await
            .unwrap();
        let status: Value = serde_json::from_str(raw.get()).unwrap();
        assert_eq!(
            status["installed"], false,
            "another instance's wake command"
        );
        let raw = rpc_dispatch(
            named.clone(),
            "pi.extension".into(),
            json!({"request": {"action": "install", "confirmed": true}}),
        )
        .await
        .unwrap();
        let status: Value = serde_json::from_str(raw.get()).unwrap();
        assert_eq!(status["installed"], true);
        let rendered = std::fs::read_to_string(&path).unwrap();
        assert!(rendered.contains(&wake(&named)));
        assert!(rendered.contains("\"/etc/agenthub-webd-example/config.toml\""));
        let raw = rpc_dispatch(
            st.clone(),
            "pi.extension".into(),
            json!({"request": {"action": "remove", "confirmed": true}}),
        )
        .await
        .unwrap();
        let status: Value = serde_json::from_str(raw.get()).unwrap();
        assert_eq!(status["installed"], false);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&agent);
    }

    #[tokio::test]
    async fn provider_hooks_status_is_a_read_and_changes_need_a_confirmed_install_or_remove() {
        let root =
            std::env::temp_dir().join(format!("agenthub-rpc-hooks-{}", uuid::Uuid::new_v4()));
        let claude = root.join("claude");
        let grok = root.join("grok");
        std::fs::create_dir_all(&claude).unwrap();
        let _env = crate::api::test_support::AsyncEnvGuard::set_many(&[
            ("CLAUDE_CONFIG_DIR", &claude),
            ("GROK_HOME", &grok),
        ])
        .await;
        // The fixture's own daemon binary, never the system's.
        let platform = agenthub_core::platform::PlatformPaths {
            data_dir: root.join("data"),
            config_file: root.join("config.toml"),
            service_kind: "fixture".into(),
            ..agenthub_core::platform::PlatformPaths::linux_server()
        };
        let binary = platform.daemon_binary();
        assert!(binary.starts_with(&root));
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "fixture").unwrap();
        let st = state().with_platform(platform);
        let settings = claude.join("settings.json");
        for (provider, path) in [
            ("claude", settings.clone()),
            ("grok", grok.join("hooks/agenthub.json")),
        ] {
            let raw = rpc_dispatch(
                st.clone(),
                "claude.hooksStatus".into(),
                json!({"provider": provider}),
            )
            .await
            .unwrap();
            let status: Value = serde_json::from_str(raw.get()).unwrap();
            assert_eq!(status["installed"], false);
            assert_eq!(status["managedCount"], 0);
            assert_eq!(status["disabled"], false);
            assert!(status.get("blockedReason").is_none());
            assert_eq!(status["configPath"], path.display().to_string());
        }
        for args in [
            Value::Null,
            json!({}),
            json!({"provider": "codex"}),
            json!({"provider": "claude", "path": "/tmp/settings.json"}),
            json!({"provider": "claude", "request": {"action": "status", "confirmed": true}}),
        ] {
            assert!(
                rpc_dispatch(st.clone(), "claude.hooksStatus".into(), args.clone())
                    .await
                    .is_err(),
                "{args}"
            );
        }
        for args in [
            json!({"provider": "claude", "request": {"action": "install"}}),
            json!({"provider": "claude", "request": {"action": "install", "confirmed": false}}),
            json!({"provider": "claude", "request": {"action": "status", "confirmed": true}}),
            json!({"provider": "claude", "request": {"action": "install", "confirmed": true, "path": "/tmp/x.json"}}),
            json!({"provider": "claude", "request": {"action": "install", "confirmed": true}, "path": "/tmp/x.json"}),
            json!({"request": {"action": "install", "confirmed": true}}),
            json!({"provider": "claude"}),
            json!({}),
        ] {
            assert!(
                rpc_dispatch(st.clone(), "claude.hooks".into(), args.clone())
                    .await
                    .is_err(),
                "{args}"
            );
        }
        assert!(!settings.exists());
        for provider in ["claude", "grok"] {
            let raw = rpc_dispatch(
                st.clone(),
                "claude.hooks".into(),
                json!({"provider": provider, "request": {"action": "install", "confirmed": true}}),
            )
            .await
            .unwrap();
            let status: Value = serde_json::from_str(raw.get()).unwrap();
            assert_eq!(status["installed"], true, "{provider}");
            assert_eq!(status["changed"], true, "{provider}");
        }
        let installed: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
        assert_eq!(
            installed["hooks"]["Stop"][0]["hooks"][0]["command"],
            format!(
                "'{}' --config '{}' claude-hook",
                binary.display(),
                root.join("config.toml").display()
            )
        );
        let raw = rpc_dispatch(
            st.clone(),
            "claude.hooks".into(),
            json!({"provider": "claude", "request": {"action": "remove", "confirmed": true}}),
        )
        .await
        .unwrap();
        let status: Value = serde_json::from_str(raw.get()).unwrap();
        assert_eq!(status["installed"], false);
        assert_eq!(status["managedCount"], 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn job_detail_defaults_to_full_output_and_supports_summary_reads() {
        let state = state();
        state
            .db
            .create_job("fixture", "fixture", "Fixture job")
            .unwrap();
        state
            .db
            .append_job_output("fixture", "fixture output\n")
            .unwrap();
        for (args, expected) in [
            (json!({"id":"fixture"}), "fixture output\n"),
            (
                json!({"id":"fixture","includeOutput":true}),
                "fixture output\n",
            ),
            (json!({"id":"fixture","includeOutput":false}), ""),
        ] {
            let raw = rpc_dispatch(state.clone(), "jobs.detail".into(), args)
                .await
                .unwrap();
            let job: Value = serde_json::from_str(raw.get()).unwrap();
            assert_eq!(job["output"], expected);
            assert_eq!(job["id"], "fixture");
        }
    }
    async fn outcome(state: &AppState, command: &str, args: Value) -> Result<Value, String> {
        rpc_dispatch(state.clone(), command.into(), args)
            .await
            .map(|raw| serde_json::from_str(raw.get()).unwrap())
            .map_err(|error| error.message)
    }

    #[tokio::test]
    async fn arguments_keep_every_form_protocol_two_clients_send() {
        let root = std::env::temp_dir().join(format!("agenthub-rpc-args-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let _env = crate::api::test_support::AsyncEnvGuard::set_many(&[
            ("GROK_HOME", &root),
            ("CLAUDE_CONFIG_DIR", &root),
            ("DSH_HOME", &root),
            ("PI_CODING_AGENT_DIR", &root),
        ])
        .await;
        let st = state();
        for (command, args) in [
            ("grok.list", Value::Null),
            ("grok.list", json!({})),
            ("claude.list", Value::Null),
            ("jobs.list", Value::Null),
            ("jobs.list", json!({"limit": 1, "other": 1})),
            ("dsh.list", Value::Null),
            ("dsh.list", json!({})),
            ("dsh.list", json!({"limit": 1})),
            ("dsh.list", json!({"request": {"limit": 1}, "other": 1})),
            ("pi.list", json!({"archived": false})),
            ("threads.list", json!({"other": 1})),
        ] {
            let result = outcome(&st, command, args.clone()).await;
            assert!(result == Ok(json!([])), "{command} {args}");
        }
        assert_eq!(
            outcome(&st, "probe.events", Value::Null).await.unwrap()["events"],
            json!([])
        );
        for command in ["system.capabilities", "threads.accountScopeStatus"] {
            for args in [Value::Null, json!({"other": 1})] {
                assert!(outcome(&st, command, args).await.is_ok(), "{command}");
            }
        }
        for (command, args, expected) in [
            ("threads.list", Value::Null, "invalid type: null"),
            ("dsh.list", json!({"other": 1}), "unknown field `other`"),
            ("dsh.list", json!({"request": null}), "invalid type: null"),
            (
                "dsh.list",
                json!({"request": {"path": "/tmp"}}),
                "unknown field `path`",
            ),
            (
                "antigravity.list",
                json!({"request": {"path": "/tmp"}}),
                "unknown field `path`",
            ),
            ("dsh.detail", json!({}), "missing field `sessionKey`"),
            (
                "dsh.detail",
                json!({"request": {}}),
                "missing field `sessionKey`",
            ),
            (
                "dsh.detail",
                json!({"sessionKey": "k", "path": "/tmp"}),
                "unknown field `path`",
            ),
            (
                "pi.rename",
                json!({"sessionKey": "k"}),
                "missing field `title`",
            ),
            (
                "antigravity.archive",
                json!({"sessionKey": "k", "path": "/"}),
                "unknown field `path`",
            ),
            (
                "cleanup.hiddenDryRun",
                json!({"mode": "start", "all": 1}),
                "unknown field `all`",
            ),
            (
                "cleanup.unifiedDryRun",
                json!({"request": null}),
                "invalid type: null",
            ),
            (
                "cleanup.unifiedDryRun",
                json!({"request": {"all": 1}}),
                "unknown field `all`",
            ),
            (
                "cleanup.unifiedExecute",
                json!({"scopes": []}),
                "missing field `confirmed`",
            ),
            (
                "sessions.search",
                json!({"path": "/tmp"}),
                "unknown field `path`",
            ),
            (
                "sessions.bulkExecute",
                json!({"path": "/tmp"}),
                "unknown field `path`",
            ),
            (
                "claude.detail",
                json!({"sessionKey": "k", "path": "/"}),
                "unknown field `path`",
            ),
            (
                "claude.rename",
                json!({"request": {"sessionKey": "k", "title": "t"}}),
                "missing field",
            ),
            ("grok.rename", json!({"id": "x"}), "missing field `title`"),
            (
                "threads.rename",
                json!({"threadId": "x"}),
                "missing field `name`",
            ),
            (
                "github.ci.status",
                json!({"other": 1}),
                "unknown field `other`",
            ),
            (
                "pi.extensionStatus",
                json!({"path": "/"}),
                "pi.extensionStatus 不接受参数",
            ),
            ("jobs.detail", json!({}), "missing field `id`"),
            ("jobs.detail", json!({"id": " "}), "job_id is required"),
            ("jobs.detail", json!({"id": "absent"}), "job not found"),
            ("grok.detail", json!({}), "id is required"),
            ("grok.deletePreview", json!({"id": " "}), "id is required"),
            (
                "claude.deletePreview",
                json!({"sessionKey": 1}),
                "sessionKey is required",
            ),
            (
                "threads.archive",
                json!({"thread_id": "x"}),
                "threadId is required",
            ),
            ("threads.restore", json!({}), "threadId is required"),
            ("threads.detail", json!({}), "id is required"),
            (
                "threads.detail",
                json!({"id": "x", "options": null}),
                "invalid type: null",
            ),
            (
                "threads.detail",
                json!({"id": " absent "}),
                "thread not found",
            ),
            (
                "threads.blocks",
                json!({"id": "absent", "options": {"limit": 1}}),
                "thread not found",
            ),
            (
                "grok.deleteExecute",
                json!({"id": "x", "confirmed": false}),
                "requires confirmation",
            ),
        ] {
            let error = outcome(&st, command, args.clone()).await.unwrap_err();
            assert!(error.contains(expected), "{command} {args}: {error}");
            assert!(!error.contains("command arguments"), "{command}: {error}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shared_mutations_are_audited_as_the_service_administrator() {
        let (config, sandbox) = super::super::test_support::sandboxed_test_config();
        std::fs::create_dir_all(config.paths.db_path.parent().unwrap()).unwrap();
        let grok = sandbox.join(".grok");
        std::fs::create_dir_all(&grok).unwrap();
        let _env = crate::api::test_support::AsyncEnvGuard::set_many(&[("GROK_HOME", &grok)]).await;
        let db_path = config.paths.db_path.clone();
        let st = AppState::new(
            config,
            agenthub_core::db::PanelDb::open_with_secret_box(
                &db_path,
                agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap(),
        )
        .with_test_sandbox(sandbox);
        let audits = || {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let mut query = conn
                .prepare("SELECT admin_id, action, target_type, target_id, detail_json FROM audit_log ORDER BY id")
                .unwrap();
            let rows = query
                .query_map([], |row| {
                    Ok(json!([
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        serde_json::from_str::<Value>(&row.get::<_, String>(4)?).unwrap(),
                    ]))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rows
        };
        let batch = |confirmed: bool| {
            json!({"request": {"provider": "grok", "operation": "delete", "confirmed": confirmed,
                "items": [{"sessionKey": "00000000-0000-4000-8000-000000000009"}]}})
        };
        let requested = json!(["ssh-administrator", "sessions.bulkExecute.requested", "sessions", null,
            {"provider": "grok", "operation": "delete", "count": 1}]);
        // Arguments that do not parse are not a request; a refused batch is one without a result.
        assert!(outcome(&st, "sessions.bulkExecute", json!({"request": {}}))
            .await
            .is_err());
        assert!(audits().is_empty());
        assert!(outcome(&st, "sessions.bulkExecute", batch(false))
            .await
            .is_err());
        assert_eq!(audits(), [requested.clone()]);
        let result = outcome(&st, "sessions.bulkExecute", batch(true))
            .await
            .unwrap();
        assert_eq!(result["items"][0]["status"], "succeeded");
        assert_eq!(
            audits()[1..],
            [
                requested,
                json!(["ssh-administrator", "sessions.bulkExecute.completed", "sessions", null,
                    {"succeeded": 1, "blocked": 0, "failed": 0}])
            ]
        );

        let cleanup = |confirmed: bool| {
            json!({"request": {"confirmed": confirmed, "scopes": ["pi_empty"],
                "targets": [{"scope": "pi_empty", "id": "absent/session.jsonl", "fingerprint": "f"}]}})
        };
        assert!(outcome(&st, "cleanup.unifiedExecute", cleanup(false))
            .await
            .is_err());
        assert_eq!(audits().len(), 3);
        let result = outcome(&st, "cleanup.unifiedExecute", cleanup(true))
            .await
            .unwrap();
        assert_eq!(
            audits()[3..],
            [
                json!(["ssh-administrator", "unified_cleanup.execute", "unified_cleanup", null, {
                    "deleted_count": result["deletedCount"],
                    "deleted_bytes": result["deletedBytes"],
                    "failed_count": result["failedCount"],
                }])
            ]
        );
    }

    #[tokio::test]
    async fn hidden_scans_belong_to_the_service_administrator() {
        let st = state();
        let started = outcome(&st, "cleanup.hiddenDryRun", json!({"mode": "start"}))
            .await
            .unwrap();
        let poll = |owner: &str| {
            agenthub_core::archive::hidden_scan::request(
                st.codex_paths(),
                owner.into(),
                serde_json::from_value(json!({"mode": "poll", "scanId": started["scan"]["id"]}))
                    .unwrap(),
            )
        };
        assert!(poll("ssh-administrator").await.is_ok());
        assert_eq!(
            poll("desktop").await.unwrap_err().to_string(),
            "扫描不属于当前来源"
        );
    }

    #[test]
    fn rpc_dispatch_match_arms_cover_contract_linux_rpc_actions() {
        let contract: serde_json::Value =
            serde_json::from_str(include_str!("../../../../contracts/agenthub-contract.json"))
                .expect("contract registry must be valid JSON");
        let contract_linux_rpc = contract
            .get("actions")
            .and_then(serde_json::Value::as_array)
            .expect("contract actions must be an array")
            .iter()
            .filter_map(|action| action.get("linuxRpc").and_then(serde_json::Value::as_str))
            .collect::<BTreeSet<_>>();
        let allowed_rpc = rpc_commands::ALLOWED_RPC_COMMANDS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();

        assert_eq!(
            contract_linux_rpc, allowed_rpc,
            "contract registry Linux RPC names must match the core allowlist"
        );
        assert_eq!(
            contract_linux_rpc,
            HANDLED_COMMANDS.iter().copied().collect()
        );
    }

    #[tokio::test]
    async fn invalid_limit_types_are_rejected_instead_of_silently_coerced_to_default() {
        let st = state();
        for (cmd, bad_args) in [
            ("grok.list", json!({"limit": "not-a-number"})),
            (
                "grok.detail",
                json!({"id": "11111111-1111-4111-8111-111111111111", "limit": "bad"}),
            ),
            ("claude.list", json!({"limit": -5})),
            ("probe.events", json!({"limit": "bad"})),
        ] {
            let res = rpc_dispatch(st.clone(), cmd.into(), bad_args).await;
            assert!(res.is_err(), "{cmd} must reject malformed limit payload");
        }
    }
}
