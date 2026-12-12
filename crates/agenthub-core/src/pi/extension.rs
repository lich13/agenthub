//! The managed Pi extension, `<agent_dir>/extensions/agenthub-status.ts`.
//!
//! The extension writes the status registrations that [`super::activity`]
//! reads and wakes this host's monitor through `pi-hook <session id>` when a
//! run settles or a dialog opens. AgentHub owns the file only while its first
//! line carries the managed marker. The marker hashes the rest of the file,
//! so a copy the user edited is told apart from an older release and kept.
use super::PiPaths;
use crate::{
    claude::hooks::{ClaudeHooksAction, ClaudeHooksRequest, ClaudeHooksStatus},
    platform::{read_only_hint, PlatformPaths},
};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const TEMPLATE: &str = include_str!("agenthub-status.ts");
const MARKER: &str = "// agenthub-managed pi-status-extension sha256=";
const STATUS_DIR_SLOT: &str = "__AGENTHUB_STATUS_DIR__";
const WAKE_SLOT: &str = "__AGENTHUB_WAKE__";
const FILE_NAME: &str = "agenthub-status.ts";
const MAX_BYTES: u64 = 1024 * 1024;
/// The `agenthub-webd` subcommand the extension runs to wake the monitor.
pub const HOOK_COMMAND: &str = "pi-hook";

/// The monitor that the extension wakes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub daemon_binary: PathBuf,
    pub config_file: PathBuf,
}

impl Wake {
    /// The desktop and the Linux service both run their monitor next to Pi.
    pub fn for_platform(platform: &PlatformPaths) -> Self {
        Self {
            daemon_binary: platform.daemon_binary(),
            config_file: platform.config_file.clone(),
        }
    }
}

pub fn extension_path(paths: &PiPaths) -> PathBuf {
    paths.agent_dir.join("extensions").join(FILE_NAME)
}

fn digest(body: &str) -> String {
    hex::encode(Sha256::digest(body.as_bytes()))
}

/// A path as a JavaScript string literal.
fn literal(path: &Path) -> Result<String> {
    ensure!(path.is_absolute(), "Pi 扩展引用的路径必须是绝对路径");
    Ok(serde_json::to_string(
        path.to_str().context("Pi 扩展引用的路径不是有效的 UTF-8")?,
    )?)
}

/// The extension as this release installs it for `paths`.
pub fn render(paths: &PiPaths, wake: Option<&Wake>) -> Result<String> {
    let wake = match wake {
        Some(wake) => format!(
            "[{}, \"--config\", {}, \"{HOOK_COMMAND}\"]",
            literal(&wake.daemon_binary)?,
            literal(&wake.config_file)?
        ),
        None => "null".to_owned(),
    };
    let (head, rest) = TEMPLATE
        .split_once(STATUS_DIR_SLOT)
        .context("Pi 扩展模板缺少状态目录占位符")?;
    let (middle, tail) = rest
        .split_once(WAKE_SLOT)
        .context("Pi 扩展模板缺少唤醒占位符")?;
    let body = format!("{head}{}{middle}{wake}{tail}", literal(&paths.status_dir)?);
    Ok(format!("{MARKER}{}\n{body}", digest(&body)))
}

#[derive(Debug, PartialEq, Eq)]
enum Existing {
    Missing,
    /// Carries the managed marker; `edited` once the body no longer matches it.
    Managed {
        content: String,
        edited: bool,
    },
    /// A file of the same name that AgentHub did not write.
    Foreign,
}

fn inspect(path: &Path) -> Result<Existing> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Existing::Missing),
        Err(error) => return Err(error).context("无法读取 Pi 扩展文件"),
    };
    ensure!(
        !metadata.file_type().is_symlink(),
        "Pi 扩展文件 {FILE_NAME} 是符号链接，已拒绝处理"
    );
    ensure!(
        metadata.is_file(),
        "Pi 扩展路径 {FILE_NAME} 不是普通文件，已拒绝处理"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.nlink() == 1,
            "Pi 扩展文件 {FILE_NAME} 存在硬链接，已拒绝处理"
        );
    }
    let mut bytes = Vec::new();
    crate::file_stamp::open_regular_nofollow(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    let Some(content) = (bytes.len() as u64 <= MAX_BYTES)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
    else {
        return Ok(Existing::Foreign);
    };
    let edited = content
        .split_once('\n')
        .and_then(|(first, body)| first.strip_prefix(MARKER).map(|hash| hash != digest(body)));
    Ok(match edited {
        Some(edited) => Existing::Managed { content, edited },
        None => Existing::Foreign,
    })
}

