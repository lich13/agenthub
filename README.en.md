# AgentHub

[中文](README.md) | **English**

AgentHub (bundle identifier `com.lich13.agenthub`, daemon binary `agenthub-webd`) is a native macOS Swift 6 (`SwiftUI` + `AppKit`) workspace for multi-platform AI Agent session reading, real-time notification probing (**Probe**), and defense-in-depth session cleanup. Built on a ChatGPT macOS Desktop three-tier neutral surface (`--bg-rail` / `--bg-list` / `--bg-stage`), it unifies local sessions across seven providers — **Codex**, **Claude Code**, **Grok Build**, **Grok Bot**, **Antigravity**, **DeepSeek Harness (DSH)**, and **Pi** — while managing multiple named remote Linux hosts over zero-port SSH `rpc-stdio` tunnels.

v2.1.48 supports fresh installations and configurations already migrated by v2.1.0. Earlier installations must upgrade to v2.1.0 first. Databases older than schema 3 must pass through v2.0.10. The API protocol remains 2 and the database schema remains 3. After writing record-bound ciphertext, use v2.1.30 for binary rollback and keep the original keys.

v2.1.28 replaces the macOS desktop host with a 100% native Swift 6 (`SwiftUI` + `AppKit`) UI backed by the Rust `agenthub-ffi` static archive, retiring Tauri, `WKWebView`, the Node/pnpm frontend toolchain, and `objc2` Rust glue. The conversation reader uses a native `AppKit` table and explicit TextKit 1 text stack with carried-over row height caching, vertical scroll pass-through across code blocks and wide tables, `200pt` top reverse-pagination pixel anchor locking, and context menus while preserving existing data directories, Keychain items, and Minisign-verified updates.

## Highlights

| Pillar | Architecture & Distinctive Capabilities |
| --- | --- |
| **Seven-Provider Unified Session Hub** | Native session browsing across Codex, Claude Code, Grok Build, Grok Bot (read-only local `.blob`/`.kblob` recent cache), Antigravity (unified desktop app & `agy` CLI stores), DeepSeek Harness, and Pi (active branch of its JSONL session tree); cross-provider Workspace hub grouping, `⌘F` in-thread and cross-provider search (capped at 200 matches), one-click Thread ID & optimal handoff file path copy, macOS `Reveal in Finder` (`⌘⇧R`), and Codex/Grok Plan Markdown export. |
| **Frameless Streaming & Bounded-Memory Reading** | Preserves exact chronological ordering of prose and tool calls while collapsing consecutive reasoning/command steps into lightweight `<details>` disclosures; seamless reverse pagination at `200px` from the top with strict pixel scroll-anchor locking; shared 32 MiB / 64-entry history cache, 300s idle eviction, and K/M/G session size badges (`< 100 MiB` green, `100–300 MiB` amber, `>= 300 MiB` red). |
| **Collapsible Probe Console & 6-Platform Real-Time Hooks** | Expands core configuration surfaces by default — `GitHub CI` (`260pt` bounded inner scroll with boundary pass-through), `Notification Settings` (master & per-provider toggles with inline event-category pills, Advanced Settings collapsed by default), compact `Bark`, and unified `Hooks & Host Integration` — while keeping `Live Posture`, `Recent Events`, and `Execution History` as `48pt` collapsible summary cards, with per-panel independent saves, single-shot auto-expansion on new issues, and atomic SQLite deduplication across `<1s` hooks and Probe polling (reduced to reconciliation for providers with valid hooks). |
| **GitHub CI Dual-Channel Monitor & Bot Filtering** | Automatically discovers public, private, and fork repositories for the active `gh` account on the selected machine; supports **persisted repository filtering** and **default-enabled Bot workflow run filtering** (`dependabot[bot]`, `renovate[bot]`, `github-actions[bot]`, and bot branches), delivering completion, failure, and timeout alerts to Bark and macOS notifications. |
| **Defense-in-Depth Cleanup & Zero-Port SSH Remote** | Covers 7 cleanup scopes across 6 providers with execution-side target recalculation, preview fingerprint intersection, active/lock verification, verified subagent closure, and symlink isolation; remote Linux hosts communicate exclusively via SSH `rpc-stdio` over a private Unix socket without listening on HTTP ports or requiring API keys. |

