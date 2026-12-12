use super::*;

struct Fixture {
    dir: PathBuf,
    binary: PathBuf,
    config: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("agenthub-webd");
        fs::write(&binary, "fixture").unwrap();
        let config = dir.join("fixture.toml");
        Self {
            dir,
            binary,
            config,
        }
    }

    fn run(
        &self,
        path: &Path,
        handler: &str,
        action: ClaudeHooksAction,
    ) -> Result<ClaudeHooksStatus> {
        manage_file(
            path,
            handler,
            "Fixture",
            &self.binary,
            &self.config,
            ClaudeHooksRequest {
                action,
                confirmed: true,
            },
        )
    }

    fn repair(&self, path: &Path, handler: &str) -> Result<bool> {
        repair_file(path, handler, "Fixture", &self.binary, &self.config)
    }

    fn legacy(&self, config: &Path, handler: &str) -> Value {
        json!({"type": "command", "command": self.binary, "args": ["--config", config, handler], "async": true})
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn json_at(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn merge_repair_remove_preserve_user_hooks_and_reject_conflicts() {
    let f = Fixture::new("claude-hooks");
    let path = f.dir.join("settings.json");
    let original = json!({"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"user-fixture","args":[]}]}]}});
    fs::write(&path, original.to_string()).unwrap();
    let run = |action| f.run(&path, HANDLER, action);
    let status = run(ClaudeHooksAction::Install).unwrap();
    assert!(status.installed && status.config_path == path.display().to_string());
    assert_eq!(status.managed_count, 4);
    assert!(!status.disabled && status.blocked_reason.is_none());
    assert!(!run(ClaudeHooksAction::Install).unwrap().changed);
    let installed = json_at(&path);
    assert_eq!(installed["theme"], "dark");
    assert_eq!(installed["hooks"]["Stop"][0], original["hooks"]["Stop"][0]);
    let entry = &installed["hooks"]["Stop"][1]["hooks"][0];
    assert_eq!(
        entry["command"],
        format!(
            "'{}' --config '{}' {HANDLER}",
            f.binary.display(),
            f.config.display()
        )
    );
    assert!(entry.get("args").is_none());
    assert_eq!(entry["async"], true);
    let permission = &installed["hooks"]["PermissionRequest"][0];
    assert_eq!(permission["matcher"], "ExitPlanMode|AskUserQuestion");
    assert_eq!(permission["hooks"][0], *entry);
    assert!(!run(ClaudeHooksAction::Remove).unwrap().installed);
    assert!(!run(ClaudeHooksAction::Remove).unwrap().changed);

    SETTINGS_CHECKPOINT.with(|s| {
        *s.borrow_mut() = Some(Box::new(|p| fs::write(p, "{\"concurrent\":true}").unwrap()))
    });
    assert!(run(ClaudeHooksAction::Install).is_err());
    SETTINGS_CHECKPOINT.with(|s| *s.borrow_mut() = None);
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"concurrent\":true}");
    for broken in ["{broken", "[]", "{\"hooks\":{\"Stop\":false}}"] {
        fs::write(&path, broken).unwrap();
        assert!(run(ClaudeHooksAction::Install).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }

    // Grok hook cleans legacy claude-hook / misplaced top-level keys, omits async and empty matcher.
    let grok_path = f.dir.join("grok/hooks/agenthub.json");
    fs::create_dir_all(grok_path.parent().unwrap()).unwrap();
    fs::write(
        &grok_path,
        serde_json::to_vec(&json!({
            "Stop": [{"hooks": [expected_for_handler(&f.binary, &f.config, GROK_HANDLER)]}],
            "Notification": [{"hooks": [{"type": "command", "command": "/usr/local/bin/user-grok-hook"}]}],
            "hooks": {
                "Stop": [{"matcher": "", "hooks": [f.legacy(&f.config, HANDLER)]}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let run_grok = |action| f.run(&grok_path, GROK_HANDLER, action);
    assert_eq!(
        run_grok(ClaudeHooksAction::Status).unwrap().managed_count,
        2
    );
    let grok_st = run_grok(ClaudeHooksAction::Install).unwrap();
    assert!(grok_st.installed && grok_st.managed_count == 3);
    let grok_json = json_at(&grok_path);
    assert!(grok_json.get("Stop").is_none());
    assert!(grok_json["hooks"].get("PermissionRequest").is_none());
    assert_eq!(
        grok_json["Notification"][0]["hooks"][0]["command"],
        "/usr/local/bin/user-grok-hook"
    );
    assert!(grok_json["hooks"]["Stop"][0].get("matcher").is_none());
    let grok_entry = &grok_json["hooks"]["Stop"][0]["hooks"][0];
    assert!(grok_entry.get("async").is_none() && grok_entry.get("args").is_none());
    assert!(grok_entry["command"]
        .as_str()
        .unwrap()
        .ends_with(&format!("' {GROK_HANDLER}")));
    let grok_rem = run_grok(ClaudeHooksAction::Remove).unwrap();
    assert!(!grok_rem.installed && grok_rem.managed_count == 0);

    // Antigravity hook registers Stop under top-level "agenthub" and cleans command-style or args-style "hooks".
    let agy_path = f.dir.join("gemini/config/hooks.json");
    fs::create_dir_all(agy_path.parent().unwrap()).unwrap();
    fs::write(
        &agy_path,
        serde_json::to_vec(&json!({
            "cargo-target-gc": {
                "enabled": true,
                "Stop": [{"type": "command", "command": "/bin/true", "decision": "stop", "timeout": 10}]
            },
            "hooks": {
                "AfterAgent": [{"matcher": "*", "hooks": [
                    {"name": "agenthub-antigravity-hook", "type": "command", "command": antigravity_command_string(&f.binary, &f.config), "timeout": 10000},
                    {"name": "agenthub-third-party", "type": "command", "command": "/opt/other/bin/agenthub-custom", "timeout": 5000}
                ]}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let run_agy = |action| f.run(&agy_path, ANTIGRAVITY_HANDLER, action);
    assert_eq!(run_agy(ClaudeHooksAction::Status).unwrap().managed_count, 1);
    let agy_st = run_agy(ClaudeHooksAction::Install).unwrap();
    assert!(agy_st.installed && agy_st.managed_count == 1);
    let agy_json = json_at(&agy_path);
    assert_eq!(
        agy_json["hooks"]["AfterAgent"][0]["hooks"][0]["command"],
        "/opt/other/bin/agenthub-custom"
    );
    assert_eq!(agy_json["cargo-target-gc"]["enabled"], true);
    assert_eq!(agy_json["cargo-target-gc"]["Stop"][0]["decision"], "stop");
    assert_eq!(agy_json["agenthub"]["enabled"], true);
    let agy_rem = run_agy(ClaudeHooksAction::Remove).unwrap();
    assert!(!agy_rem.installed && agy_rem.managed_count == 0);
    let agy_after = json_at(&agy_path);
    assert!(
        agy_after.get("agenthub").is_none()
            && agy_after["cargo-target-gc"]["enabled"] == true
            && agy_after["cargo-target-gc"]["Stop"][0]["decision"] == "stop"
            && agy_after["hooks"]["AfterAgent"][0]["hooks"][0]["name"] == "agenthub-third-party"
    );
}

#[test]
fn preserves_other_binary_agenthub_named_entries_and_cargo_target_gc_decision_stop_while_cleaning_legacy_residuals(
) {
    let f = Fixture::new("claude-hooks-strict");
    let agy_path = f.dir.join("hooks.json");

    // 1. Other binary's `agenthub-*` entry + 2. cargo-target-gc's decision:stop + 3. legacy format residual
    fs::write(
        &agy_path,
        serde_json::to_vec(&json!({
            "cargo-target-gc": {
                "enabled": true,
                "Stop": [{
                    "type": "command",
                    "command": "~/.codex/bin/cargo-target-gc",
                    "decision": "stop",
                    "timeout": 10
                }]
            },
            "hooks": {
                "Stop": [{
                    "matcher": "*",
                    "hooks": [
                        {
                            "name": "agenthub-other-binary",
                            "type": "command",
                            "command": "/usr/local/bin/other-tool",
                            "args": ["--flag"]
                        },
                        f.legacy(&f.config, ANTIGRAVITY_HANDLER)
                    ]
                }]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let status = f
        .run(&agy_path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Install)
        .unwrap();
    assert!(status.installed);
    assert_eq!(status.managed_count, 1);

    let after_install = json_at(&agy_path);
    // 1. Other binary's agenthub-* entry is preserved
    let stop_hooks = after_install["hooks"]["Stop"][0]["hooks"]
        .as_array()
        .unwrap();
    assert_eq!(stop_hooks.len(), 1);
    assert_eq!(stop_hooks[0]["name"], "agenthub-other-binary");
    assert_eq!(stop_hooks[0]["command"], "/usr/local/bin/other-tool");
    // 2. cargo-target-gc's decision:stop is preserved
    assert_eq!(
        after_install["cargo-target-gc"]["Stop"][0]["decision"],
        "stop"
    );
    // 3. Legacy format residual for our binary was removed, and top-level agenthub.Stop is installed
    assert_eq!(after_install["agenthub"]["enabled"], true);
    assert_eq!(
        after_install["agenthub"]["Stop"].as_array().unwrap().len(),
        1
    );

    // Also verify when only legacy format residuals exist under `hooks`, the entire `hooks` key is cleaned
    fs::write(
        &agy_path,
        serde_json::to_vec(&json!({
            "cargo-target-gc": {
                "enabled": true,
                "Stop": [{"type": "command", "command": "~/.codex/bin/cargo-target-gc", "decision": "stop"}]
            },
            "hooks": {
                "Stop": [{"matcher": "*", "hooks": [expected_for_handler(&f.binary, &f.config, ANTIGRAVITY_HANDLER)]}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let status2 = f
        .run(&agy_path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Install)
        .unwrap();
    assert!(status2.installed);
    let after_clean = json_at(&agy_path);
    assert!(after_clean.get("hooks").is_none());
    assert_eq!(
        after_clean["cargo-target-gc"]["Stop"][0]["decision"],
        "stop"
    );
}

#[cfg(unix)]
#[test]
fn shell_commands_keep_paths_with_spaces_and_quotes_as_single_words() {
    let binary = Path::new("/Users/example/Library/Application Support/it's/agenthub-webd");
    let config = Path::new("/Users/example/config $HOME `x`.toml");
    for handler in [HANDLER, GROK_HANDLER] {
        let command = expected_for_handler(binary, config, handler)["command"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            managed(&json!({"type": "command", "command": command}), binary),
            Some((config.display().to_string(), handler))
        );
        // The shell splits the command into the binary and its arguments.
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s\\n' {command}")])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "{}\n--config\n{}\n{handler}\n",
                binary.display(),
                config.display()
            )
        );
    }
    let antigravity =
        json!({"type": "command", "command": antigravity_command_string(binary, config)});
    assert_eq!(
        managed(&antigravity, binary),
        Some((config.display().to_string(), ANTIGRAVITY_HANDLER))
    );
}

#[test]
fn legacy_exec_entries_of_this_instance_migrate_once_and_others_stay() {
    let f = Fixture::new("claude-hooks-migrate");
    let path = f.dir.join("claude/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let user = json!({"type": "command", "command": "/usr/local/bin/orca-hook"});
    let legacy_groups = |config: &Path| {
        json!({
            "Stop": [{"matcher": "", "hooks": [user.clone()]}, {"matcher": "", "hooks": [f.legacy(config, HANDLER)]}],
            "Notification": [{"matcher": EVENTS[1].1, "hooks": [f.legacy(config, HANDLER)]}],
            "StopFailure": [{"matcher": "", "hooks": [f.legacy(config, HANDLER)]}]
        })
    };

    // Entries that run another config are not this instance's to rewrite.
    let other = f.dir.join("other.toml");
    fs::write(&path, json!({"hooks": legacy_groups(&other)}).to_string()).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(!f.repair(&path, HANDLER).unwrap());
    assert_eq!(fs::read(&path).unwrap(), before);

    fs::write(
        &path,
        json!({"hooks": legacy_groups(&f.config)}).to_string(),
    )
    .unwrap();
    let status = f.run(&path, HANDLER, ClaudeHooksAction::Status).unwrap();
    assert!(!status.installed && status.managed_count == 3);
    assert!(!installed(
        &ClaudePaths {
            config: path.parent().unwrap().into(),
            projects: f.dir.join("claude/projects"),
        },
        &f.binary,
        &f.config
    ));
    assert!(f.repair(&path, HANDLER).unwrap());
    let migrated = json_at(&path);
    assert_eq!(migrated["hooks"]["Stop"][0]["hooks"][0], user);
    for (event, matcher) in EVENTS {
        let groups = migrated["hooks"][event].as_array().unwrap();
        let group = groups.last().unwrap();
        assert_eq!(group["matcher"], matcher);
        assert_eq!(
            group["hooks"][0],
            expected_for_handler(&f.binary, &f.config, HANDLER)
        );
    }
    assert!(installed(
        &ClaudePaths {
            config: path.parent().unwrap().into(),
            projects: f.dir.join("claude/projects"),
        },
        &f.binary,
        &f.config
    ));
    assert!(
        !f.repair(&path, HANDLER).unwrap(),
        "current entries are kept"
    );
    // The same release for another instance is not installed for this one.
    let status = manage_file(
        &path,
        HANDLER,
        "Fixture",
        &f.binary,
        &other,
        ClaudeHooksRequest {
            action: ClaudeHooksAction::Status,
            confirmed: false,
        },
    )
    .unwrap();
    assert!(!status.installed && status.managed_count == 4);
}

#[test]
fn disable_all_hooks_reports_disabled_and_install_keeps_the_switch() {
    let f = Fixture::new("claude-hooks-disabled");
    let path = f.dir.join("settings.json");
    fs::write(&path, json!({"disableAllHooks": true}).to_string()).unwrap();
    let status = f.run(&path, HANDLER, ClaudeHooksAction::Install).unwrap();
    assert!(status.changed && !status.installed && status.disabled);
    let again = f.run(&path, HANDLER, ClaudeHooksAction::Install).unwrap();
    assert!(!again.changed && !again.installed && again.disabled);
    assert!(!f.repair(&path, HANDLER).unwrap());
    assert_eq!(json_at(&path)["disableAllHooks"], true);
    // Grok's own file has no such switch.
    let grok = f.dir.join("grok/hooks/agenthub.json");
    fs::create_dir_all(grok.parent().unwrap()).unwrap();
    fs::write(&grok, json!({"disableAllHooks": true}).to_string()).unwrap();
    let status = f
        .run(&grok, GROK_HANDLER, ClaudeHooksAction::Install)
        .unwrap();
    assert!(status.installed && !status.disabled);
}

#[test]
fn antigravity_group_of_the_same_name_is_never_overwritten_or_removed() {
    let f = Fixture::new("claude-hooks-agy-conflict");
    let path = f.dir.join("hooks.json");
    for group in [
        json!({"enabled": true, "Stop": [{"type": "command", "command": "/opt/example/notify"}]}),
        json!({"enabled": true, "Stop": [expected_for_antigravity(&f.binary, &f.config), {"type": "command", "command": "/opt/example/notify"}]}),
        json!({"enabled": true, "Stop": [expected_for_antigravity(&f.binary, &f.config)], "AfterAgent": []}),
        json!({"enabled": true}),
        json!({"enabled": true, "Stop": [{"type": "command", "command": format!(
            "{} --config {} --verbose {ANTIGRAVITY_HANDLER}",
            f.binary.display(),
            f.config.display()
        )}]}),
    ] {
        let content = json!({"agenthub": group}).to_string();
        fs::write(&path, &content).unwrap();
        let status = f
            .run(&path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Status)
            .unwrap();
        assert!(!status.installed && status.managed_count == 0, "{group}");
        assert_eq!(status.blocked_reason.as_deref(), Some(ANTIGRAVITY_CONFLICT));
        for action in [ClaudeHooksAction::Install, ClaudeHooksAction::Remove] {
            let error = f.run(&path, ANTIGRAVITY_HANDLER, action).unwrap_err();
            assert_eq!(error.to_string(), ANTIGRAVITY_CONFLICT, "{group}");
        }
        assert!(!f.repair(&path, ANTIGRAVITY_HANDLER).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
    }
    // A group that holds only AgentHub's entry of an older config is ours.
    let other = f.dir.join("other.toml");
    fs::write(
        &path,
        json!({"agenthub": {"enabled": true, "Stop": [expected_for_antigravity(&f.binary, &other)]}}).to_string(),
    )
    .unwrap();
    let status = f
        .run(&path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Status)
        .unwrap();
    assert!(!status.installed && status.managed_count == 1 && status.blocked_reason.is_none());
    assert!(!f.repair(&path, ANTIGRAVITY_HANDLER).unwrap());
    assert!(
        f.run(&path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Install)
            .unwrap()
            .installed
    );
}

#[cfg(unix)]
#[test]
fn another_account_blocks_changes_and_replacement_keeps_the_mode() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("claude-hooks-owner");
    let grok_root = f.dir.join("grok");
    fs::create_dir_all(&grok_root).unwrap();
    let path = grok_root.join("hooks/agenthub.json");

    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    FAKE_EUID.with(|uid| uid.set(Some(euid.wrapping_add(1))));
    let status = f
        .run(&path, GROK_HANDLER, ClaudeHooksAction::Status)
        .unwrap();
    let reason = status.blocked_reason.unwrap();
    assert!(reason.contains(&grok_root.display().to_string()) && reason.contains("服务账号"));
    assert!(f
        .run(&path, GROK_HANDLER, ClaudeHooksAction::Install)
        .is_err());
    FAKE_EUID.with(|uid| uid.set(None));
    assert!(!path.parent().unwrap().exists());

    // The missing `hooks` directory is created below the account's own root.
    assert!(
        f.run(&path, GROK_HANDLER, ClaudeHooksAction::Install)
            .unwrap()
            .installed
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(
        f.run(&path, GROK_HANDLER, ClaudeHooksAction::Remove)
            .unwrap()
            .changed
    );
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
}

#[test]
fn entries_with_extra_arguments_stay_and_block_changes() {
    let f = Fixture::new("claude-hooks-custom");
    let path = f.dir.join("settings.json");
    let (binary, config) = (quoted(&f.binary), quoted(&f.config));
    let shell = |command: String| json!({"type": "command", "command": command});
    for entry in [
        // An argument between the config and the handler.
        shell(format!("{binary} --config {config} --verbose {HANDLER}")),
        // A second config word.
        shell(format!("{binary} --config {config} {config} {HANDLER}")),
        // An expansion in place of the config path.
        shell(format!("{binary} --config $HOME/x.toml {HANDLER}")),
        // The shell form with exec arguments appended.
        json!({"type": "command", "command": command_line(&f.binary, &f.config, HANDLER), "args": ["--debug"]}),
        // The exec form with an extra argument.
        json!({"type": "command", "command": f.binary, "args": ["--config", f.config, "--verbose", HANDLER]}),
    ] {
        let content = json!({"hooks": {"Stop": [{"matcher": "", "hooks": [entry]}]}}).to_string();
        fs::write(&path, &content).unwrap();
        let status = f.run(&path, HANDLER, ClaudeHooksAction::Status).unwrap();
        assert_eq!(status.managed_count, 0, "{entry}");
        assert_eq!(
            status.blocked_reason.as_deref(),
            Some(UNRECOGNIZED),
            "{entry}"
        );
        for action in [ClaudeHooksAction::Install, ClaudeHooksAction::Remove] {
            let error = f.run(&path, HANDLER, action).unwrap_err();
            assert_eq!(error.to_string(), UNRECOGNIZED, "{entry}");
        }
        assert!(!f.repair(&path, HANDLER).unwrap(), "{entry}");
        assert_eq!(fs::read_to_string(&path).unwrap(), content, "{entry}");
    }
    // Entries of another instance of this program are still AgentHub's own:
    // a confirmed removal takes them out, as it always did.
    let other = f.dir.join("other.toml");
    fs::write(
        &path,
        json!({"hooks": {"Stop": [{"matcher": "", "hooks": [
            expected_for_handler(&f.binary, &other, HANDLER),
            {"type": "command", "command": "/usr/local/bin/orca-hook"}
        ]}]}})
        .to_string(),
    )
    .unwrap();
    let status = f.run(&path, HANDLER, ClaudeHooksAction::Status).unwrap();
    assert!(status.managed_count == 1 && status.blocked_reason.is_none());
    assert!(
        f.run(&path, HANDLER, ClaudeHooksAction::Remove)
            .unwrap()
            .changed
    );
    assert_eq!(
        json_at(&path)["hooks"]["Stop"][0]["hooks"],
        json!([{"type": "command", "command": "/usr/local/bin/orca-hook"}])
    );
}

#[test]
fn antigravity_repair_keeps_a_switched_off_group_and_install_switches_it_on() {
    let f = Fixture::new("claude-hooks-agy-off");
    let path = f.dir.join("hooks.json");
    let expected = expected_for_antigravity(&f.binary, &f.config);
    let current = json!({"agenthub": {"enabled": false, "Stop": [expected]}}).to_string();
    fs::write(&path, &current).unwrap();
    let status = f
        .run(&path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Status)
        .unwrap();
    assert!(!status.installed && status.managed_count == 1 && status.blocked_reason.is_none());
    assert!(!f.repair(&path, ANTIGRAVITY_HANDLER).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), current);

    // A stale entry of this instance is brought up to date and stays off.
    let mut stale = expected.clone();
    stale["timeout"] = json!(5);
    fs::write(
        &path,
        json!({"agenthub": {"enabled": false, "Stop": [stale]}}).to_string(),
    )
    .unwrap();
    assert!(f.repair(&path, ANTIGRAVITY_HANDLER).unwrap());
    assert_eq!(
        json_at(&path)["agenthub"],
        json!({"enabled": false, "Stop": [expected]})
    );
    assert!(
        !f.run(&path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Status)
            .unwrap()
            .installed
    );

    // Only a confirmed install switches the group on.
    let status = f
        .run(&path, ANTIGRAVITY_HANDLER, ClaudeHooksAction::Install)
        .unwrap();
    assert!(status.changed && status.installed);
    assert_eq!(json_at(&path)["agenthub"]["enabled"], true);
}

#[test]
fn repair_yields_when_the_file_changes_after_its_snapshot() {
    let f = Fixture::new("claude-hooks-repair-race");
    let path = f.dir.join("settings.json");
    fs::write(
        &path,
        json!({"hooks": {"Stop": [{"matcher": "", "hooks": [f.legacy(&f.config, HANDLER)]}]}})
            .to_string(),
    )
    .unwrap();
    // Another program takes the entries out after the repair read the file.
    let removed = json!({"hooks": {"Stop": [{"matcher": "", "hooks": [
        {"type": "command", "command": "/usr/local/bin/orca-hook"}
    ]}]}})
    .to_string();
    let written = removed.clone();
    SETTINGS_CHECKPOINT
        .with(|s| *s.borrow_mut() = Some(Box::new(move |p| fs::write(p, &written).unwrap())));
    let result = f.repair(&path, HANDLER);
    SETTINGS_CHECKPOINT.with(|s| *s.borrow_mut() = None);
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), removed);
    // The next repair finds nothing of this instance and writes nothing.
    assert!(!f.repair(&path, HANDLER).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), removed);
}

#[cfg(unix)]
#[test]
fn unreadable_settings_report_the_account_instead_of_an_io_error() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("claude-hooks-private");
    let root = f.dir.join("grok");
    let path = root.join("hooks/agenthub.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "{}").unwrap();
    let mode = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));

    // Another account's private directory: its owner is known from metadata.
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    mode(&root, 0o000).unwrap();
    FAKE_EUID.with(|uid| uid.set(Some(euid.wrapping_add(1))));
    let status = f.run(&path, GROK_HANDLER, ClaudeHooksAction::Status);
    let install = f.run(&path, GROK_HANDLER, ClaudeHooksAction::Install);
    let repair = f.repair(&path, GROK_HANDLER);
    FAKE_EUID.with(|uid| uid.set(None));
    mode(&root, 0o700).unwrap();
    // A file of the service's own account that it may not read.
    mode(&path, 0o000).unwrap();
    let own_status = f.run(&path, GROK_HANDLER, ClaudeHooksAction::Status);
    let own_install = f.run(&path, GROK_HANDLER, ClaudeHooksAction::Install);
    mode(&path, 0o600).unwrap();

    let reason = status.unwrap().blocked_reason.unwrap();
    assert!(reason.contains(&root.display().to_string()) && reason.contains("服务账号"));
    assert_eq!(install.unwrap_err().to_string(), reason);
    assert!(!matches!(repair, Ok(true)));
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
    if euid != 0 {
        let own = own_status.unwrap().blocked_reason.unwrap();
        assert!(own.contains(&path.display().to_string()) && own.contains("服务账号"));
        assert_eq!(own_install.unwrap_err().to_string(), own);
    }
}