fn report(
    paths: &PiPaths,
    existing: &Existing,
    rendered: &str,
    changed: bool,
) -> ClaudeHooksStatus {
    ClaudeHooksStatus {
        installed: matches!(existing, Existing::Managed { content, .. } if content == rendered),
        managed_count: usize::from(matches!(existing, Existing::Managed { .. })),
        changed,
        config_path: extension_path(paths).display().to_string(),
        disabled: false,
        blocked_reason: None,
    }
}

/// Writes `rendered` in place of `existing`, which must still be there.
fn replace(path: &Path, existing: &Existing, rendered: &str) -> Result<()> {
    let dir = path.parent().context("无效的 Pi 扩展路径")?;
    if fs::symlink_metadata(dir).is_err() {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(dir) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(error).context("无法创建 Pi 扩展目录");
            }
            _ => {}
        }
    }
    ensure!(dir.is_dir(), "Pi 扩展目录不是目录，已拒绝处理");
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        Some(fs::Permissions::from_mode(0o600))
    };
    #[cfg(not(unix))]
    let permissions = None;
    crate::session_delete::atomic_replace_file(
        path,
        "agenthub-pi-extension",
        None,
        permissions,
        |file| {
            file.write_all(rendered.as_bytes())?;
            Ok(())
        },
        || {
            ensure!(
                inspect(path)? == *existing,
                "Pi 扩展文件已被其他程序修改，请刷新后重试"
            );
            Ok(())
        },
    )?;
    match inspect(path)? {
        Existing::Managed { content, .. } if content == rendered => Ok(()),
        _ => bail!("Pi 扩展写入后核对失败"),
    }
}

pub fn status(paths: &PiPaths, wake: Option<&Wake>) -> Result<ClaudeHooksStatus> {
    let existing = inspect(&extension_path(paths))?;
    Ok(report(paths, &existing, &render(paths, wake)?, false))
}

/// Installs or removes the extension. Only a confirmed `install` or `remove`
/// is accepted, and only a file carrying the managed marker is replaced or
/// deleted.
pub fn manage(
    paths: &PiPaths,
    wake: Option<&Wake>,
    request: ClaudeHooksRequest,
) -> Result<ClaudeHooksStatus> {
    let install = match request.action {
        ClaudeHooksAction::Install => true,
        ClaudeHooksAction::Remove => false,
        ClaudeHooksAction::Status => bail!("pi.extension 只支持 install 或 remove"),
    };
    ensure!(request.confirmed, "安装或移除 Pi 扩展前需要确认");
    let path = extension_path(paths);
    let rendered = render(paths, wake)?;
    let existing = inspect(&path)?;
    if install {
        match &existing {
            Existing::Foreign => {
                bail!("Pi 扩展目录已有不由 AgentHub 管理的 {FILE_NAME}，已拒绝覆盖")
            }
            Existing::Managed { content, .. } if *content == rendered => {
                return Ok(report(paths, &existing, &rendered, false));
            }
            _ => {}
        }
        ensure!(
            paths.agent_dir.is_dir(),
            "未找到 Pi 配置目录，请先运行一次 Pi"
        );
        replace(&path, &existing, &rendered).map_err(|error| read_only_hint(error, dir(&path)))?;
    } else {
        match &existing {
            Existing::Missing => return Ok(report(paths, &existing, &rendered, false)),
            Existing::Foreign => bail!("{FILE_NAME} 不由 AgentHub 管理，未删除"),
            Existing::Managed { .. } => {
                ensure!(
                    inspect(&path)? == existing,
                    "Pi 扩展文件已被其他程序修改，请刷新后重试"
                );
                fs::remove_file(&path)
                    .context("无法删除 Pi 扩展文件")
                    .map_err(|error| read_only_hint(error, dir(&path)))?;
            }
        }
    }
    Ok(report(paths, &inspect(&path)?, &rendered, true))
}