Codex and Antigravity sessions support top-bar subagent status summaries, inline delegation cards, multi-level subagent drawer drill-down (`L0 -> L1 -> L2`), and parent-chain-verified attachment reading; Claude sessions provide a read-only subagent list for saved text, tools, and results (status shown as unknown, attachment names only). Local and remote machines share the same entry, hidden on older services until upgraded.

## Core Capabilities

- **Unified Reading & Search**: Browse Codex, Claude Code, Grok Build, Grok Bot, Antigravity, DeepSeek Harness, and Pi; press `⌘F` to search the active thread or current provider with historical pagination and native message jumping. Search stops after 200 matches, and active thread lookup is not restricted by recent list limits.
- **Grok Bot Recent Cache**: Dedicated local read-only entry for the active account's `.blob`/`.kblob` cache; copies verified local cache paths while keeping uncached threads visible with path actions disabled. Renaming, archiving, deletion, and message sending are not offered, and full cloud history is not assumed.
- **Pi Sessions & Managed Extension**: Reads the JSONL session trees under `~/.pi/agent/sessions` (relocatable with `PI_CODING_AGENT_SESSION_DIR` or `PI_CODING_AGENT_DIR`; directories set through `sessionDir` in `settings.json` or `--session-dir` are not discovered) and shows the raw history of the active branch with pagination, search, timeline, and user-message images; other branches in the same file cannot be browsed, and legacy v1/v2 files cannot be renamed (deletion and cleanup still apply). Rename appends pi's native `session_info` record, the same way pi renames a session. Rename, deletion, and the "Pi 空残余会话" cleanup are available only when the session is confirmed not to be open in any pi process; archiving is not offered. Installing the managed extension `extensions/agenthub-status.ts` from Probe, on the local or a remote machine, provides accurate running state plus reply-needed and authorization notifications; without it only completion/failure notifications inferred from file quiescence exist, and while pi runs in the same directory, sessions that cannot be confirmed closed cannot be renamed or deleted. AgentHub reads and writes only the `sessions` and `extensions` directories and never touches pi's credential files.
- **Frameless Streaming Typography & Process Folding**: Preserves the original sequence of assistant responses and tool invocations; consecutive reasoning, transition notes, and command/tool executions within a turn fold automatically into single-line `<details>` disclosures while final answers stand out clearly. `AGENTS.md`, environment metadata, and automatic context merge into a single "Context" entry, expanding automatically on search hits while respecting manual toggle state.
- **Optimal Handoff Paths & One-Click Reveal**: Copy thread IDs, copy the optimal handoff path per provider (Codex plaintext/archived/`.jsonl.zst` rollout, Claude primary JSONL, Grok `chat_history.jsonl` preferred, Antigravity plaintext transcript preferred, DSH plaintext/`.zstd` log, Pi session JSONL), `Reveal in Finder` (`⌘⇧R`) on macOS, copy clean assistant Markdown replies, and export Codex/Grok Plans as Markdown.
- **Finder-Style Multi-Select & Archived Drawer**: Shared `⌘`-click toggle, `Shift`-click range selection, `⌘A` select all, `Escape` clear, `⌘⌫` batch delete, and context menus; double-click or press `F2` for inline rename. Codex, Antigravity, and DSH provide an on-demand collapsible "Archived" drawer at the bottom of the list supporting single/batch archive, restore, and permanent deletion including verified subagent closures.
- **Collapsible Probe Console & 6-Platform Hooks/Host Integration**: Expands core setup panels by default — `GitHub CI` (`260pt` bounded inner scroll with edge pass-through), always-visible `Notification Settings` (master switches, per-provider toggles, and inline completion/reply-needed/authorization/failure pills, with Advanced Settings collapsed by default), compact `Bark`, and unified `Hooks & Host Integration` (available for local and remote Linux machines: Codex `~/.codex/hooks.json`, Claude Code `~/.claude/settings.json`, Grok Build `~/.grok/hooks/agenthub.json`, Antigravity `~/.gemini/config/hooks.json`, the Pi managed extension `~/.pi/agent/extensions/agenthub-status.ts`, and DSH `session.lock` + `.zstd` stream) — while keeping `Live Posture`, `Recent Events`, and `Execution History` collapsed at `48pt` by default, supporting per-panel independent partial saves and single-shot auto-expansion on new issues.
- **GitHub CI Monitoring, Repository Filter & Bot Filter**: Displays GitHub Actions workflow runs for the active `gh` account on the selected machine; polls the latest 10 runs every 5 seconds for repositories with eligible unfinished runs and every 60 seconds when idle, refreshes owned public, private, and fork repositories every 10 minutes, and displays up to 20 runs after filtering. Supports persisted repository filtering (`github_ci_repositories`) and defaults to filtering out bot-triggered runs (`github_ci_filter_bots = true`, excluding `dependabot[bot]`, `renovate[bot]`, `github-actions[bot]`, and bot branches). The Mac reads the selected machine’s cached results and source filters every 5 seconds. When enabled, success, failure, and timeout events notify Bark and authorized macOS system notifications with direct links to the GitHub run. Initial observation, re-enabling, account switching, and filter toggling never replay historical runs.
- **Cross-Provider Cleanup with Execution-Side Guards**: "Settings → Updates & Maintenance → Cross-Platform Thread Cleanup" covers seven scopes across six providers (Codex Archived, Codex Hidden, Antigravity Archived & Orphan Subsessions, DSH Archived, Claude Code Empty/Idle, Grok Empty/Idle, Pi Empty Residual) with streaming batch scans, 100-item paginated previews, and per-scope selection.
- **Codex Account-Scope Clearing**: Since Codex 0.168, sessions marked `account_scoped` are shown only to the account that created them, so switching accounts hides the rest from Codex's history and resume lists. "Settings → Updates & Maintenance → Codex 账号隔离" counts marked sessions and clears them after one confirmation: only the marker on the first line of the session file is replaced with spaces of equal length; content, creator identity and file length stay unchanged, and Codex credentials are never read. It works on local and remote machines. With "回合结束后自动解除" enabled, the installed Codex Stop hook handles new sessions when a turn ends.
- **Named Remote Linux Host Management**: "Settings → Remote Connections" manages multiple named SSH hosts, reusing local OpenSSH config (`Include`, keys, `ssh-agent`, jump hosts) and supporting one-click "Install & Connect" for the matching `agenthub-webd` version. Switching machines isolates caches, pagination, and late responses without interrupting accepted background tasks.

