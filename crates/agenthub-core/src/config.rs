use crate::{
    crypto::SecretBox,
    platform::{PlatformKind, PlatformPaths},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    net::IpAddr,
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

mod runtime_cache;
pub use runtime_cache::{config_stamp, ConfigCache, ConfigFileStamp};

pub const DEFAULT_HOST_LABEL: &str = "AgentHub";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub codex: CodexConfig,
    #[serde(default)]
    pub probe: ProbeConfig,
    pub security: SecurityConfig,
    pub paths: PathConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexConfig {
    #[serde(default = "default_codex_home")]
    pub home: PathBuf,
    pub workspace: PathBuf,

    pub host_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_probe_poll_seconds")]
    pub poll_seconds: u64,
    #[serde(default = "default_probe_recent_limit")]
    pub recent_limit: usize,
    #[serde(default)]
    pub hooks: ProbeHooksConfig,
    #[serde(default)]
    pub notifications: ProbeNotificationsConfig,
    #[serde(default)]
    pub observability: ProbeObservabilityConfig,
    #[serde(default)]
    pub error_monitor: ProbeErrorMonitorConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeErrorMonitorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeHooksConfig {
    #[serde(default = "default_true")]
    pub manage_stop_hook: bool,
    /// Lets the Codex Stop hook drop the account marker from the thread it just finished.
    #[serde(default)]
    pub clear_account_scope: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeNotificationsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_bark_server_url")]
    pub server_url: String,
    #[serde(default)]
    pub sound: Option<String>,
    #[serde(default = "default_probe_notification_group")]
    pub group: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "default_true")]
    pub notify_completion: bool,
    #[serde(default = "default_true")]
    pub notify_reply_needed: bool,
    #[serde(default = "default_true")]
    pub notify_recoverable: bool,
    #[serde(default = "default_true")]
    pub notify_codex: bool,
    #[serde(default = "default_true")]
    pub notify_grok: bool,
    #[serde(default)]
    pub notify_grokbot: bool,
    #[serde(default)]
    pub notify_github_ci: bool,
    #[serde(default)]
    pub github_ci_repositories: Vec<String>,
    #[serde(default = "default_true")]
    pub github_ci_filter_bots: bool,
    #[serde(default = "default_true")]
    pub notify_grok_completion: bool,
    #[serde(default = "default_true")]
    pub notify_grok_failure: bool,
    #[serde(default = "default_true")]
    pub notify_grok_reply_needed: bool,
    #[serde(default = "default_true")]
    pub notify_claude: bool,
    #[serde(default = "default_true")]
    pub notify_claude_completion: bool,
    #[serde(default = "default_true")]
    pub notify_claude_failure: bool,
    #[serde(default = "default_true")]
    pub notify_claude_reply_needed: bool,
    #[serde(default)]
    pub notify_antigravity: bool,
    #[serde(default)]
    pub notify_antigravity_completion: bool,
    #[serde(default)]
    pub notify_antigravity_failure: bool,
    #[serde(default)]
    pub notify_antigravity_reply_needed: bool,
    #[serde(default)]
    pub notify_antigravity_authorization: bool,
    #[serde(default)]
    pub notify_dsh: bool,
    #[serde(default)]
    pub notify_dsh_completion: bool,
    #[serde(default)]
    pub notify_dsh_failure: bool,
    #[serde(default)]
    pub notify_dsh_reply_needed: bool,
    #[serde(default)]
    pub notify_dsh_authorization: bool,
    #[serde(default)]
    pub notify_pi: bool,
    #[serde(default)]
    pub notify_pi_completion: bool,
    #[serde(default)]
    pub notify_pi_failure: bool,
    #[serde(default)]
    pub notify_pi_reply_needed: bool,
    #[serde(default)]
    pub notify_pi_authorization: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeObservabilityConfig {
    #[serde(default = "default_event_retention_days")]
    pub event_retention_days: u32,
    #[serde(default = "default_hook_event_max_lines")]
    pub hook_event_max_lines: usize,
    #[serde(default = "default_hook_cooldown_max_lines")]
    pub hook_cooldown_max_lines: usize,
    #[serde(default = "default_log_max_bytes")]
    pub log_max_bytes: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeConfigFilePatch {
    pub codex: Option<CodexProbeConfigPatch>,
    pub probe: Option<ProbeSettingsPatch>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexProbeConfigPatch {
    #[serde(default, deserialize_with = "deserialize_optional_string_field")]
    pub home: Option<Option<String>>,
    pub workspace: Option<String>,
    pub host_label: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeSettingsPatch {
    pub enabled: Option<bool>,
    pub poll_seconds: Option<u64>,
    pub recent_limit: Option<usize>,
    pub hooks: Option<ProbeHooksConfigPatch>,
    pub notifications: Option<ProbeNotificationsConfigPatch>,
    pub observability: Option<ProbeObservabilityConfigPatch>,
    pub error_monitor: Option<ProbeErrorMonitorConfigPatch>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeErrorMonitorConfigPatch {
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeHooksConfigPatch {
    pub manage_stop_hook: Option<bool>,
    pub clear_account_scope: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeNotificationsConfigPatch {
    pub enabled: Option<bool>,
    pub server_url: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::config::deserialize_optional_string_field",
        skip_serializing_if = "Option::is_none"
    )]
    pub sound: Option<Option<String>>,
    pub group: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::config::deserialize_optional_string_field",
        skip_serializing_if = "Option::is_none"
    )]
    pub url: Option<Option<String>>,
    pub notify_completion: Option<bool>,
    pub notify_reply_needed: Option<bool>,
    pub notify_recoverable: Option<bool>,
    pub notify_codex: Option<bool>,
    pub notify_grok: Option<bool>,
    pub notify_grokbot: Option<bool>,
    pub notify_github_ci: Option<bool>,
    pub github_ci_repositories: Option<Vec<String>>,
    pub github_ci_filter_bots: Option<bool>,
    pub notify_grok_completion: Option<bool>,
    pub notify_grok_failure: Option<bool>,
    pub notify_grok_reply_needed: Option<bool>,
    pub notify_claude: Option<bool>,
    pub notify_claude_completion: Option<bool>,
    pub notify_claude_failure: Option<bool>,
    pub notify_claude_reply_needed: Option<bool>,
    pub notify_antigravity: Option<bool>,
    pub notify_antigravity_completion: Option<bool>,
    pub notify_antigravity_failure: Option<bool>,
    pub notify_antigravity_reply_needed: Option<bool>,
    pub notify_antigravity_authorization: Option<bool>,
    pub notify_dsh: Option<bool>,
    pub notify_dsh_completion: Option<bool>,
    pub notify_dsh_failure: Option<bool>,
    pub notify_dsh_reply_needed: Option<bool>,
    pub notify_dsh_authorization: Option<bool>,
    pub notify_pi: Option<bool>,
    pub notify_pi_completion: Option<bool>,
    pub notify_pi_failure: Option<bool>,
    pub notify_pi_reply_needed: Option<bool>,
    pub notify_pi_authorization: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeObservabilityConfigPatch {
    pub event_retention_days: Option<u32>,
    pub hook_event_max_lines: Option<usize>,
    pub hook_cooldown_max_lines: Option<usize>,
    pub log_max_bytes: Option<usize>,
}

fn default_codex_home() -> PathBuf {
    PathBuf::from("auto")
}

fn default_true() -> bool {
    true
}

fn default_probe_poll_seconds() -> u64 {
    15
}

fn default_probe_recent_limit() -> usize {
    50
}

fn default_bark_server_url() -> String {
    "https://api.day.app".to_string()
}

fn default_probe_notification_group() -> String {
    "AgentHub".to_string()
}

fn default_hook_event_max_lines() -> usize {
    500
}

fn default_hook_cooldown_max_lines() -> usize {
    1_000
}

fn default_log_max_bytes() -> usize {
    5 * 1024 * 1024
}

fn default_event_retention_days() -> u32 {
    2
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            poll_seconds: default_probe_poll_seconds(),
            recent_limit: default_probe_recent_limit(),
            hooks: ProbeHooksConfig::default(),
            notifications: ProbeNotificationsConfig::default(),
            observability: ProbeObservabilityConfig::default(),
            error_monitor: ProbeErrorMonitorConfig::default(),
        }
    }
}

impl Default for ProbeHooksConfig {
    fn default() -> Self {
        Self {
            manage_stop_hook: true,
            clear_account_scope: false,
        }
    }
}

impl Default for ProbeNotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            server_url: default_bark_server_url(),
            sound: None,
            group: default_probe_notification_group(),
            url: None,
            notify_completion: true,
            notify_reply_needed: true,
            notify_recoverable: true,
            notify_codex: true,
            notify_grok: true,
            notify_grokbot: false,
            notify_github_ci: false,
            github_ci_repositories: Vec::new(),
            github_ci_filter_bots: true,
            notify_grok_completion: true,
            notify_grok_failure: true,
            notify_grok_reply_needed: true,
            notify_claude: true,
            notify_claude_completion: true,
            notify_claude_failure: true,
            notify_claude_reply_needed: true,
            notify_antigravity: false,
            notify_antigravity_completion: false,
            notify_antigravity_failure: false,
            notify_antigravity_reply_needed: false,
            notify_antigravity_authorization: false,
            notify_dsh: false,
            notify_dsh_completion: false,
            notify_dsh_failure: false,
            notify_dsh_reply_needed: false,
            notify_dsh_authorization: false,
            notify_pi: false,
            notify_pi_completion: false,
            notify_pi_failure: false,
            notify_pi_reply_needed: false,
            notify_pi_authorization: false,
        }
    }
}

