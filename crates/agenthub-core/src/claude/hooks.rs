//! Managed hook entries in the settings of Claude Code, Grok Build, and
//! Antigravity. The desktop and the Linux service manage them alike. Only a
//! confirmed request, or the startup repair of this instance's own stale
//! entries, writes a settings file; every other entry and setting is kept.
use super::*;
use crate::shell::{shell_quote, QuoteStyle};
use serde_json::json;
use std::io::Write;
use std::sync::Mutex;

static SETTINGS: Mutex<()> = Mutex::new(());
pub const HANDLER: &str = "claude-hook";
pub const GROK_HANDLER: &str = "grok-hook";
pub const ANTIGRAVITY_HANDLER: &str = "antigravity-hook";
const HANDLERS: [&str; 3] = [HANDLER, GROK_HANDLER, ANTIGRAVITY_HANDLER];
/// Claude Code's events; Grok Build takes the first three.
const EVENTS: [(&str, &str); 4] = [
    ("Stop", ""),
    (
        "Notification",
        "permission_prompt|elicitation_dialog|elicitation_url_dialog|agent_needs_input|idle_prompt",
    ),
    ("StopFailure", ""),
    // Observed only: the hook reports the plan or question and never decides.
    ("PermissionRequest", "ExitPlanMode|AskUserQuestion"),
];
const ANTIGRAVITY_CONFLICT: &str =
    "Antigravity 设置中已有名为 agenthub 的 Hook 分组，无法确认由 AgentHub 管理，未作修改";
const UNRECOGNIZED: &str =
    "设置中有运行 AgentHub 通知程序但参数无法识别的 Hook 条目，无法确认由 AgentHub 管理，未作修改";

fn events(handler: &str) -> &'static [(&'static str, &'static str)] {
    if handler == GROK_HANDLER {
        &EVENTS[..3]
    } else {
        &EVENTS
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum HookProvider {
    #[default]
    Claude,
    Grok,
    Antigravity,
}

impl HookProvider {
    pub fn handler(self) -> &'static str {
        match self {
            Self::Claude => HANDLER,
            Self::Grok => GROK_HANDLER,
            Self::Antigravity => ANTIGRAVITY_HANDLER,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Grok => "Grok",
            Self::Antigravity => "Antigravity",
        }
    }

    pub fn default_settings_path(self) -> Result<PathBuf> {
        Ok(match self {
            Self::Claude => ClaudePaths::default_for_user()?
                .config
                .join("settings.json"),
            Self::Grok => crate::grok::GrokPaths::default_for_user()?
                .home
                .join("hooks/agenthub.json"),
            Self::Antigravity => crate::platform::current_home()?.join(".gemini/config/hooks.json"),
        })
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ClaudeHooksAction {
    Status,
    Install,
    Remove,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, remote = "Self")]
pub struct ClaudeHooksRequest {
    pub action: ClaudeHooksAction,
    #[serde(default)]
    pub confirmed: bool,
}

/// Arguments of `claude.hooksStatus`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, remote = "Self")]
pub struct ProviderHooksStatusRequest {
    pub provider: HookProvider,
}

/// Arguments of `claude.hooks`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, remote = "Self")]
pub struct ProviderHooksRequest {
    pub provider: HookProvider,
    pub request: ClaudeHooksRequest,
}

/// The derived struct deserializers also take a positional array; these
/// arguments are named fields of a JSON object only, outside and in
/// `request`.
macro_rules! object_only {
    ($($request:ident),*) => {$(
        impl<'de> Deserialize<'de> for $request {
            fn deserialize<D: serde::Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                use serde::de::Error;
                let value = Value::deserialize(deserializer)?;
                if !value.is_object() {
                    return Err(D::Error::custom(concat!(
                        stringify!($request),
                        " must be a JSON object"
                    )));
                }
                Self::deserialize(value).map_err(D::Error::custom)
            }
        }

        impl Serialize for $request {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                Self::serialize(self, serializer)
            }
        }
    )*};
}
object_only!(
    ClaudeHooksRequest,
    ProviderHooksStatusRequest,
    ProviderHooksRequest
);

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeHooksStatus {
    /// The entries are this release's, run this instance's binary with its
    /// config, and are not disabled.
    pub installed: bool,
    pub managed_count: usize,
    pub changed: bool,
    #[serde(default)]
    pub config_path: String,
    /// Claude Code's `disableAllHooks` turns every hook off.
    #[serde(default)]
    pub disabled: bool,
    /// Why this service may not change the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
}