All model inference and tool execution remain inside each agent's native runtime; AgentHub never bundles model runtimes or mutates unrecognized native session files.

## Reading, Pagination & Storage Accounting

- **Seamless Bidirectional Pagination & Scroll Anchoring**: Main threads and Codex subagent views automatically load older pages when scrolling within `200px` of the top, preserving the exact pixel offset of the currently visible message across polling, message appends, and tool group expansions.
- **Bounded Memory & Read Reuse**: Unchanged session lists and histories are reused by file identity and modification metadata. Grok Bot, Antigravity, DSH, and Pi share a bounded **32 MiB / 64-entry** history cache, while DSH and Pi summaries each evict beyond **8 MiB / 2,000 entries**. Detail views, Claude summaries, and Codex question caches share a **300-second (5-minute)** idle eviction window, invoked by existing daemon and Mac App background loops. Codex asynchronous questions reuse parsed state for appended records. Frontend polling pauses when the window is hidden and refreshes immediately upon visibility.
- **Session Size Badges (K / M / G)**: Session cards display byte sizes in monospace type with unified color thresholds: **`< 100 MiB` green**, **`100 MiB – 300 MiB` amber**, **`>= 300 MiB` red** (`—` while pending, `≥` for lower-bound estimates). Accounting covers only verified session rollouts, JSONL logs, dedicated subdirectories, and compressed streams — never project workspaces or symlink targets.

## Session Deletion & Cleanup Safety Boundaries

Direct deletion from session lists and "Updates & Maintenance → Cross-Platform Thread Cleanup" enforce strict execution-side verification:

1. **Fixed Confirmation Scope**: Codex, Antigravity, and DSH delete only the confirmed root IDs and verified descendants at execution time, excluding sub-sessions created after preview. Unified cleanup intersects preview fingerprints with the freshly computed allowed set.
2. **Provider Write Boundaries**: Antigravity checks active running state and offline locks; DSH archive, restore, and delete require the host app to be closed and verify per-session locks. Pi rename, deletion, and empty-session cleanup run only when the session is confirmed not to be open in any pi process; an undetermined holder blocks them as well.
3. **Per-Item Reporting & Stop-on-Failure**: Direct batch operations report per-item successes, failures, and residuals; Antigravity/DSH subtree failures halt further deletion in that subtree, and unified cleanup stops on the first failure without rolling back already deleted items.
4. **Dedicated Scope & Symlink Isolation**: Only verified session files and dedicated sidecars are removed while updating shared indices; symlinks remove only the link itself and never traverse into external targets.