/// Pi never creates `extensions` itself, so on the Linux service a fresh
/// install meets a read-only file system unless the directory existed.
fn dir(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

/// Brings an installed extension that nobody edited up to this release and
/// to this host's monitor. Edited, foreign, and missing files stay as they
/// are. Returns whether the file was rewritten.
pub fn repair(paths: &PiPaths, wake: Option<&Wake>) -> Result<bool> {
    let path = extension_path(paths);
    let existing = inspect(&path)?;
    let rendered = render(paths, wake)?;
    match &existing {
        Existing::Managed {
            content,
            edited: false,
        } if *content != rendered => {
            replace(&path, &existing, &rendered)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
        paths: PiPaths,
    }

    impl Fixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("agenthub-pi-ext-{}", uuid::Uuid::new_v4()));
            let paths = PiPaths::at(root.join("agent"));
            fs::create_dir_all(&paths.agent_dir).unwrap();
            Self { root, paths }
        }

        fn path(&self) -> PathBuf {
            extension_path(&self.paths)
        }

        fn manage(&self, action: ClaudeHooksAction, confirmed: bool) -> Result<ClaudeHooksStatus> {
            manage(&self.paths, None, ClaudeHooksRequest { action, confirmed })
        }

        fn write(&self, content: &str) {
            fs::create_dir_all(self.path().parent().unwrap()).unwrap();
            fs::write(self.path(), content).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn local_wake() -> Wake {
        Wake {
            daemon_binary: PathBuf::from(
                "/Users/example/Library/Application Support/AgentHub/bin/agenthub-webd",
            ),
            config_file: PathBuf::from(
                "/Users/example/Library/Application Support/AgentHub/config.toml",
            ),
        }
    }

    /// The value assigned on the line declaring `name`, parsed as JSON.
    fn constant(content: &str, name: &str) -> serde_json::Value {
        let line = content
            .lines()
            .find(|line| line.starts_with(&format!("const {name}:")))
            .unwrap();
        let value = line.split_once(" = ").unwrap().1.strip_suffix(';').unwrap();
        serde_json::from_str(value).unwrap()
    }

    #[test]
    fn template_has_each_slot_once_and_only_node_imports() {
        assert_eq!(TEMPLATE.matches(STATUS_DIR_SLOT).count(), 1);
        assert_eq!(TEMPLATE.matches(WAKE_SLOT).count(), 1);
        assert!(TEMPLATE.find(STATUS_DIR_SLOT) < TEMPLATE.find(WAKE_SLOT));
        let imports: Vec<&str> = TEMPLATE
            .lines()
            .filter(|line| line.starts_with("import "))
            .collect();
        assert!(!imports.is_empty());
        for import in imports {
            assert!(import.contains(" from \"node:"), "{import}");
        }
        for event in [
            "session_start",
            "agent_start",
            "agent_settled",
            "ui_prompt_start",
            "ui_prompt_end",
            "session_shutdown",
        ] {
            assert!(TEMPLATE.contains(&format!("pi.on(\"{event}\"")), "{event}");
        }
    }

    #[test]
    fn render_embeds_paths_as_literals_and_the_wake_command() {
        let paths = PiPaths::at("/Users/example/.pi/agent");
        let local = render(&paths, Some(&local_wake())).unwrap();
        let server = Wake::for_platform(&PlatformPaths::linux_server());
        let linux = render(&PiPaths::at("/home/example/.pi/agent"), Some(&server)).unwrap();
        let remote = render(&PiPaths::at("/home/example/.pi/agent"), None).unwrap();
        for content in [&local, &linux, &remote] {
            assert!(!content.contains(STATUS_DIR_SLOT) && !content.contains(WAKE_SLOT));
            let (first, body) = content.split_once('\n').unwrap();
            assert_eq!(first, format!("{MARKER}{}", digest(body)));
        }
        assert_eq!(
            constant(&local, "STATUS_DIR"),
            "/Users/example/.pi/agent/agenthub-status"
        );
        assert_eq!(
            constant(&local, "WAKE"),
            serde_json::json!([
                "/Users/example/Library/Application Support/AgentHub/bin/agenthub-webd",
                "--config",
                "/Users/example/Library/Application Support/AgentHub/config.toml",
                "pi-hook"
            ])
        );
        assert_eq!(
            constant(&linux, "WAKE"),
            serde_json::json!([
                "/usr/local/bin/agenthub-webd",
                "--config",
                "/etc/agenthub-webd/config.toml",
                "pi-hook"
            ])
        );
        assert_eq!(
            constant(&remote, "STATUS_DIR"),
            "/home/example/.pi/agent/agenthub-status"
        );
        assert_eq!(constant(&remote, "WAKE"), serde_json::Value::Null);
        // The extension names its session when it wakes the monitor and says
        // so in its registration.
        assert!(TEMPLATE.contains("[...WAKE.slice(1), sessionId]"));
        assert!(TEMPLATE.contains("wake: WAKE !== null,"));

        // Quotes, backslashes, and line breaks stay inside the literal.
        let odd = PiPaths::at("/Users/example/a\"b\\c\nd");
        let content = render(&odd, None).unwrap();
        assert_eq!(
            constant(&content, "STATUS_DIR"),
            "/Users/example/a\"b\\c\nd/agenthub-status"
        );
        assert!(render(&PiPaths::at("relative/agent"), None).is_err());
    }

    #[test]
    fn wake_is_rendered_for_each_platform_and_instance() {
        let desktop = PlatformPaths::macos("/Users/example");
        assert_eq!(
            Wake::for_platform(&desktop),
            Wake {
                daemon_binary: desktop.daemon_binary(),
                config_file: desktop.config_file.clone(),
            }
        );
        let mut instance = PlatformPaths::linux_server();
        instance.config_file = PathBuf::from("/etc/agenthub-webd-example/config.toml");
        assert_eq!(
            Wake::for_platform(&instance),
            Wake {
                daemon_binary: PathBuf::from("/usr/local/bin/agenthub-webd"),
                config_file: PathBuf::from("/etc/agenthub-webd-example/config.toml"),
            }
        );
    }

    #[test]
    fn read_only_install_names_the_extensions_directory() {
        let path = Path::new("/home/example/.pi/agent/extensions/agenthub-status.ts");
        let sandboxed =
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem))
                .context("无法创建 Pi 扩展目录");
        let message = read_only_hint(sandboxed, dir(path)).to_string();
        assert!(message.contains("/home/example/.pi/agent/extensions："));
    }

    #[test]
    fn install_status_and_remove_round_trip() {
        let f = Fixture::new();
        let status = status(&f.paths, None).unwrap();
        assert!(!status.installed && status.managed_count == 0 && !status.changed);
        assert_eq!(status.config_path, f.path().display().to_string());

        assert!(f.manage(ClaudeHooksAction::Install, false).is_err());
        assert!(f.manage(ClaudeHooksAction::Status, true).is_err());
        assert!(!f.path().exists());

        let installed = f.manage(ClaudeHooksAction::Install, true).unwrap();
        assert!(installed.installed && installed.changed);
        assert_eq!(installed.managed_count, 1);
        assert_eq!(
            fs::read_to_string(f.path()).unwrap(),
            render(&f.paths, None).unwrap()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&f.path()), 0o600);
            assert_eq!(mode(f.path().parent().unwrap()), 0o700);
        }
        let again = f.manage(ClaudeHooksAction::Install, true).unwrap();
        assert!(again.installed && !again.changed);
        assert!(super::status(&f.paths, None).unwrap().installed);
        // Installed for another host's monitor is not this host's install.
        assert!(
            !super::status(&f.paths, Some(&local_wake()))
                .unwrap()
                .installed
        );

        assert!(f.manage(ClaudeHooksAction::Remove, false).is_err());
        let removed = f.manage(ClaudeHooksAction::Remove, true).unwrap();
        assert!(!removed.installed && removed.changed && removed.managed_count == 0);
        assert!(!f.path().exists());
        let again = f.manage(ClaudeHooksAction::Remove, true).unwrap();
        assert!(!again.changed);
    }

    #[test]
    fn install_needs_the_pi_agent_directory() {
        let f = Fixture::new();
        fs::remove_dir_all(&f.paths.agent_dir).unwrap();
        assert!(f.manage(ClaudeHooksAction::Install, true).is_err());
        assert!(!f.paths.agent_dir.exists());
    }

    #[test]
    fn links_special_and_foreign_files_are_refused() {
        let f = Fixture::new();
        let rendered = render(&f.paths, None).unwrap();

        // A user's own file of the same name is never replaced or deleted.
        f.write("export default function () {}\n");
        for action in [ClaudeHooksAction::Install, ClaudeHooksAction::Remove] {
            assert!(f.manage(action, true).is_err());
        }
        assert_eq!(
            fs::read_to_string(f.path()).unwrap(),
            "export default function () {}\n"
        );
        let status = status(&f.paths, None).unwrap();
        assert!(!status.installed && status.managed_count == 0);
        assert!(!repair(&f.paths, None).unwrap());
        fs::remove_file(f.path()).unwrap();

        #[cfg(unix)]
        {
            // A link to a managed copy elsewhere.
            let target = f.root.join("elsewhere.ts");
            fs::write(&target, &rendered).unwrap();
            std::os::unix::fs::symlink(&target, f.path()).unwrap();
            assert!(super::status(&f.paths, None).is_err());
            for action in [ClaudeHooksAction::Install, ClaudeHooksAction::Remove] {
                assert!(f.manage(action, true).is_err());
            }
            assert!(repair(&f.paths, None).is_err());
            assert!(fs::symlink_metadata(f.path())
                .unwrap()
                .file_type()
                .is_symlink());
            fs::remove_file(f.path()).unwrap();

            // A managed copy with a second hard link.
            fs::hard_link(&target, f.path()).unwrap();
            for action in [ClaudeHooksAction::Install, ClaudeHooksAction::Remove] {
                assert!(f.manage(action, true).is_err());
            }
            assert!(f.path().exists() && target.exists());
            fs::remove_file(f.path()).unwrap();
        }

        // A directory of the same name.
        fs::create_dir_all(f.path()).unwrap();
        for action in [ClaudeHooksAction::Install, ClaudeHooksAction::Remove] {
            assert!(f.manage(action, true).is_err());
        }
        assert!(f.path().is_dir());
    }

    #[test]
    fn repair_rewrites_only_unedited_copies_of_another_release() {
        let f = Fixture::new();
        let rendered = render(&f.paths, None).unwrap();
        assert!(!repair(&f.paths, None).unwrap(), "missing stays missing");
        assert!(!f.path().exists());

        // An older release, untouched since it was installed.
        let old_body = "// older release\nexport default function () {}\n";
        f.write(&format!("{MARKER}{}\n{old_body}", digest(old_body)));
        let status = status(&f.paths, None).unwrap();
        assert!(!status.installed && status.managed_count == 1);
        assert!(repair(&f.paths, None).unwrap());
        assert_eq!(fs::read_to_string(f.path()).unwrap(), rendered);
        assert!(!repair(&f.paths, None).unwrap(), "current release is kept");

        // Moving to a host with a local monitor rewrites the wake command.
        assert!(repair(&f.paths, Some(&local_wake())).unwrap());
        assert_eq!(
            fs::read_to_string(f.path()).unwrap(),
            render(&f.paths, Some(&local_wake())).unwrap()
        );

        // A copy the user edited keeps its edits.
        let edited = format!("{MARKER}{}\n{old_body}// my change\n", digest(old_body));
        f.write(&edited);
        assert!(!repair(&f.paths, None).unwrap());
        assert_eq!(fs::read_to_string(f.path()).unwrap(), edited);
        // An explicit install still replaces it, and remove deletes it.
        assert!(f.manage(ClaudeHooksAction::Install, true).unwrap().changed);
        f.write(&edited);
        assert!(f.manage(ClaudeHooksAction::Remove, true).unwrap().changed);
        assert!(!f.path().exists());
    }
}