fn quoted(path: &Path) -> String {
    shell_quote(&path.display().to_string(), QuoteStyle::Always)
}

/// The shell command Claude Code and Grok Build run. Grok reads only
/// `command`, so the arguments cannot live in `args`.
fn command_line(binary: &Path, config: &Path, handler: &str) -> String {
    format!("{} --config {} {handler}", quoted(binary), quoted(config))
}

/// The value of one shell word as `shell_quote` writes it: safe characters
/// and single-quoted runs, with `\'` for a quote. A space, an expansion, or
/// any other escape is not such a word.
fn unquote(word: &str) -> Option<String> {
    let mut value = String::new();
    let mut chars = word.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    quoted => value.push(quoted),
                }
            },
            '\\' if chars.next()? == '\'' => value.push('\''),
            safe if safe.is_ascii_alphanumeric() || matches!(safe, '/' | '.' | '_' | '-' | ':') => {
                value.push(safe)
            }
            _ => return None,
        }
    }
    Some(value)
}

/// The config path and handler of an entry AgentHub writes or once wrote:
/// `binary --config <one path> <handler>`, as a shell string (single-quoted
/// for Claude and Grok, quoted only where needed for Antigravity), or as the
/// exec form, `command` plus `args`, of older releases, which Grok does not
/// run. Anything else, such as an extra argument, is not AgentHub's.
fn managed(value: &Value, binary: &Path) -> Option<(String, &'static str)> {
    if value["type"] != "command" {
        return None;
    }
    let command = value["command"].as_str()?;
    if let Some(args) = value.get("args") {
        let args = args.as_array()?;
        let [flag, config, handler] = args.as_slice() else {
            return None;
        };
        let handler = HANDLERS.into_iter().find(|name| handler == name)?;
        return (Some(command) == binary.to_str() && flag == "--config")
            .then(|| config.as_str())
            .flatten()
            .map(|config| (config.to_owned(), handler));
    }
    let binary = binary.display().to_string();
    [
        (QuoteStyle::Always, &HANDLERS[..]),
        (QuoteStyle::Minimal, &[ANTIGRAVITY_HANDLER][..]),
    ]
    .into_iter()
    .find_map(|(style, handlers)| {
        let rest = command.strip_prefix(&format!("{} --config ", shell_quote(&binary, style)))?;
        handlers.iter().find_map(|handler| {
            let word = rest.strip_suffix(&format!(" {handler}"))?;
            let config = unquote(word).filter(|config| !config.is_empty())?;
            (shell_quote(&config, style) == word).then_some((config, *handler))
        })
    })
}

/// An entry that runs `binary` with one of AgentHub's handlers in a form
/// AgentHub never wrote, such as with an argument of its own: it is left
/// alone and reported, not taken for AgentHub's.
fn unrecognized(value: &Value, binary: &Path) -> bool {
    let Some(command) = value["command"].as_str() else {
        return false;
    };
    let path = binary.display().to_string();
    let runs_binary = Some(command) == binary.to_str()
        || [QuoteStyle::Always, QuoteStyle::Minimal]
            .into_iter()
            .any(|style| command.starts_with(&format!("{} ", shell_quote(&path, style))));
    let names_handler = HANDLERS.into_iter().any(|handler| {
        command.ends_with(&format!(" {handler}"))
            || value["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == handler))
    });
    value["type"] == "command" && runs_binary && names_handler && managed(value, binary).is_none()
}

/// Whether a managed entry runs with `config`.
fn points_to(value: &Value, binary: &Path, config: &Path) -> bool {
    managed(value, binary).is_some_and(|(path, _)| config.to_str() == Some(path.as_str()))
}

fn expected_for_handler(binary: &Path, config: &Path, handler: &str) -> Value {
    let command = command_line(binary, config, handler);
    if handler == GROK_HANDLER {
        json!({"type": "command", "command": command})
    } else {
        json!({"type": "command", "command": command, "async": true})
    }
}

fn expected_group_for_handler(binary: &Path, config: &Path, handler: &str, matcher: &str) -> Value {
    let hook = expected_for_handler(binary, config, handler);
    if handler == GROK_HANDLER && matcher.is_empty() {
        json!({"hooks": [hook]})
    } else {
        json!({"matcher": matcher, "hooks": [hook]})
    }
}

fn group_matcher_matches(group: &Value, handler: &str, expected_matcher: &str) -> bool {
    if handler == GROK_HANDLER && expected_matcher.is_empty() {
        group.get("matcher").is_none()
    } else {
        group["matcher"].as_str() == Some(expected_matcher)
    }
}

fn antigravity_command_string(binary: &Path, config: &Path) -> String {
    format!(
        "{} --config {} {}",
        shell_quote(&binary.display().to_string(), QuoteStyle::Minimal),
        shell_quote(&config.display().to_string(), QuoteStyle::Minimal),
        ANTIGRAVITY_HANDLER
    )
}

fn expected_for_antigravity(binary: &Path, config: &Path) -> Value {
    json!({
        "type": "command",
        "command": antigravity_command_string(binary, config),
        "timeout": 10
    })
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(metadata) => {
            ensure!(
                metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.len() <= 2 * 1024 * 1024,
                "Claude 设置文件无法安全核验"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(metadata.nlink() == 1, "Claude 设置文件存在硬链接");
            }
            Ok(Some(fs::read(path)?))
        }
    }
}