## Probe Notification Engine & 6-Platform Hooks

Probe exposes controls, status indicators, error diagnostics, event records, and confirmation objects; "Live Cross-Platform Posture" displays the aggregated overview capped at 12 recent items in the frontend.

Bark notifications follow a unified `Provider｜Status｜Thread Title` format (`Completed`, `Reply Needed`, `Authorization Needed`, `Failed`), with bodies distilled to at most 4 non-empty lines and 300 Unicode characters stripped of Markdown, code blocks, tool outputs, and internal metadata.

- **Per-Provider Notification Switches**: Toggle each provider and its event categories independently on the Probe console. Grok Bot is disabled by default; when enabled, it sends local Bark notifications for send-message text/attachments and pending reply/authorization prompts, using existing message cursors, activation baselines, and deduplication. These notifications identify messages and do not prove that the whole turn has ended. Session reading and native interaction display remain available. Antigravity and Pi notifications operate on both local macOS and remote Linux (Pi is off by default); Grok Bot and DSH notifications operate locally.
- **Hook Installation & Reconciliation Polling**: Claude Code, Grok Build, and Antigravity hooks and the Pi extension can be installed or removed from Probe on the local machine or a remote Linux host; every change needs confirmation and requests carry no paths. A remote service must run as the same account that runs the agents; a mismatch is refused with a reason. If `~/.claude`, `~/.grok`, or `~/.gemini/config` did not exist when the service started, create it as the service account and restart the service. Older services without the `provider_hooks` capability show the hook rows read-only with an upgrade prompt. A valid installed hook switches that provider to real-time hook notifications plus a reconciliation scan every `max(poll_seconds, 300)` seconds; if a reconciliation scan picks up an event the hook missed, that provider falls back to scanning every round for the rest of the service run. When Claude's `disableAllHooks` is true, or another tool rewrites the settings and drops the AgentHub entries, the hook shows as not installed and every-round polling resumes. Codex (approvals have no hook), Antigravity (question and permission waits have no hook), DSH, and Grok Bot keep polling every round.
- **4-Platform Real-Time Hooks, Pi Managed Extension & DSH Native Stream**:
  - **Codex**: Manages the Stop Hook in `~/.codex/hooks.json` with per-question identification and deduplication;
  - **Claude Code**: Manages `Stop`, `Notification`, and `StopFailure` hooks in `~/.claude/settings.json`, plus an observe-only `PermissionRequest` hook: a plan awaiting approval (`ExitPlanMode`) or a question (`AskUserQuestion`) is pushed immediately as reply-needed, while other tool permissions still arrive through `Notification` after about 6 seconds of inactivity;
  - **Grok Build**: Manages `~/.grok/hooks/agenthub.json`, delivering completion, failure, and reply-needed events through `<1s` callbacks with polling reduced to a reconciliation fallback. Claude and Grok hook commands are a single shell string: Grok ignores the `args` form written by earlier versions, so those entries never ran (Grok also runs the hooks in Claude's settings); they are migrated automatically on install or service start;
  - **Antigravity**: Manages the `"agenthub"` namespaced `Stop` hook in `~/.gemini/config/hooks.json` (returning `{"decision":"allow"}` immediately without blocking the IDE) for sub-second turn-end delivery deduplicated with every-round Language Server polling;
  - **Pi**: Manages the extension `~/.pi/agent/extensions/agenthub-status.ts` (fixed content and path; installable and removable from Probe on both local and remote Linux machines), which registers running state and unresolved question/authorization dialogs. Completion and failure bind to pi's final-idle event `agent_settled`, so an intermediate end before an automatic retry is not treated as terminal. On local and remote machines alike, the extension wakes one scan of that session on that event and when a dialog opens; pi processes running an outdated extension or not yet `/reload`ed are discovered by polling, so a dialog opened and closed between two polls is not notified; a dialog shown in a new session before its first message is sent is not notified either;
  - **DeepSeek Harness**: Monitors native `session.lock` and `.zstd`/v4 JSONL incremental streams plus `turn/end` settlement directly without external hook files.
- **Completions Wait for Background Commands**: When a turn ends while background commands it started are still running, its completion notification is held; long-running commands started before your latest message do not hold it. It is sent once after every command has finished; a new turn or a new user message replaces it with that turn's own notification; it is held for at most 4 hours after the turn ended. Failures, reply requests and authorization requests are sent as usual. Pi and Grok Bot are not covered.
- **Transport Safety & Bounded Retries**: Bark accepts only HTTPS endpoints or HTTP loopback addresses; transient network failures retry after 15 seconds, 1, 2, and 5 minutes, then every 10 minutes for up to 2 hours, preserving queued items and unconfirmed chunks across upgrades and restarts. Initial enablement or re-enablement establishes a fresh baseline without replaying historical events.
- **Encrypted Payloads & Deduplication Retention**: Pending notification bodies are encrypted at rest and scrubbed upon terminal delivery, while retention pruning preserves deduplication identities needed by active cursors.

## Running & Deployment

### Local macOS App

Install `AgentHub-<version>-darwin-arm64.dmg` (`AgentHub.app`, bundle ID `com.lich13.agenthub`). The local installer quits any running instance, replaces `/Applications/AgentHub.app` in place, and verifies code signatures and version metadata.

### Remote Linux SSH Service

In "Settings → Remote Connections", select a saved SSH Host from your local OpenSSH config, toggle `sudo` if required, and click "Save & Connect" or "Install & Connect". Complete any interactive password, host key, or hardware key prompts in your terminal first; AgentHub never copies private keys, stores SSH passwords, or modifies `sudoers`.

The desktop app communicates over a persistent SSH connection running `agenthub-webd rpc-stdio` forwarded to the server's private Unix socket. Command-line deployment is also supported:

```bash
bash scripts/deploy-cloud.sh SSH_HOST ./dist/agenthub-webd-linux-x86_64.tar.gz
```

Always upgrade the remote Linux service before upgrading the macOS app. Full instructions are available in the [Cloud Deployment Runbook](docs/cloud-deploy-runbook.md).

## Release Assets

Current source version is **2.1.48**; see [GitHub Releases](https://github.com/lich13/agenthub/releases). Every official release publishes eight assets:

- `AgentHub-<version>-darwin-arm64.dmg` and `.dmg.sha256`;
- `agenthub-darwin-arm64.tar.gz` and `.tar.gz.sig` (macOS in-app updater archive and Minisign signature);
- `latest.json` containing the `darwin-aarch64` updater mapping;
- `agenthub-webd-linux-x86_64.tar.gz`, `.tar.gz.sha256`, and `.tar.gz.sig`.

## Development

```bash
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
MACOSX_DEPLOYMENT_TARGET=12.0 cargo build -p agenthub-ffi --target aarch64-apple-darwin --release --locked
swift build --package-path macos -c debug
swift build --package-path macos -c release -Xswiftc -O -Xswiftc -whole-module-optimization
AGENTHUB_RENDER_TESTS=1 swift test --package-path macos
bash scripts/test-install-script.sh
python3 scripts/privacy-check.py --git-objects
git diff --check
```

`test-install-script.sh` needs `shellcheck`, `minisign` and Node. It runs every contract, parity-vector, version, dependency, install-safety, signature, write-path and privacy script test under `scripts/`; run a single script directly when investigating a failure.

All unit, integration, and offscreen view-rendering tests run inside isolated temporary sandboxes (`TempDir`) and never touch real user sessions on the host. GitHub Actions CI covers Linux backend & contract checks, Cargo advisory audits, and macOS Swift 6 builds and offscreen render suites.

## Documentation

- [README.md](README.md): Chinese documentation (中文说明).
- [AGENTS.md](AGENTS.md): Collaboration, safety, and delivery rules.
- [DESIGN.md](DESIGN.md): Three-tier surface, component, and interaction design specification.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): Module boundaries, cache budgets, and wire contract.
- [docs/cloud-deploy-runbook.md](docs/cloud-deploy-runbook.md): Linux SSH service deployment, upgrade, and rollback runbook.
- [docs/progress/MASTER.md](docs/progress/MASTER.md): Current status, latest release and pending acceptance.
