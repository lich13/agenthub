use agenthub_core::services::system::HostSurface;
use agenthub_core::{
    config::{
        Config, ProbeNotificationsConfigPatch, ProbeObservabilityConfigPatch, ProbeSettingsPatch,
    },
    platform::PlatformPaths,
    services::{
        settings::{
            build_settings_view, normalize_probe_settings_patch, plan_probe_settings_save,
            ProbeNotificationsSavePatch, ProbeSecretState, ProbeSettingsSavePatch,
            ProbeSettingsSaveRequest, PROBE_BARK_DEVICE_KEY_SETTING,
        },
        system::{require_capability, system_capabilities_for_surface, Capability},
        use_cases::AgentHubUseCases,
    },
};

#[test]
fn linux_capabilities_expose_api_and_maintenance_features() {
    let capabilities = system_capabilities_for_surface(HostSurface::LinuxServerApi);

    assert!(capabilities.threads);
    assert!(capabilities.jobs);
    assert!(capabilities.probe);
    assert!(capabilities.settings);
    assert!(capabilities.job_history);
    assert!(capabilities.app_updater);
    assert!(capabilities.thread_cleanup);
    assert!(capabilities.thread_archive_actions);
    assert!(capabilities.systemd);
    assert!(capabilities.antigravity_notifications);
    assert!(!capabilities.dsh_notifications);
    assert!(capabilities.pi_notifications);
    assert!(capabilities.linux_update_job);
    assert!(capabilities.prune_backups);
}

#[test]
fn macos_capabilities_keep_shared_core_but_disable_linux_maintenance_features() {
    let capabilities = system_capabilities_for_surface(HostSurface::DesktopEmbedded);

    assert!(capabilities.threads);
    assert!(capabilities.jobs);
    assert!(capabilities.probe);
    assert!(capabilities.settings);
    assert!(capabilities.job_history);
    assert!(capabilities.app_updater);
    assert!(capabilities.thread_cleanup);
    assert!(capabilities.thread_archive_actions);
    assert!(!capabilities.systemd);
    assert!(capabilities.antigravity_notifications);
    assert!(capabilities.dsh_notifications);
    assert!(capabilities.pi_notifications);
    assert!(!capabilities.linux_update_job);
    assert!(!capabilities.prune_backups);
}

#[test]
fn macos_linux_maintenance_capabilities_are_rejected_by_gate_and_matrix() {
    let platform = PlatformPaths::macos("/fixture/home");
    let capabilities =
        system_capabilities_for_surface(HostSurface::default_for_platform(&platform));

    for capability in [
        Capability::Systemd,
        Capability::LinuxUpdateJob,
        Capability::PruneBackups,
    ] {
        assert!(
            require_capability(&platform, capability).is_err(),
            "{capability:?} must stay unavailable on macOS"
        );
    }
    assert!(!capabilities.systemd);
    assert!(!capabilities.linux_update_job);
    assert!(!capabilities.prune_backups);
}

#[test]
fn settings_view_reports_secret_state_without_returning_secret() {
    let mut config = Config::linux_defaults();
    config.probe.notifications.enabled = true;
    config.probe.notifications.server_url = "https://bark.example.com".to_string();

    let view = build_settings_view(&config, ProbeSecretState::Configured);
    let serialized = serde_json::to_string(&view).unwrap();

    assert_eq!(
        view.probe.notifications.server_url,
        "https://bark.example.com"
    );
    assert!(view.notifications.device_key_configured);
    assert!(!serialized.contains("bark-key-123"));
    assert!(!serialized.contains("device_key\":\""));
}

#[test]
fn probe_settings_get_facade_is_shared_and_redacts_bark_secret() {
    let mut config = Config::linux_defaults();
    config.probe.notifications.enabled = true;
    config.probe.notifications.server_url = "https://bark.example.com".to_string();

    let linux = PlatformPaths::linux_server();
    let plan = AgentHubUseCases::with_config(&config, &linux)
        .settings()
        .expect("Linux should expose shared Probe settings")
        .probe_settings_view(ProbeSecretState::Configured)
        .expect("Linux Probe settings view should build");
    let serialized = serde_json::to_string(&plan).unwrap();

    assert!(plan.notifications.device_key_configured);
    assert!(!serialized.contains("secret-bark-key"));
    assert!(!serialized.contains("device_key\":\""));

    let macos = PlatformPaths::macos("/fixture/home");
    assert!(AgentHubUseCases::with_config(&config, &macos)
        .settings()
        .and_then(|s| s.probe_settings_view(ProbeSecretState::Missing))
        .is_ok());
}