fn checked(bytes: Option<&[u8]>) -> Result<Value> {
    let root: Value = bytes
        .map(serde_json::from_slice)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    ensure!(root.is_object(), "Claude 设置必须为 JSON 对象，未作修改");
    if let Some(hooks) = root.get("hooks") {
        let hooks = hooks
            .as_object()
            .context("Claude hooks 格式错误，未作修改")?;
        for groups in hooks.values() {
            for group in groups
                .as_array()
                .context("Claude hook 分组格式错误，未作修改")?
            {
                ensure!(
                    group.is_object()
                        && group["hooks"]
                            .as_array()
                            .is_some_and(|hs| hs.iter().all(Value::is_object)),
                    "Claude hook 条目格式错误，未作修改"
                );
            }
        }
    }
    if let Some(agenthub) = root.get("agenthub") {
        let obj = agenthub
            .as_object()
            .context("Antigravity agenthub hook 配置格式错误，未作修改")?;
        if let Some(stop) = obj.get("Stop") {
            ensure!(
                stop.as_array()
                    .is_some_and(|items| items.iter().all(Value::is_object)),
                "Antigravity Stop hook 条目格式错误，未作修改"
            );
        }
    }
    Ok(root)
}

/// The entries under `hooks`, and for Grok also under the top-level event
/// keys an older release wrote by mistake.
fn hook_entries<'a>(root: &'a Value, handler: &'a str) -> impl Iterator<Item = &'a Value> {
    let misplaced = events(handler)
        .iter()
        .filter(move |_| handler == GROK_HANDLER)
        .filter_map(|(event, _)| root.get(*event));
    root["hooks"]
        .as_object()
        .into_iter()
        .flat_map(|hooks| hooks.values())
        .chain(misplaced)
        .flat_map(|groups| groups.as_array().into_iter().flatten())
        .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
}

struct Inspection {
    status: ClaudeHooksStatus,
    /// Every managed entry runs this instance's binary with its config.
    owned: bool,
    /// The entries are this release's, whether or not hooks are switched off.
    current: bool,
    /// Antigravity's `agenthub` group is switched on; always true elsewhere.
    enabled: bool,
}