impl Default for ProbeObservabilityConfig {
    fn default() -> Self {
        Self {
            event_retention_days: default_event_retention_days(),
            hook_event_max_lines: default_hook_event_max_lines(),
            hook_cooldown_max_lines: default_hook_cooldown_max_lines(),
            log_max_bytes: default_log_max_bytes(),
        }
    }
}

impl Default for ProbeErrorMonitorConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SecurityConfig {
    #[serde(default)]
    pub secret_key: String,
}

impl Drop for SecurityConfig {
    fn drop(&mut self) {
        self.secret_key.zeroize();
    }
}

impl std::fmt::Debug for SecurityConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecurityConfig").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathConfig {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,

    pub log_dir: PathBuf,
}

impl Config {
    pub fn current_defaults() -> Result<Self> {
        match PlatformKind::current() {
            PlatformKind::Linux => Ok(Self::linux_defaults()),
            PlatformKind::Macos => Ok(Self::for_platform_kind_with_home(
                PlatformKind::Macos,
                crate::platform::current_home()?,
            )),
        }
    }

    pub fn linux_defaults() -> Self {
        Self::with_paths(
            PlatformPaths::linux_server(),
            PathBuf::from("/home/ubuntu/codex-workspace"),
        )
    }

    pub fn for_platform_kind_with_home(kind: PlatformKind, home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        match kind {
            PlatformKind::Linux => Self::linux_defaults(),
            PlatformKind::Macos => {
                Self::with_paths(PlatformPaths::macos(&home), home.join("agenthub-workspace"))
            }
        }
    }

    fn with_paths(platform: PlatformPaths, workspace: PathBuf) -> Self {
        Self {
            codex: CodexConfig {
                home: default_codex_home(),
                workspace,

                host_label: DEFAULT_HOST_LABEL.to_string(),
            },
            probe: ProbeConfig::default(),
            security: SecurityConfig {
                secret_key: String::new(),
            },
            paths: PathConfig {
                data_dir: platform.data_dir.clone(),
                db_path: platform.data_dir.join("agenthub.sqlite"),

                log_dir: platform.log_dir.clone(),
            },
        }
    }
}