#[test]
fn probe_settings_patch_validation_rejects_bad_url_and_clamps_numeric_ranges() {
    let invalid_url = ProbeSettingsPatch {
        notifications: Some(ProbeNotificationsConfigPatch {
            server_url: Some("http://example.com".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(normalize_probe_settings_patch(invalid_url)
        .unwrap_err()
        .to_string()
        .contains("server_url"));

    let patch = ProbeSettingsPatch {
        poll_seconds: Some(1),
        recent_limit: Some(5_000),
        notifications: Some(ProbeNotificationsConfigPatch {
            server_url: Some("  http://127.0.0.1:8080  ".to_string()),
            group: Some("   ".to_string()),
            ..Default::default()
        }),
        observability: Some(ProbeObservabilityConfigPatch {
            event_retention_days: Some(0),
        }),
        ..Default::default()
    };

    let normalized = normalize_probe_settings_patch(patch).unwrap();
    assert_eq!(normalized.poll_seconds, Some(5));
    assert_eq!(normalized.recent_limit, Some(500));
    let notifications = normalized.notifications.unwrap();
    assert_eq!(
        notifications.server_url.as_deref(),
        Some("http://127.0.0.1:8080")
    );
    assert_eq!(notifications.group.as_deref(), Some("AgentHub"));
    assert_eq!(
        normalized.observability.unwrap().event_retention_days,
        Some(1)
    );

    let other_end = normalize_probe_settings_patch(ProbeSettingsPatch {
        poll_seconds: Some(3_601),
        recent_limit: Some(0),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(other_end.poll_seconds, Some(3_600));
    assert_eq!(other_end.recent_limit, Some(1));
}

#[test]
fn probe_settings_save_plan_exposes_redacted_bark_secret_write_contract() {
    let plan = plan_probe_settings_save(ProbeSettingsSaveRequest {
        probe: Some(ProbeSettingsSavePatch {
            notifications: Some(ProbeNotificationsSavePatch {
                device_key: Some("  secret-bark-key  ".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("shared Probe settings save");

    let write = plan.secret_write.as_ref().expect("bark secret write");
    assert_eq!(write.setting_key, PROBE_BARK_DEVICE_KEY_SETTING);
    assert_eq!(write.secret_value, "secret-bark-key");

    let serialized = serde_json::to_string(&plan).unwrap();
    assert!(serialized.contains(PROBE_BARK_DEVICE_KEY_SETTING));
    assert!(!serialized.contains("secret-bark-key"));
}

#[test]
fn local_notification_switches_default_off_and_round_trip_through_settings_and_toml() {
    use agenthub_core::config::{patch_probe_config_toml, ProbeConfigFilePatch};
    let config = Config::current_defaults().unwrap();
    let defaults = serde_json::to_value(&config.probe.notifications).unwrap();
    let fields = [
        "notify_antigravity",
        "notify_antigravity_completion",
        "notify_antigravity_failure",
        "notify_antigravity_reply_needed",
        "notify_antigravity_authorization",
        "notify_dsh",
        "notify_dsh_completion",
        "notify_dsh_failure",
        "notify_dsh_reply_needed",
        "notify_dsh_authorization",
        "notify_pi",
        "notify_pi_completion",
        "notify_pi_failure",
        "notify_pi_reply_needed",
        "notify_pi_authorization",
    ];
    let mut values = serde_json::Map::new();
    for field in fields {
        assert_eq!(defaults[field], false);
        values.insert(field.into(), serde_json::Value::Bool(true));
    }
    let patch: ProbeNotificationsConfigPatch = serde_json::from_value(values.into()).unwrap();
    let file_patch = ProbeConfigFilePatch {
        probe: Some(ProbeSettingsPatch {
            notifications: Some(patch),
            ..Default::default()
        }),
        ..Default::default()
    };
    let updated = patch_probe_config_toml(&toml::to_string(&config).unwrap(), &file_patch).unwrap();
    let reloaded: Config = toml::from_str(&updated).unwrap();
    let view = build_settings_view(&reloaded, ProbeSecretState::Configured);
    let value = serde_json::to_value(view.notifications).unwrap();
    for field in fields {
        assert_eq!(value[field], true);
    }
}