fn inspect(path: &Path, root: &Value, binary: &Path, config: &Path, handler: &str) -> Inspection {
    let mut entries: Vec<&Value> = hook_entries(root, handler)
        .filter(|hook| managed(hook, binary).is_some())
        .collect();
    let unrecognized = hook_entries(root, handler)
        .any(|hook| unrecognized(hook, binary))
        .then(|| UNRECOGNIZED.to_owned());
    let (current, enabled, disabled, blocked_reason) = if handler == ANTIGRAVITY_HANDLER {
        let group = &root["agenthub"];
        let stop = group["Stop"].as_array();
        // The group is AgentHub's only while it holds nothing but entries
        // AgentHub recognizes; a group of the same name is left alone.
        let ours = group
            .as_object()
            .is_some_and(|group| group.keys().all(|key| key == "enabled" || key == "Stop"))
            && stop.is_some_and(|items| {
                !items.is_empty()
                    && items.iter().all(|hook| {
                        managed(hook, binary).is_some_and(|(_, name)| name == ANTIGRAVITY_HANDLER)
                    })
            });
        if ours {
            entries.extend(stop.into_iter().flatten());
        }
        let expected = expected_for_antigravity(binary, config);
        // Whether the group is switched on is the user's choice, apart from
        // the format of its entries.
        let current = ours
            && entries.len() == 1
            && stop.is_some_and(|items| items.len() == 1 && items[0] == expected);
        let conflict = !group.is_null() && !ours;
        (
            current,
            group["enabled"] == true,
            false,
            conflict
                .then(|| ANTIGRAVITY_CONFLICT.to_owned())
                .or(unrecognized),
        )
    } else {
        let expected = expected_for_handler(binary, config, handler);
        let current = entries.len() == events(handler).len()
            && events(handler).iter().all(|(event, matcher)| {
                root["hooks"][event].as_array().is_some_and(|groups| {
                    groups.iter().any(|group| {
                        group_matcher_matches(group, handler, matcher)
                            && group["hooks"]
                                .as_array()
                                .is_some_and(|hooks| hooks.contains(&expected))
                    })
                })
            });
        (
            current,
            true,
            handler == HANDLER && root["disableAllHooks"] == true,
            unrecognized,
        )
    };
    let owned = blocked_reason.is_none()
        && !entries.is_empty()
        && entries.iter().all(|hook| points_to(hook, binary, config));
    Inspection {
        status: ClaudeHooksStatus {
            installed: current && enabled && !disabled,
            managed_count: entries.len(),
            changed: false,
            config_path: path.display().to_string(),
            disabled,
            blocked_reason,
        },
        owned,
        current,
        enabled,
    }
}

/// The directory the service must own and be able to write: Claude's
/// settings directory, `~/.grok`, or `~/.gemini/config`.
fn managed_root<'a>(path: &'a Path, handler: &str) -> &'a Path {
    let parent = path.parent().unwrap_or(path);
    if handler == GROK_HANDLER {
        parent.parent().unwrap_or(parent)
    } else {
        parent
    }
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    #[cfg(test)]
    if let Some(uid) = FAKE_EUID.with(std::cell::Cell::get) {
        return uid;
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Why this service may not change the file: the managed directory, a
/// directory below it, or the file belongs to another account, or the
/// service sandbox keeps the location read-only.
#[cfg(unix)]
fn filesystem_blocked(path: &Path, handler: &str, label: &str) -> Option<String> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let root = managed_root(path, handler);
    let euid = effective_uid();
    let file_owner = fs::symlink_metadata(path).map(|meta| meta.uid());
    let directory_owners = path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .map(|dir| (dir, fs::metadata(dir).map(|meta| meta.uid())));
    for (candidate, owner) in std::iter::once((path, file_owner)).chain(directory_owners) {
        if owner.is_ok_and(|owner| owner != euid) {
            return Some(format!(
                "{} 不属于服务账号，未作修改：服务账号须与运行 {label} 的账号相同",
                candidate.display()
            ));
        }
    }
    let nearest = path.parent()?.ancestors().find(|dir| dir.exists())?;
    let read_only = [path, nearest]
        .into_iter()
        .filter(|candidate| candidate.exists())
        .any(|candidate| {
            let Ok(c_path) = std::ffi::CString::new(candidate.as_os_str().as_bytes()) else {
                return false;
            };
            // SAFETY: `c_path` is a NUL-terminated path that outlives the call.
            let result = unsafe { libc::access(c_path.as_ptr(), libc::W_OK) };
            result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EROFS)
        });
    read_only.then(|| crate::platform::read_only_message(root))
}

#[cfg(not(unix))]
fn filesystem_blocked(_path: &Path, _handler: &str, _label: &str) -> Option<String> {
    None
}

/// Whether this instance's Claude hook is installed and not disabled.
pub fn installed(paths: &ClaudePaths, binary: &Path, config: &Path) -> bool {
    let settings_path = paths.config.join("settings.json");
    read(&settings_path)
        .and_then(|bytes| checked(bytes.as_deref()))
        .is_ok_and(|root| {
            inspect(&settings_path, &root, binary, config, HANDLER)
                .status
                .installed
        })
}