impl Config {
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string(self).context("serialize config to TOML")
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            let mut config = Self::current_defaults()?;
            config.load_sibling_env(path)?;
            config.normalize()?;
            return Ok(config);
        }
        let text = Zeroizing::new(
            fs::read_to_string(path).with_context(|| format!("read config {}", path.display()))?,
        );
        Self::from_text(&text, path)
    }

    fn from_text(text: &str, path: &Path) -> Result<Self> {
        let mut config: Self =
            toml::from_str(text).with_context(|| format!("parse config {}", path.display()))?;
        config.load_sibling_env(path)?;
        config.normalize()?;
        Ok(config)
    }

    pub(crate) fn save_probe_patch_with_before(
        path: &Path,
        patch: &ProbeConfigFilePatch,
    ) -> Result<(Self, Self)> {
        let text = Zeroizing::new(fs::read_to_string(path)?);
        let before = Self::from_text(&text, path)?;
        let updated = Zeroizing::new(patch_probe_config_toml(&text, patch)?);
        let config = if updated == text {
            before.clone()
        } else {
            Self::from_text(&updated, path)?
        };
        if updated != text {
            write_config_atomic(path, &updated)?;
        }
        Ok((before, config))
    }

    /// The App and its monitor share the existing sibling env file. Server
    /// deployments continue to require their explicitly provisioned key.
    pub fn load_runtime(path: impl AsRef<Path>) -> Result<Self> {
        let config = Self::load(path.as_ref())?;
        #[cfg(target_os = "macos")]
        {
            let mut config = config;
            config.ensure_runtime_key(path.as_ref())?;
            Ok(config)
        }
        #[cfg(not(target_os = "macos"))]
        Ok(config)
    }

    #[cfg(any(target_os = "macos", test))]
    fn ensure_runtime_key(&mut self, path: &Path) -> Result<()> {
        if !self.security.secret_key.trim().is_empty() {
            self.secret_box()?;
            return Ok(());
        }
        let parent = path.parent().context("运行配置缺少目录")?;
        fs::create_dir_all(parent)?;
        let env_path = parent.join("env");
        let original = match fs::read_to_string(&env_path) {
            Ok(text) => Some(Zeroizing::new(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let mut key = Zeroizing::new(SecretBox::random_key_material());
        let mut updated = Zeroizing::new(
            original
                .as_deref()
                .map(String::as_str)
                .unwrap_or("")
                .lines()
                .filter(|line| {
                    line.split_once('=')
                        .is_none_or(|(name, _)| name.trim() != "AGENTHUB_SECRET_KEY")
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
        updated.reserve(key.len() + "AGENTHUB_SECRET_KEY=\n\n".len());
        if !updated.is_empty() {
            updated.push('\n');
        }
        updated.push_str("AGENTHUB_SECRET_KEY=");
        updated.push_str(&key);
        updated.push('\n');
        write_runtime_env(&env_path, &updated)?;
        self.security.secret_key.zeroize();
        self.security.secret_key = std::mem::take(&mut *key);
        Ok(())
    }

    pub fn write_default(path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create config dir {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(&Self::current_defaults()?)
            .context("serialize default config")?;
        fs::write(path, text).with_context(|| format!("write config {}", path.display()))
    }

    pub fn write_runtime_if_missing(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        if path.is_file() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        let serialized = Zeroizing::new(toml::to_string_pretty(self)?);
        file.write_all(serialized.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    pub fn normalize(&mut self) -> Result<()> {
        if let Some(value) = env::var("AGENTHUB_SECRET_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
        {
            self.security.secret_key.zeroize();
            self.security.secret_key = value;
        }
        if self.codex.host_label.trim().is_empty() {
            self.codex.host_label = DEFAULT_HOST_LABEL.to_string();
        }
        self.probe.normalize();
        Ok(())
    }

    pub fn secret_box(&self) -> Result<SecretBox> {
        let value = self.security.secret_key.trim();
        if value.is_empty() {
            anyhow::bail!("AGENTHUB_SECRET_KEY is required");
        }
        SecretBox::from_key_material(value)
    }

    fn load_sibling_env(&mut self, config_path: &Path) -> Result<()> {
        if !self.security.secret_key.trim().is_empty() {
            return Ok(());
        }
        let Some(parent) = config_path.parent() else {
            return Ok(());
        };
        let env_path = parent.join("env");
        if !env_path.exists() {
            return Ok(());
        }
        let text = Zeroizing::new(
            fs::read_to_string(&env_path)
                .with_context(|| format!("read env {}", env_path.display()))?,
        );
        if let Some(value) = env_file_value(&text, "AGENTHUB_SECRET_KEY") {
            self.security.secret_key.zeroize();
            self.security.secret_key = value;
        }
        Ok(())
    }
}

impl ProbeConfig {
    pub fn monitor_enabled(&self) -> bool {
        self.enabled
            && (self.error_monitor.enabled
                || self.notifications.enabled
                || self.notifications.notify_github_ci)
    }

    pub fn normalize(&mut self) {
        self.poll_seconds = self.poll_seconds.clamp(5, 3_600);
        self.recent_limit = self.recent_limit.clamp(1, 500);
        // Preserve invalid destinations so send-time validation fails closed. Replacing
        // one with the default service could disclose a key belonging to another server.
        let group = self.notifications.group.trim();
        if group.is_empty() {
            self.notifications.group = default_probe_notification_group();
        }
        self.notifications.github_ci_repositories = normalize_github_ci_repositories(
            std::mem::take(&mut self.notifications.github_ci_repositories),
        );
        self.observability.event_retention_days =
            self.observability.event_retention_days.clamp(1, 3_650);
        self.observability.hook_event_max_lines =
            self.observability.hook_event_max_lines.clamp(10, 10_000);
        self.observability.hook_cooldown_max_lines =
            self.observability.hook_cooldown_max_lines.clamp(10, 10_000);
        self.observability.log_max_bytes = self.observability.log_max_bytes.clamp(4_096, 8_388_608);
    }
}

pub(crate) fn normalize_github_ci_repositories(items: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty()
            && !normalized
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            normalized.push(trimmed.to_string());
        }
    }
    normalized
}

fn env_file_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (line_key, value) = line.split_once('=')?;
        if line_key.trim() != key {
            return None;
        }
        Some(
            value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string(),
        )
    })
}

pub fn valid_probe_notification_server_url(value: &str) -> bool {
    use url::Host;

    // Reject parser repairs (backslashes, control characters and numeric-IP aliases)
    // before checking the canonical URL. No DNS resolution is performed here.
    let value = value.trim();
    if value
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
    {
        return false;
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "https" | "http") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains(['@', '%']) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host() else {
        return false;
    };
    let raw_host = if authority.starts_with('[') {
        let Some(end) = authority.find(']') else {
            return false;
        };
        &authority[1..end]
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let ip = match host {
        Host::Ipv4(ip) => Some(IpAddr::V4(ip)),
        Host::Ipv6(ip) => Some(IpAddr::V6(ip)),
        Host::Domain(_) => None,
    };
    if let Some(ip) = ip {
        // WHATWG accepts 127.1, octal, hexadecimal and integer IPv4 forms. Only
        // literal, unambiguous IP spellings are valid notification destinations.
        if raw_host.parse::<IpAddr>().ok() != Some(ip) {
            return false;
        }
        let ip = match ip {
            IpAddr::V6(ip) => ip
                .to_ipv4_mapped()
                .map(IpAddr::V4)
                .unwrap_or(IpAddr::V6(ip)),
            ip => ip,
        };
        if scheme == "http" {
            return ip.is_loopback();
        }
        return match ip {
            IpAddr::V4(ip) => {
                !(ip.is_loopback() || ip.is_unspecified() || ip.is_private() || ip.is_link_local())
            }
            IpAddr::V6(ip) => {
                !(ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.is_unique_local()
                    || ip.is_unicast_link_local())
            }
        };
    }
    let Host::Domain(host) = host else {
        return false;
    };
    let host = host.trim_end_matches('.');
    if scheme == "http" {
        return host == "localhost";
    }
    !host.is_empty() && host != "localhost" && !host.ends_with(".localhost")
}

pub(crate) fn deserialize_optional_string_field<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

fn non_auto_string(value: Option<&str>) -> Option<&str> {
    value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto")).then_some(value)
    })
}

pub fn patch_probe_config_toml(text: &str, patch: &ProbeConfigFilePatch) -> Result<String> {
    let mut editor = TomlPatchEditor::new(text)?;
    if let Some(codex) = patch.codex.as_ref() {
        if let Some(home) = codex.home.as_ref() {
            match non_auto_string(home.as_deref()) {
                Some(value) => editor.set_string("codex", "home", Some(value))?,
                None => editor.remove_key("codex", "home")?,
            }
        }
        editor.set_string("codex", "workspace", codex.workspace.as_deref())?;
        editor.set_string("codex", "host_label", codex.host_label.as_deref())?;
    }
    if let Some(probe) = patch.probe.as_ref() {
        editor.set_bool("probe", "enabled", probe.enabled)?;
        editor.set_u64("probe", "poll_seconds", probe.poll_seconds)?;
        editor.set_usize("probe", "recent_limit", probe.recent_limit)?;
        if let Some(hooks) = probe.hooks.as_ref() {
            editor.set_bool("probe.hooks", "manage_stop_hook", hooks.manage_stop_hook)?;
            editor.set_bool(
                "probe.hooks",
                "clear_account_scope",
                hooks.clear_account_scope,
            )?;
        }
        if let Some(error_monitor) = probe.error_monitor.as_ref() {
            editor.set_bool("probe.error_monitor", "enabled", error_monitor.enabled)?;
        }
        if let Some(notifications) = probe.notifications.as_ref() {
            editor.set_bool(
                "probe.notifications",
                "notify_codex",
                notifications.notify_codex,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_grok",
                notifications.notify_grok,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_grokbot",
                notifications.notify_grokbot,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_github_ci",
                notifications.notify_github_ci,
            )?;
            editor.set_string_array(
                "probe.notifications",
                "github_ci_repositories",
                notifications.github_ci_repositories.as_deref(),
            )?;
            editor.set_bool(
                "probe.notifications",
                "github_ci_filter_bots",
                notifications.github_ci_filter_bots,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_grok_completion",
                notifications.notify_grok_completion,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_grok_failure",
                notifications.notify_grok_failure,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_grok_reply_needed",
                notifications.notify_grok_reply_needed,
            )?;

            editor.set_bool(
                "probe.notifications",
                "notify_claude",
                notifications.notify_claude,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_claude_completion",
                notifications.notify_claude_completion,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_claude_failure",
                notifications.notify_claude_failure,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_claude_reply_needed",
                notifications.notify_claude_reply_needed,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_antigravity",
                notifications.notify_antigravity,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_antigravity_completion",
                notifications.notify_antigravity_completion,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_antigravity_failure",
                notifications.notify_antigravity_failure,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_antigravity_reply_needed",
                notifications.notify_antigravity_reply_needed,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_antigravity_authorization",
                notifications.notify_antigravity_authorization,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_dsh",
                notifications.notify_dsh,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_dsh_completion",
                notifications.notify_dsh_completion,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_dsh_failure",
                notifications.notify_dsh_failure,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_dsh_reply_needed",
                notifications.notify_dsh_reply_needed,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_dsh_authorization",
                notifications.notify_dsh_authorization,
            )?;
            editor.set_bool("probe.notifications", "notify_pi", notifications.notify_pi)?;
            editor.set_bool(
                "probe.notifications",
                "notify_pi_completion",
                notifications.notify_pi_completion,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_pi_failure",
                notifications.notify_pi_failure,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_pi_reply_needed",
                notifications.notify_pi_reply_needed,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_pi_authorization",
                notifications.notify_pi_authorization,
            )?;
            editor.set_bool("probe.notifications", "enabled", notifications.enabled)?;
            editor.set_string(
                "probe.notifications",
                "server_url",
                notifications.server_url.as_deref(),
            )?;
            if let Some(value) = notifications.sound.as_ref() {
                if let Some(value) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                    editor.set_string("probe.notifications", "sound", Some(value))?;
                } else {
                    editor.remove_key("probe.notifications", "sound")?;
                }
            }
            editor.set_string(
                "probe.notifications",
                "group",
                notifications.group.as_deref(),
            )?;
            if let Some(value) = notifications.url.as_ref() {
                if let Some(value) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                    editor.set_string("probe.notifications", "url", Some(value))?;
                } else {
                    editor.remove_key("probe.notifications", "url")?;
                }
            }
            editor.set_bool(
                "probe.notifications",
                "notify_completion",
                notifications.notify_completion,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_reply_needed",
                notifications.notify_reply_needed,
            )?;
            editor.set_bool(
                "probe.notifications",
                "notify_recoverable",
                notifications.notify_recoverable,
            )?;
        }
        if let Some(observability) = probe.observability.as_ref() {
            editor.set_u32(
                "probe.observability",
                "event_retention_days",
                observability.event_retention_days,
            )?;
            editor.set_usize(
                "probe.observability",
                "hook_event_max_lines",
                observability.hook_event_max_lines,
            )?;
            editor.set_usize(
                "probe.observability",
                "hook_cooldown_max_lines",
                observability.hook_cooldown_max_lines,
            )?;
            editor.set_usize(
                "probe.observability",
                "log_max_bytes",
                observability.log_max_bytes,
            )?;
        }
    }
    Ok(editor.finish())
}

/// Replace the actual configuration file without exposing a truncated TOML document.
pub fn write_config_atomic(path: &Path, updated: &str) -> Result<()> {
    let permissions = fs::metadata(path)?.permissions();
    write_atomic(path, updated.as_bytes(), Some(permissions))
}

/// Atomically replace a file while preserving existing permissions if present.
pub fn write_bytes_atomic_preserving_permissions(path: &Path, bytes: &[u8]) -> Result<()> {
    let permissions = fs::metadata(path).ok().map(|meta| meta.permissions());
    write_atomic(path, bytes, permissions)
}

/// Atomically replace a file with explicit `0600` permissions.
pub fn write_bytes_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        Some(fs::Permissions::from_mode(0o600))
    };
    #[cfg(not(unix))]
    let permissions = None;
    write_atomic(path, bytes, permissions)
}

