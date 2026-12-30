//! Existing cli implementation, split without changing dispatch order.
use super::*;

#[derive(Debug, Parser)]
#[command(
    name = "agenthub-webd",
    version,
    about = "AgentHub management API and background monitor"
)]
pub(super) struct Cli {
    #[arg(long, env = "AGENTHUB_CONFIG")]
    pub(super) config: Option<PathBuf>,

    #[command(subcommand)]
    pub(super) command: Command,
}

#[derive(Debug, Subcommand)]
pub(super) enum Command {
    #[command(hide = true)]
    ClaudeHook,
    /// Reads the session from Grok's hook input on stdin.
    #[command(hide = true)]
    GrokHook {
        #[arg(long, hide = true)]
        detached: bool,
        #[arg(long, hide = true)]
        session_id: Option<String>,
    },
    /// Run by the managed Pi extension after a run settles or a dialog opens.
    /// Older extensions name no session; the whole provider is scanned then.
    #[command(hide = true)]
    PiHook {
        session_id: Option<String>,
    },
    #[command(hide = true)]
    AntigravityHook {
        #[arg(long, hide = true)]
        detached: bool,
        #[arg(long, hide = true)]
        cascade_id: Option<String>,
    },
    Serve,
    Doctor,
    InitConfig,
    RpcStdio,
    Health,
    Probe {
        #[command(subcommand)]
        command: ProbeCommand,
    },
}

#[derive(Debug, Subcommand)]
pub(super) enum ProbeCommand {
    Status,
    HookStatus,
    Events {
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    Running {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    ReplyNeeded {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    Recoverable {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    HookStop {
        #[arg(long)]
        thread_id: Option<String>,
        #[arg(long)]
        turn_id: Option<String>,
        #[arg(long, default_value = "hook-stop")]
        kind: String,
        #[arg(long, hide = true)]
        detached: bool,
    },
    #[command(hide = true)]
    HookRequestUserInput,
    #[command(hide = true)]
    HookRequestUserInputConfirm,
    HooksInstall {
        #[arg(long)]
        dry_run: bool,
    },
    HooksRemove {
        #[arg(long)]
        dry_run: bool,
    },
    BarkTest,
    #[command(hide = true)]
    MonitorErrors,
    #[command(name = "diagnose-antigravity", hide = true)]
    DiagnoseAntigravity {
        cascade_id: String,
    },
}