pub fn manage_provider(
    provider: HookProvider,
    binary: &Path,
    config: &Path,
    request: ClaudeHooksRequest,
) -> Result<ClaudeHooksStatus> {
    manage_file(
        &provider.default_settings_path()?,
        provider.handler(),
        provider.label(),
        binary,
        config,
        request,
    )
}

/// Brings this instance's own stale entries, an older release's format or
/// events, up to date. Entries that run another config, a group AgentHub
/// cannot claim, and current entries stay as they are, and an Antigravity
/// group switched off stays off. Returns whether the file was rewritten.
pub fn repair_provider(provider: HookProvider, binary: &Path, config: &Path) -> Result<bool> {
    repair_file(
        &provider.default_settings_path()?,
        provider.handler(),
        provider.label(),
        binary,
        config,
    )
}

fn repair_file(
    path: &Path,
    handler: &str,
    label: &str,
    binary: &Path,
    config: &Path,
) -> Result<bool> {
    Ok(update(path, handler, label, binary, config, Change::Repair)?.changed)
}

/// What a call may do with the settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Status,
    Install,
    Remove,
    /// Rewrites this instance's own stale entries, nothing else.
    Repair,
}

pub fn manage_file(
    path: &Path,
    handler: &str,
    label: &str,
    binary: &Path,
    config: &Path,
    request: ClaudeHooksRequest,
) -> Result<ClaudeHooksStatus> {
    let change = match request.action {
        ClaudeHooksAction::Status => Change::Status,
        action => {
            ensure!(request.confirmed, "{label} hooks 安装或移除需要明确确认");
            if action == ClaudeHooksAction::Install {
                Change::Install
            } else {
                Change::Remove
            }
        }
    };
    update(path, handler, label, binary, config, change)
}

/// Whether reading failed because the service may not read the file.
fn denied(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
    })
}