#[cfg(any(target_os = "macos", test))]
fn write_runtime_env(path: &Path, updated: &str) -> Result<()> {
    write_atomic(path, updated.as_bytes(), None)
}

fn write_atomic(path: &Path, updated: &[u8], permissions: Option<fs::Permissions>) -> Result<()> {
    use std::io::Write;
    crate::session_delete::atomic_replace_file(
        path,
        "agenthub-cfg",
        None,
        permissions,
        |file| {
            file.write_all(updated)?;
            Ok(())
        },
        || Ok(()),
    )
}

struct TomlPatchEditor {
    document: toml_edit::DocumentMut,
}

impl TomlPatchEditor {
    fn new(text: &str) -> Result<Self> {
        Ok(Self {
            document: text.parse()?,
        })
    }

    fn finish(self) -> String {
        self.document.to_string()
    }

    fn table(
        &mut self,
        section: &str,
        create: bool,
    ) -> Result<Option<&mut dyn toml_edit::TableLike>> {
        let mut item = self.document.as_item_mut();
        let mut parts = section.split('.').peekable();
        while let Some(part) = parts.next() {
            let table = item.as_table_like_mut().context("配置项不是 TOML 表")?;
            if !table.contains_key(part) {
                if !create {
                    return Ok(None);
                }
                let mut child = toml_edit::Table::new();
                child.set_implicit(parts.peek().is_some());
                table.insert(part, toml_edit::Item::Table(child));
            }
            item = table.get_mut(part).expect("existing table entry");
        }
        Ok(Some(
            item.as_table_like_mut().context("配置项不是 TOML 表")?,
        ))
    }

