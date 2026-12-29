use agenthub_core::{
    jobs::ProcessCommand,
    platform::PlatformPaths,
    services::updates::{
        macos_updater_job_spec, macos_updater_no_update_output,
        macos_updater_update_available_output, plan_update_action, update_status,
        update_status_with_recent_check_job, UpdateAction, UpdateExecutionMethod, UpdateState,
        MACOS_UPDATER_CHECKING_OUTPUT,
    },
    update::JobFailureCategory,
};

#[test]
fn linux_update_status_uses_fixed_panel_job_executor() {
    let platform = PlatformPaths::linux_server();

    let status = update_status(&platform, Some("v999.0.0"), None);

    assert_eq!(status.current_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(status.latest_version.as_deref(), Some("v999.0.0"));
    assert_eq!(status.update_available, Some(true));
    assert_eq!(status.channel, "stable");
    assert_eq!(status.method, UpdateExecutionMethod::LinuxSystemdJob);
    assert_eq!(status.state, UpdateState::Idle);
    assert_eq!(status.failure_category, None);
    assert!(status
        .recommended_action
        .contains("Linux server update job"));
}

#[test]
fn update_status_does_not_downgrade_or_reinstall_same_version() {
    let platform = PlatformPaths::macos("/fixture/home");

    let older = update_status(&platform, Some("v0.1.105"), None);
    let same = update_status(&platform, Some(env!("CARGO_PKG_VERSION")), None);

    assert_eq!(older.update_available, Some(false));
    assert_eq!(same.update_available, Some(false));
    assert!(older.recommended_action.contains("app updater"));
}

#[test]
fn macos_update_status_uses_app_updater_without_linux_leakage() {
    let home = temp_dir("agenthub-updates-macos-status");
    std::fs::create_dir_all(&home).unwrap();

    let platform = PlatformPaths::macos(&home);

    let status = update_status(&platform, Some("v0.1.103"), Some("network timeout"));
    let serialized = serde_json::to_string(&status).unwrap();

    assert_eq!(status.method, UpdateExecutionMethod::MacosAppUpdater);
    assert_eq!(status.state, UpdateState::Failed);
    assert_eq!(
        status.failure_category,
        Some(JobFailureCategory::NetworkTlsEof)
    );
    assert!(status.recommended_action.contains("app updater"));
    assert!(!serialized.contains("systemctl"));
    assert!(!serialized.contains("nginx"));
    assert!(!serialized.contains("/opt/agenthub"));
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn linux_update_jobs_run_fixed_programs_one_at_a_time() {
    let platform = PlatformPaths::linux_server();
    let job = |action| {
        let plan = plan_update_action(&platform, action).unwrap();
        assert!(plan.macos_job.is_none());
        let job = plan.linux_job.unwrap();
        assert_eq!(job.exclusive_group, "agenthub-webd-update");
        job
    };

    let precheck = job(UpdateAction::Check);
    assert_eq!(precheck.kind, "agenthub_update_check");
    assert_eq!(precheck.title, "AgentHub update precheck");
    assert_eq!(
        precheck.process,
        ProcessCommand::new("/usr/local/bin/agenthub-webd-update", ["--precheck"])
    );

    let install = job(UpdateAction::Install);
    assert_eq!(install.kind, "agenthub_update_install");
    assert_eq!(
        install.process,
        ProcessCommand::new(
            "/usr/local/bin/agenthub-webd-update",
            ["--repo", "lich13/agenthub", "--version", "latest"]
        )
    );

    let prune = job(UpdateAction::Prune);
    assert_eq!(prune.kind, "agenthub_update_prune");
    assert_eq!(prune.process.program, std::path::PathBuf::from("python3"));
    assert_eq!(prune.process.args.len(), 2);
    assert_eq!(prune.process.args[0], "-c");
    let script = prune.process.args[1].to_string_lossy();
    assert!(script.contains("/var/lib/agenthub-webd/backups/release-updates"));
    assert!(script.contains("backups[:-3]"));
}

#[test]
fn macos_updater_job_specs_and_output_markers_are_core_contracts() {
    let check = macos_updater_job_spec(UpdateAction::Check).unwrap();
    assert_eq!(check.kind, "agenthub_update_check");
    assert_eq!(check.title, "AgentHub app update check");
    assert_eq!(check.initial_output, MACOS_UPDATER_CHECKING_OUTPUT);

    let install = macos_updater_job_spec(UpdateAction::Install).unwrap();
    assert_eq!(install.kind, "agenthub_update_install");
    assert_eq!(install.title, "AgentHub app update install");
    assert_eq!(install.initial_output, MACOS_UPDATER_CHECKING_OUTPUT);

    assert_eq!(
        macos_updater_update_available_output("999.0.0"),
        "signed app update available 999.0.0\n"
    );
    assert_eq!(
        macos_updater_no_update_output(),
        "no signed app update available\n"
    );

    let prune = macos_updater_job_spec(UpdateAction::Prune)
        .unwrap_err()
        .to_string();
    assert!(prune.contains("native updater does not support backup prune"));
}

#[test]
fn recent_macos_updater_check_job_derives_status_in_core() {
    let platform = PlatformPaths::macos("/fixture/home");
    let available_job = job_record(
        "succeeded",
        &format!(
            "{}{}",
            MACOS_UPDATER_CHECKING_OUTPUT,
            macos_updater_update_available_output("999.0.0")
        ),
    );

    let available =
        update_status_with_recent_check_job(&platform, None, None, Some(&available_job));
    assert_eq!(available.latest_version.as_deref(), Some("999.0.0"));
    assert_eq!(available.update_available, Some(true));
    assert_eq!(available.state, UpdateState::Ready);

    let no_update_job = job_record(
        "succeeded",
        &format!(
            "{}{}",
            MACOS_UPDATER_CHECKING_OUTPUT,
            macos_updater_no_update_output()
        ),
    );
    let no_update =
        update_status_with_recent_check_job(&platform, None, None, Some(&no_update_job));
    assert_eq!(
        no_update.latest_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(no_update.update_available, Some(false));
    assert_eq!(no_update.state, UpdateState::Idle);

    let running_job = job_record("running", MACOS_UPDATER_CHECKING_OUTPUT);
    let running = update_status_with_recent_check_job(&platform, None, None, Some(&running_job));
    assert_eq!(running.state, UpdateState::Checking);

    let failed_job = job_record("failed", "error: network timeout\n");
    let failed = update_status_with_recent_check_job(&platform, None, None, Some(&failed_job));
    assert_eq!(failed.state, UpdateState::Failed);
}

#[test]
fn explicit_update_status_inputs_take_precedence_over_recent_check_job() {
    let platform = PlatformPaths::macos("/fixture/home");
    let job = job_record(
        "succeeded",
        &format!(
            "{}{}",
            MACOS_UPDATER_CHECKING_OUTPUT,
            macos_updater_update_available_output("999.0.0")
        ),
    );

    let status = update_status_with_recent_check_job(&platform, Some("0.1.0"), None, Some(&job));

    assert_eq!(status.latest_version.as_deref(), Some("0.1.0"));
    assert_ne!(status.latest_version.as_deref(), Some("999.0.0"));
}

fn job_record(status: &str, output: &str) -> agenthub_core::db::JobRecord {
    agenthub_core::db::JobRecord {
        id: "job-a".to_string(),
        kind: "agenthub_update_check".to_string(),
        status: status.to_string(),
        title: "AgentHub app update check".to_string(),
        started_at: 10,
        finished_at: None,
        exit_code: None,
        output: output.to_string(),
        error: None,
    }
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let unique = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    std::env::temp_dir().join(format!("{label}-{unique}"))
}