fn update(
    path: &Path,
    handler: &str,
    label: &str,
    binary: &Path,
    config: &Path,
    change: Change,
) -> Result<ClaudeHooksStatus> {
    let _lock = SETTINGS
        .lock()
        .map_err(|_| anyhow::anyhow!("{label} 设置管理锁不可用"))?;
    // The owners come from metadata, before the content is read: another
    // account's private directory or file cannot be read at all.
    let account = filesystem_blocked(path, handler, label);
    if let Some(reason) = account
        .as_ref()
        .filter(|_| matches!(change, Change::Install | Change::Remove))
    {
        anyhow::bail!("{reason}");
    }
    let snapshot = read(path).and_then(|before| {
        let stamp = before
            .as_ref()
            .map(|_| super::reader::stamp(path))
            .transpose()?;
        let root = checked(before.as_deref())?;
        Ok((before, stamp, root))
    });
    let (before, before_stamp, mut root) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let Some(reason) = account.or_else(|| {
                denied(&error).then(|| {
                    format!(
                        "{} 无权读取，未作修改：服务账号须与运行 {label} 的账号相同",
                        path.display()
                    )
                })
            }) else {
                return Err(error);
            };
            ensure!(change == Change::Status, "{reason}");
            return Ok(ClaudeHooksStatus {
                installed: false,
                managed_count: 0,
                changed: false,
                config_path: path.display().to_string(),
                disabled: false,
                blocked_reason: Some(reason),
            });
        }
    };
    let Inspection {
        status: mut prior,
        owned,
        current,
        enabled,
    } = inspect(path, &root, binary, config, handler);
    if prior.blocked_reason.is_none() {
        prior.blocked_reason = account;
    }
    match change {
        Change::Status => return Ok(prior),
        // Judged on the snapshot the write replaces, so entries removed or
        // pointed at another config meanwhile are not brought back.
        Change::Repair if !owned || current => return Ok(prior),
        _ => {}
    }
    if let Some(reason) = &prior.blocked_reason {
        anyhow::bail!("{reason}");
    }
    if (change == Change::Install && current && enabled)
        || (change == Change::Remove && prior.managed_count == 0)
    {
        return Ok(prior);
    }
    let install = change != Change::Remove;
    if install {
        ensure!(
            binary.is_absolute() && binary.is_file(),
            "AgentHub 通知程序不可用，请修复 AgentHub 安装"
        );
    }
    // A repair keeps an Antigravity group the user switched off; a confirmed
    // install switches it on.
    let group_enabled = change != Change::Repair || root["agenthub"]["enabled"] != false;
    let object = root
        .as_object_mut()
        .context("Claude 设置必须为 JSON 对象，未作修改")?;
    if let Some(hooks) = object.get_mut("hooks").and_then(Value::as_object_mut) {
        for groups in hooks.values_mut() {
            let groups = groups
                .as_array_mut()
                .context("Claude hook 分组格式错误，未作修改")?;
            groups.retain_mut(|group| {
                let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let before_len = handlers.len();
                handlers.retain(|h| managed(h, binary).is_none());
                // Preserve pre-existing empty groups and any user/plugin handlers.
                before_len == handlers.len() || !handlers.is_empty()
            });
        }
        if handler == ANTIGRAVITY_HANDLER
            && hooks
                .values()
                .all(|v| v.as_array().is_some_and(Vec::is_empty))
        {
            object.remove("hooks");
        }
    }
    if handler == GROK_HANDLER {
        for (ev, _) in events(handler) {
            let remove_key = if let Some(groups) = object.get_mut(*ev).and_then(Value::as_array_mut)
            {
                let mut removed_any = false;
                groups.retain_mut(|group| {
                    let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut)
                    else {
                        return true;
                    };
                    let before_len = handlers.len();
                    handlers.retain(|h| managed(h, binary).is_none());
                    if handlers.len() != before_len {
                        removed_any = true;
                    }
                    // Preserve pre-existing empty groups and any user/plugin handlers.
                    before_len == handlers.len() || !handlers.is_empty()
                });
                removed_any && groups.is_empty()
            } else {
                false
            };
            if remove_key {
                object.remove(*ev);
            }
        }
    }
    if handler == ANTIGRAVITY_HANDLER {
        if install {
            object.insert(
                "agenthub".into(),
                json!({
                    "enabled": group_enabled,
                    "Stop": [expected_for_antigravity(binary, config)]
                }),
            );
        } else {
            object.remove("agenthub");
        }
    } else if install {
        let hooks = object
            .entry("hooks")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("Claude hooks 格式错误，未作修改")?;
        for (event, matcher) in events(handler) {
            hooks
                .entry(*event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .context("Claude hook 分组格式错误，未作修改")?
                .push(expected_group_for_handler(binary, config, handler, matcher));
        }
    }
    let bytes = serde_json::to_vec_pretty(&root)?;
    // The replacement keeps the owner and mode of the file it replaces.
    let source = fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.is_file() && !meta.file_type().is_symlink());
    let write = || -> Result<()> {
        fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))?;
        crate::session_delete::atomic_replace_file(
            path,
            "agenthub-hooks",
            source.as_ref(),
            None,
            |file| {
                file.write_all(&bytes)?;
                Ok(())
            },
            || {
                #[cfg(test)]
                SETTINGS_CHECKPOINT.with(|slot| {
                    if let Some(hook) = slot.borrow_mut().as_mut() {
                        hook(path);
                    }
                });
                ensure!(
                    read(path)? == before
                        && before_stamp
                            == if path.exists() {
                                Some(super::reader::stamp(path)?)
                            } else {
                                None
                            },
                    "{label} 设置已被其他程序修改，请刷新后重试"
                );
                Ok(())
            },
        )
    };
    write().map_err(|error| crate::platform::read_only_hint(error, managed_root(path, handler)))?;
    ensure!(
        read(path)?.as_deref() == Some(bytes.as_slice()),
        "{label} 设置读回发生变化，请刷新后检查"
    );
    Ok(ClaudeHooksStatus {
        changed: true,
        ..inspect(path, &root, binary, config, handler).status
    })
}

#[cfg(test)]
type SettingsHook = Box<dyn FnMut(&Path)>;
#[cfg(test)]
thread_local! { static SETTINGS_CHECKPOINT: std::cell::RefCell<Option<SettingsHook>> = const { std::cell::RefCell::new(None) }; }
#[cfg(all(test, unix))]
thread_local! { static FAKE_EUID: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) }; }

#[cfg(test)]
mod tests;