    fn set_value(
        &mut self,
        section: &str,
        key: &str,
        value: Option<toml_edit::Value>,
    ) -> Result<()> {
        let Some(mut value) = value else {
            return Ok(());
        };
        let table = self.table(section, true)?.expect("created table");
        if let Some(old) = table.get(key).and_then(toml_edit::Item::as_value) {
            let same = match (old, &value) {
                (toml_edit::Value::String(a), toml_edit::Value::String(b)) => {
                    a.value() == b.value()
                }
                (toml_edit::Value::Boolean(a), toml_edit::Value::Boolean(b)) => {
                    a.value() == b.value()
                }
                (toml_edit::Value::Integer(a), toml_edit::Value::Integer(b)) => {
                    a.value() == b.value()
                }
                (toml_edit::Value::Array(a), toml_edit::Value::Array(b)) => {
                    a.len() == b.len()
                        && a.iter()
                            .zip(b.iter())
                            .all(|(a, b)| a.as_str().is_some() && a.as_str() == b.as_str())
                }
                _ => false,
            };
            if same {
                return Ok(());
            }
            *value.decor_mut() = old.decor().clone();
        }
        // Updating the existing Item preserves the original key spelling and decoration.
        if let Some(item) = table.get_mut(key) {
            *item = toml_edit::Item::Value(value);
        } else {
            table.insert(key, toml_edit::Item::Value(value));
        }
        Ok(())
    }
    fn set_string(&mut self, section: &str, key: &str, value: Option<&str>) -> Result<()> {
        self.set_value(section, key, value.map(toml_edit::Value::from))
    }
    fn set_string_array(
        &mut self,
        section: &str,
        key: &str,
        value: Option<&[String]>,
    ) -> Result<()> {
        self.set_value(
            section,
            key,
            value.map(|items| toml_edit::Value::Array(items.iter().map(String::as_str).collect())),
        )
    }
    fn set_bool(&mut self, section: &str, key: &str, value: Option<bool>) -> Result<()> {
        self.set_value(section, key, value.map(toml_edit::Value::from))
    }
    fn set_u32(&mut self, section: &str, key: &str, value: Option<u32>) -> Result<()> {
        self.set_value(
            section,
            key,
            value.map(|value| toml_edit::Value::from(i64::from(value))),
        )
    }
    fn set_u64(&mut self, section: &str, key: &str, value: Option<u64>) -> Result<()> {
        self.set_value(
            section,
            key,
            value
                .map(i64::try_from)
                .transpose()?
                .map(toml_edit::Value::from),
        )
    }
    fn set_usize(&mut self, section: &str, key: &str, value: Option<usize>) -> Result<()> {
        self.set_value(
            section,
            key,
            value
                .map(i64::try_from)
                .transpose()?
                .map(toml_edit::Value::from),
        )
    }
    fn remove_key(&mut self, section: &str, key: &str) -> Result<()> {
        if let Some(table) = self.table(section, false)? {
            table.remove(key);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, ProbeConfigFilePatch, ProbeSettingsPatch};
    use crate::platform::PlatformKind;
    use std::{fs, time::SystemTime};

    #[test]
    fn empty_runtime_key_is_replaced_without_duplicate_env_entries() {
        let root =
            std::env::temp_dir().join(format!("agenthub-empty-key-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let path = root.join("config.toml");
        fs::write(
            root.join("env"),
            "# fixture\nAGENTHUB_SECRET_KEY=\nUNCHANGED=fixture\n",
        )
        .unwrap();
        let mut config = Config::for_platform_kind_with_home(PlatformKind::Macos, &root);
        config.ensure_runtime_key(&path).unwrap();
        let text = fs::read_to_string(root.join("env")).unwrap();
        assert_eq!(text.matches("AGENTHUB_SECRET_KEY=").count(), 1);
        assert!(text.contains("UNCHANGED=fixture"));
        assert!(config.secret_box().is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_key_initialization_preserves_valid_keys_and_reports_read_errors() {
        use crate::{crypto::SecretBox, db::PanelDb};
        let root =
            std::env::temp_dir().join(format!("agenthub-runtime-key-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let mut keys = Vec::new();
        for index in 0..2 {
            let home = root.join(index.to_string());
            let mut config = Config::for_platform_kind_with_home(PlatformKind::Macos, &home);
            let path = home.join("config.toml");
            config.ensure_runtime_key(&path).unwrap();
            config.secret_box().unwrap();
            keys.push(config.security.secret_key.clone());
            config.write_runtime_if_missing(&path).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            let env = home.join("env");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(&env).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            fs::write(
                &path,
                toml::to_string(&Config::for_platform_kind_with_home(
                    PlatformKind::Macos,
                    &home,
                ))
                .unwrap(),
            )
            .unwrap();
            let loaded = Config::load(&path).unwrap();
            assert_eq!(loaded.security.secret_key, config.security.secret_key);
            let env_bytes = fs::read(&env).unwrap();
            config.ensure_runtime_key(&path).unwrap();
            assert_eq!(fs::read(&env).unwrap(), env_bytes);
            let db =
                PanelDb::open_with_secret_box(&config.paths.db_path, config.secret_box().unwrap())
                    .unwrap();
            db.set_secret_setting_bytes("probe_bark_device_key", b"fixture-device")
                .unwrap();
            drop(db);
            let wrong = SecretBox::from_key_material(&SecretBox::random_key_material()).unwrap();
            assert!(PanelDb::open_with_secret_box(&config.paths.db_path, wrong)
                .unwrap()
                .get_secret_setting_bytes("probe_bark_device_key")
                .is_err());
            fs::remove_file(&env).unwrap();
            config.security.secret_key.clear();
            config.ensure_runtime_key(&path).unwrap();
            assert!(env.exists());
            config.security.secret_key = keys[index].clone();
            let db =
                PanelDb::open_with_secret_box(&config.paths.db_path, config.secret_box().unwrap())
                    .unwrap();
            assert_eq!(
                db.get_secret_setting_bytes("probe_bark_device_key")
                    .unwrap()
                    .unwrap(),
                b"fixture-device"
            );
            config.security.secret_key = "invalid-fixture".into();
            assert!(config.ensure_runtime_key(&path).is_err());
            fs::write(&path, "invalid = [").unwrap();
            assert!(Config::load_runtime(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "invalid = [");
        }
        assert_ne!(keys[0], keys[1]);
        assert!(SecretBox::from_key_material(&keys[0]).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_config_includes_builtin_probe_settings() {
        let config = Config::current_defaults().unwrap();

        assert!(config.probe.enabled);
        assert_eq!(config.probe.poll_seconds, 15);
        assert_eq!(config.probe.recent_limit, 50);
        assert!(config.probe.hooks.manage_stop_hook);
        assert!(!config.probe.hooks.clear_account_scope);
        assert!(!config.probe.notifications.enabled);
        assert_eq!(config.probe.notifications.server_url, "https://api.day.app");
        assert!(config.probe.notifications.notify_reply_needed);
        assert!(config.probe.notifications.notify_recoverable);
    }

    #[test]
    fn default_config_matches_mac_app_probe_runtime_defaults() {
        let config = Config::current_defaults().unwrap();

        assert_eq!(config.probe.observability.hook_event_max_lines, 500);
        assert_eq!(config.probe.observability.hook_cooldown_max_lines, 1_000);
        assert_eq!(config.probe.observability.log_max_bytes, 5 * 1024 * 1024);
    }

    #[test]
    fn probe_notification_server_url_requires_https_except_loopback_http() {
        let mut config = Config::current_defaults().unwrap();
        config.probe.notifications.server_url = "http://example.com".to_string();
        config.normalize().unwrap();

        assert_eq!(config.probe.notifications.server_url, "http://example.com");

        config.probe.notifications.server_url = "http://127.0.0.1:8080".to_string();
        config.normalize().unwrap();
        assert_eq!(
            config.probe.notifications.server_url,
            "http://127.0.0.1:8080"
        );

        config.probe.notifications.server_url = "https://bark.example.com".to_string();
        config.normalize().unwrap();
        assert_eq!(
            config.probe.notifications.server_url,
            "https://bark.example.com"
        );
    }

    #[test]
    fn probe_config_patch_preserves_unknown_sections_and_comments() {
        let input = r#"# hand kept
[server]
listen = "127.0.0.1:15742"

[custom]
keep = "yes"

[codex]
home = "/root/.codex"
host_label = "old-host"

[probe]
enabled = true
poll_seconds = 15

[probe.hooks]
manage_stop_hook = true

[probe.notifications]
enabled = false
group = "old"
"#;
        let patch = ProbeConfigFilePatch {
            codex: Some(super::CodexProbeConfigPatch {
                home: Some(Some("/srv/codex".into())),
                host_label: Some("192.0.2.10".into()),
                ..Default::default()
            }),
            probe: Some(ProbeSettingsPatch {
                enabled: Some(false),
                poll_seconds: Some(30),
                recent_limit: Some(80),
                notifications: Some(super::ProbeNotificationsConfigPatch {
                    enabled: Some(true),
                    group: Some("AgentHub".into()),
                    notify_completion: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        };

        let output = super::patch_probe_config_toml(input, &patch).unwrap();

        assert!(output.contains("# hand kept"));
        assert!(output.contains("[custom]\nkeep = \"yes\""));
        assert!(output.contains("home = \"/srv/codex\""));
        assert!(output.contains("host_label = \"192.0.2.10\""));
        assert!(output.contains("[probe]\nenabled = false\npoll_seconds = 30"));
        assert!(output.contains("recent_limit = 80"));
        assert!(output.contains("[probe.notifications]"));
        assert!(output.contains("enabled = true"));
        assert!(output.contains("group = \"AgentHub\""));
    }

    #[test]
    fn account_scope_switch_is_opt_in_and_patched_beside_the_stop_hook_flag() {
        let hooks = |text: &str| -> super::ProbeHooksConfig {
            toml::from_str::<toml::Value>(text).unwrap()["probe"]["hooks"]
                .clone()
                .try_into()
                .unwrap()
        };
        let input = "[probe.hooks]\nmanage_stop_hook = true # keep\n";
        assert!(!hooks(input).clear_account_scope);
        let patch = ProbeConfigFilePatch {
            probe: Some(ProbeSettingsPatch {
                hooks: Some(super::ProbeHooksConfigPatch {
                    clear_account_scope: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let output = super::patch_probe_config_toml(input, &patch).unwrap();
        assert!(output.contains("manage_stop_hook = true # keep"));
        assert_eq!(
            hooks(&output),
            super::ProbeHooksConfig {
                manage_stop_hook: true,
                clear_account_scope: true,
            }
        );
    }

    #[test]
    fn probe_patch_recognizes_commented_and_quoted_table_boundaries() {
        for input in [
            "[probe] # target\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[\"probe\"] # target\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[ probe ]\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[probe]\n\"enabled\" = true # keep\n[probe.notifications]\nenabled = true\n",
            "[custom]\nnote = \"\"\"\n[probe]\nenabled = true\n\"\"\"\n[probe]\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[probe]\npoll_seconds = 15\n[probe.notifications] # next table\nenabled = true\n",
            "[probe] # target\npoll_seconds = 15\n[\"custom#table\"] # next table\nenabled = true\n",
            "[probe]\npoll_seconds = 15\n['custom#table'] # next table\nenabled = true\n",
            "[probe] # target\n[\"custom\\\"#table\"] # next table\nenabled = true\n",
            "[probe]\n[[\"custom#array\"]] # next table\nenabled = true\n",
        ] {
            let output = super::patch_probe_config_toml(input, &ProbeConfigFilePatch {
                probe: Some(ProbeSettingsPatch { enabled: Some(false), ..Default::default() }),
                ..Default::default()
            }).unwrap();
            let actual: toml::Value = toml::from_str(&output).unwrap();
            let mut expected: toml::Value = toml::from_str(input).unwrap();
            expected["probe"].as_table_mut().unwrap().insert("enabled".into(), toml::Value::Boolean(false));
            assert_eq!(actual, expected, "{input}");
            for line in input.lines().filter(|line| line.trim_start().starts_with('[') && line.contains('#')) {
                assert!(output.contains(line), "commented headers are preserved");
            }
        }
    }

    #[test]
    fn config_accepts_missing_codex_home_as_auto() {
        let input = r#"
[server]
listen = "127.0.0.1:15742"
trust_forwarded_headers = true

[codex]
workspace = "/home/ubuntu/codex-workspace"
host_label = "192.0.2.10"

[security]
secret_key = "test-secret"
cookie_secure = true
session_ttl_seconds = 31536000
login_rate_limit_per_minute = 8

[paths]
data_dir = "/var/lib/agenthub-webd"
db_path = "/var/lib/agenthub-webd/agenthub.sqlite"
webui_dir = "/usr/share/agenthub-webd/webui"
log_dir = "/var/log/agenthub-webd"

"#;
        let config: Config = toml::from_str(input).unwrap();

        assert_eq!(config.codex.home.to_string_lossy(), "auto");
    }

    #[test]
    fn probe_config_patch_removes_codex_home_for_auto_discovery() {
        let input = r#"
[codex]
home = "/root/.codex"
workspace = "/home/ubuntu/codex-workspace"
"#;
        let patch: ProbeConfigFilePatch =
            serde_json::from_str(r#"{"codex":{"home":null}}"#).unwrap();
        let output = super::patch_probe_config_toml(input, &patch).unwrap();

        assert!(!output.contains("home = "));
        assert!(output.contains("workspace = \"/home/ubuntu/codex-workspace\""));
    }

    #[test]
    fn load_reads_secret_key_from_sibling_env_file() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agenthub-config-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");
        let env_path = dir.join("env");
        let mut config = Config::current_defaults().unwrap();
        config.security.secret_key.clear();
        fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
        fs::write(
            &env_path,
            "AGENTHUB_SECRET_KEY=7q9DCmCPyxnTrH3FhrV1sUJol1yqPgscQsBnR-mXA2E\n",
        )
        .unwrap();

        let loaded = Config::load(&config_path).unwrap();

        assert_eq!(
            loaded.security.secret_key,
            "7q9DCmCPyxnTrH3FhrV1sUJol1yqPgscQsBnR-mXA2E"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_config_uses_api_auth_and_neutral_host() {
        let config = Config::current_defaults().unwrap();

        assert_eq!(config.codex.host_label, "AgentHub");
        let serialized = toml::to_string(&config).unwrap();
        for retired in [
            "cookie_secure",
            "session_ttl_seconds",
            "turnstile",
            "webui_dir",
            "public_base_url",
            "trust_forwarded_headers",
        ] {
            assert!(!serialized.contains(retired), "retired field {retired}");
        }
    }
}

#[cfg(all(test, unix))]
mod atomic_write_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn saved_patch_changes_only_the_requested_commented_table() {
        let root = std::env::temp_dir().join(format!(
            "agenthub-commented-config-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&root).unwrap();
        let target = root.join("config.toml");
        let config = Config::for_platform_kind_with_home(PlatformKind::Macos, &root);
        let mut base = toml::Value::try_from(&config).unwrap();
        base.as_table_mut().unwrap().remove("probe");
        let key = SecretBox::random_key_material();
        write_runtime_env(&root.join("env"), &format!("AGENTHUB_SECRET_KEY={key}\n")).unwrap();
        for probe in [
            "[probe] # target\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[\"probe\"] # target\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[ probe ]\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[probe]\n\"enabled\" = true # keep\n[probe.notifications]\nenabled = true\n",
            "[custom]\nnote = \"\"\"\n[probe]\nenabled = true\n\"\"\"\n[probe]\nenabled = true\n[probe.notifications]\nenabled = true\n",
            "[probe]\n[probe.notifications] # next table\nenabled = true\n",
        ] {
            let original = format!(
                "{}\n{probe}\n[\"custom#table\"] # kept\nenabled = true\n",
                toml::to_string(&base).unwrap()
            );
            fs::write(&target, &original).unwrap();
            let (_, saved) = Config::save_probe_patch_with_before(
                &target,
                &ProbeConfigFilePatch {
                    probe: Some(ProbeSettingsPatch {
                        enabled: Some(false),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(!saved.probe.enabled);
            assert!(saved.probe.notifications.enabled);
            let text = fs::read_to_string(&target).unwrap();
            let actual: toml::Value = toml::from_str(&text).unwrap();
            let mut expected: toml::Value = toml::from_str(&original).unwrap();
            expected["probe"]
                .as_table_mut()
                .unwrap()
                .insert("enabled".into(), toml::Value::Boolean(false));
            assert_eq!(actual, expected);
            assert!(text.contains("[\"custom#table\"] # kept\nenabled = true"));
            if probe.contains("# keep") { assert!(text.contains("\"enabled\" = false # keep")); }
            if probe.contains("note =") { assert!(text.contains("note = \"\"\"\n[probe]\nenabled = true\n\"\"\"")); }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_patch_loads_env_and_normalizes_before_replacing_config() {
        let root =
            std::env::temp_dir().join(format!("agenthub-config-save-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let target = root.join("config.toml");
        let config = Config::for_platform_kind_with_home(PlatformKind::Macos, &root);
        fs::write(&target, toml::to_string(&config).unwrap()).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let key = SecretBox::random_key_material();
        write_runtime_env(&root.join("env"), &format!("AGENTHUB_SECRET_KEY={key}\n")).unwrap();
        let (_, saved) = Config::save_probe_patch_with_before(
            &target,
            &ProbeConfigFilePatch {
                probe: Some(ProbeSettingsPatch {
                    enabled: Some(true),
                    poll_seconds: Some(1),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(saved.probe.enabled);
        assert_eq!(saved.probe.poll_seconds, 5);
        assert_eq!(saved.security.secret_key, key);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::metadata(root.join("env")).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let before = fs::metadata(&target).unwrap();
        Config::save_probe_patch_with_before(
            &target,
            &ProbeConfigFilePatch {
                probe: Some(ProbeSettingsPatch {
                    enabled: Some(true),
                    poll_seconds: Some(1),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let after = fs::metadata(&target).unwrap();
        assert_eq!(
            before.ino(),
            after.ino(),
            "identical patch does not replace the file"
        );
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        assert_eq!(Config::load(&target).unwrap().probe, saved.probe);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replaces_complete_content_preserving_permissions() {
        let root = std::env::temp_dir().join(format!("agenthub-config-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let target = root.join("config.toml");
        fs::write(&target, "enabled = false\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        write_config_atomic(&target, "enabled = true\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "enabled = true\n");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert!(write_config_atomic(&root.join("missing.toml"), "unused").is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}

impl ProbeConfig {
    pub fn codex_questions_enabled(&self) -> bool {
        self.enabled
            && self.notifications.enabled
            && self.notifications.notify_codex
            && self.notifications.notify_reply_needed
    }
}
