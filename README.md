# AgentHub

**中文** | [English](README.en.md)

AgentHub（底层包标识 `com.lich13.agenthub`，服务端守护进程 `agenthub-webd`）是一款面向 macOS 的原生 Swift 6（SwiftUI + AppKit）多平台 AI Agent 会话阅读、实时通知探针（Probe）与纵深防御清理工作台。它采用纯正 ChatGPT macOS Desktop App 的三层中性表面设计（`--bg-rail` / `--bg-list` / `--bg-stage`），在单一原生界面中统一纳管 **Codex**、**Claude Code**、**Grok Build**、**Grok Bot**、**Antigravity**、**DeepSeek Harness（DSH）** 与 **Pi** 七个 Provider 的本机会话，并通过零暴露端口的系统 SSH `rpc-stdio` 通道无缝管理多台命名远程 Linux 主机。

v2.1.46 支持新安装及已由 v2.1.0 完成迁移的配置。更早版本先升级至 v2.1.0。早于 schema 3 的数据库须先经过 v2.0.10。API 协议保持 2、数据库 schema 保持 3。开始写入绑定记录身份的新密文后，二进制回退使用 v2.1.30，并保留原密钥。

v2.1.28 将 macOS 桌面端全面重构为原生 Swift 6（SwiftUI + AppKit）与 Rust 静态库（`agenthub-ffi`）架构，彻底退役 Tauri、WKWebView、前端 Node／pnpm 依赖与 Rust 中的 `objc2` 胶水；核心对话阅读列采用原生 AppKit 表格与显式 TextKit 1 文本视图渲染，支持增量行高缓存、代码块与宽表格纵向滚轮穿透、距顶 `200pt` 反向分页像素锚点锁定及自绘右键操作菜单，无缝沿用既有配置、数据库、系统钥匙串与更新签名体系。

## 特色亮点

| 核心维度 | 架构设计与特色能力 |
| --- | --- |
| **七大平台统一会话中枢** | 原生纳管 Codex、Claude Code、Grok Build、Grok Bot（本机 `.blob`／`.kblob` 近期缓存只读）、Antigravity（桌面端与 `agy` CLI 双目录统一纳管）、DeepSeek Harness 与 Pi（JSONL 会话树活动分支）；支持跨平台「工作区」分组总览、`⌘F` 跨会话／单线程检索（上限 200 条）、一键复制线程 ID 与最优交接路径、本机 `在 Finder 中显示`（`⌘⇧R`）及 Codex／Grok Plan Markdown 导出。 |
| **无框流式排版与有界内存读取** | 保持文本与工具调用原始时序，同一回合连续思考与命令执行自动收敛为单行 `<details>` 披露块；距顶部 `200px` 无感反向分页并严格锁定可见消息像素偏移；共享 32 MiB／64 项历史缓存、300 秒空闲释放与 K／M／G 三级体积徽章（`< 100 MiB` 绿、`100–300 MiB` 琥珀、`>= 300 MiB` 红）。 |
| **可折叠 Probe 控制台与六平台实时 Hooks** | 默认展开 GitHub CI（`260pt` 有界内部滚动＋边界滚轮透传）、常驻「通知配置」（主控与平台总开关＋内联事件细项胶囊，高级设置默认收起）、紧凑 Bark 与 Hooks／宿主接入（六平台合一），其余实时态势、最近事件与执行记录默认收起为 `48pt` 摘要披露卡（新异常自动展开一次），支持分面板独立局部保存，实时回调（`<1 秒`）与 Probe 轮询（已装有效 Hook 的平台降为对账）共享 SQLite 原子幂等去重。 |
| **GitHub CI 双通道监控与 Bot 过滤** | 自动发现所选机器活跃 `gh` 账号名下公开、私有与 fork 仓库的最新运行；支持**按仓库持久化筛选**与**默认过滤 Bot 提交的工作流运行**（自动识别 `dependabot[bot]`、`renovate[bot]`、`github-actions[bot]` 及对应分支），将成功、失败和超时精准推送至 Bark 与 macOS 系统通知。 |
| **纵深防御清理与零端口 SSH 远端** | 覆盖六大平台七大清理作用域，执行端独立重算目标集、核验预览指纹交集、检查运行锁与子代理闭包并隔离符号链接；远端 Linux 通过常驻 SSH `rpc-stdio` 直连私有 Unix 套接字，无需开放 HTTP 端口、API Key 或反向代理。 |

## 核心能力

- **多平台子智能体只读查看**：Codex 与 Antigravity 支持顶栏子智能体状态汇总、内联委派卡片、多级抽屉（`L0 -> L1 -> L2`）下钻与已核验父链附件读取；Claude 在主会话内打开“本会话子智能体”浏览已保存文本、工具调用和结果（状态显示未知，附件仅显示名称）。本机与远程共用入口，旧服务升级后显示对应入口。

- **统一阅读与检索**：浏览 Codex、Claude Code、Grok Build、Grok Bot、Antigravity、DeepSeek Harness 与 Pi；`⌘F` 搜索当前线程或当前 Provider，支持历史分页与原生消息定位。达到 200 条结果后停止后续读取，当前线程不受最近列表数量限制。
- **Grok Bot 近期缓存**：本机独立入口只读当前账户的 `.blob`／`.kblob`；复制实际存在的线程缓存路径，未缓存线程仍保留列表项并禁用路径动作。不提供改名、归档、删除或发送，也不承诺完整云端历史。
- **Pi 会话与受管扩展**：读取 `~/.pi/agent/sessions`（可由 `PI_CODING_AGENT_SESSION_DIR` 或 `PI_CODING_AGENT_DIR` 改位置；`settings.json` 的 `sessionDir` 与 `--session-dir` 指向的目录不会被发现）的 JSONL 会话树，呈现当前活动分支的原始历史，支持分页、搜索、时间线与用户消息图片；同一文件的其他分支不可浏览，v1／v2 旧格式不能改名（删除与清理不受格式限制）。改名追加 pi 原生的 `session_info` 记录，与 pi 自身的改名一致。改名、删除与「Pi 空残余会话」清理只在确认该会话未被任何 pi 进程打开时可用，不提供归档。在 Probe 为本机或远程机器安装受管扩展 `extensions/agenthub-status.ts` 后，可获得准确的运行状态以及需要回复／需要授权通知；未安装时只有按文件静止推断的完成／失败通知，且同一目录有 pi 运行时，未能确认的会话不能改名或删除。AgentHub 只读写 `sessions` 与 `extensions` 两个目录，不接触 pi 的凭据文件。
- **无框流式排版与过程折叠**：保持文本与工具调用的原始时序；同一回合内连续的思考、过渡说明与命令／工具执行自动收敛为单行轻量披露块（`<details>`），最终答复独立清晰展示；`AGENTS.md`、环境与自动上下文默认合并为单行“上下文”入口，搜索命中时自动展开对应折叠块并保留用户手动展开状态。
- **最优交接路径与一键定位**：六大平台统一提供复制线程 ID、复制最优交接文件路径（Codex 明文／归档／`.jsonl.zst` rollout、Claude 主 JSONL、Grok `chat_history.jsonl` 优先、Antigravity 纯文本转录优先、DSH 明文／`.zstd` 日志、Pi 会话 JSONL）、本机 `在 Finder 中显示`（`⌘⇧R`）、复制助手纯净 Markdown 回复，以及 Codex／Grok Plan Markdown 导出。
- **访达风格多选与底部归档抽屉**：六大平台共用 `⌘` 单击切换、`Shift` 连续区间追加、`⌘A` 全选、`Escape` 清空、`⌘⌫` 批量删除及右键上下文菜单；双击或按 `F2` 行内改名。Codex、Antigravity 与 DSH 在列表底部提供按需加载的可折叠「已归档」抽屉，支持单条或批量归档、恢复与包含已核验子代理闭包的永久删除。
- **可折叠 Probe 控制台与六平台 Hooks／Host 接入**：Probe 默认展开核心配置面板——GitHub CI（`260pt` 有界内部滚动与首尾滚轮透传）、常驻「通知配置」（全局主控、各平台总开关与内联完成／需回复／需授权／失败胶囊开关，高级设置默认收起）、紧凑 Bark 与「Hooks 与宿主接入」（本机与远程 Linux 均可操作：Codex `~/.codex/hooks.json`、Claude Code `~/.claude/settings.json`、Grok Build `~/.grok/hooks/agenthub.json`、Antigravity `~/.gemini/config/hooks.json` 行内安装／修复／移除，Pi `~/.pi/agent/extensions/agenthub-status.ts` 受管扩展行内安装／移除，DSH 原生 `session.lock` + `.zstd` 流直连），并将全平台实时态势、最近事件、执行记录收敛为默认收起的 `48pt` 摘要披露卡；支持分面板独立局部保存与新异常单次自动展开，实时事件与增量轮询共享 SQLite 原子幂等去重。
- **GitHub CI 监控、仓库筛选与 Bot 过滤**：Probe 顶部展示所选机器当前 `github.com` 活跃 `gh` 账号的 CI；有符合筛选条件的未结束运行时每 5 秒、空闲时每 60 秒读取该仓库首页 10 条，每 10 分钟刷新公开、私有及 fork 仓库目录，筛选后最多展示 20 条。支持持久化筛选指定仓库（`github_ci_repositories`）并默认开启「过滤 Bot」（`github_ci_filter_bots = true`，自动排除 `dependabot[bot]`、`renovate[bot]`、`github-actions[bot]` 等自动化运行，避免刷屏）。Mac 每 5 秒读取当前机器缓存并采用来源机器的筛选设置。监控默认关闭，开启后成功、失败和超时发往已启用的 Bark 与获准的 Mac 系统通知，点击可打开对应 GitHub 运行。首次观察、重新启用、切号及切换过滤条件不补发历史结果；关闭 CI 时仅显示缓存，手动刷新不会查询新结果。
- **全平台线程清理与严格执行端防护**：「设置 → 更新与维护 → 全平台线程清理」覆盖六大平台七大清理作用域（Codex 已归档、Codex 隐藏线程、Antigravity 已归档与孤立子会话、DSH 已归档、Claude Code 空／闲置会话、Grok 空／闲置会话、Pi 空残余会话），支持流式分批扫描、100 条分页候选预览与按分类勾选清理。
- **Codex 账号隔离解除**：Codex 0.168 起只向创建账号显示带 `account_scoped` 标记的会话，切换账号后其余会话从 Codex 的历史与 resume 列表消失。「设置 → 更新与维护 → Codex 账号隔离」检查带标记的会话并在一次确认后解除：只把会话文件首行的标记替换为等长空白，内容、创建者身份和文件长度不变，不读取 Codex 凭据，本机与远程机器通用。开启「回合结束后自动解除」后，已安装的 Codex Stop Hook 在回合结束时处理新会话。
- **多台命名远程机器管理**：「设置 → 远程连接」支持添加、编辑、切换与移除多台自定义名称的远程主机；直接选择本机 OpenSSH 配置及 Include 中保存的 Host，复用密钥、ssh-agent 与跳板配置，并支持「安装并连接」同版本服务。切换机器隔离缓存、分页及迟到响应；已受理后台任务继续执行，不阻止切换。

所有模型推理与工具执行始终由各 Agent 原生程序完成；AgentHub 不捆绑模型运行环境，也不改写未知格式的原生会话文件。

在「设置 → 远程连接」选择 Host，可确认一次后「删除 SSH 配置」：移除该别名在用户配置及 Include 中的显式定义与对应连接记录，其他别名、密钥和服务器数据保留；系统配置不能删除。删除当前连接后返回本机。断线恢复沿用当前机器、页面和阅读位置，读取最多自动重试一次，写操作不重放。

## 阅读、分页与体积统计

- **双向无感分页与锚点保持**：各 Provider 主会话与 Codex 子智能体详情均支持上滚至距顶部 `200px` 时自动加载较早历史分页，轮询、追加消息与展开工具组时严格保持当前可见消息像素偏移，不跳回底部。
- **有界内存与读取复用**：按文件身份及修改信息复用未变化的列表和历史。Grok Bot、Antigravity、DSH 与 Pi 共享最多 **32 MiB／64 项**历史缓存，DSH 与 Pi 摘要各按 **8 MiB／2000 项**淘汰旧项；超过预算仍正常读取。Antigravity 运行中会话继续读取原生状态，文件替换、截断或修改会使缓存失效。详情、Claude 摘要与 Codex 问答缓存共用 **300 秒（5 分钟）**空闲释放入口，服务端和 Mac App 现有后台循环均执行回收；Codex 异步问答按追加增量解析，再次访问已回收缓存时按原生数据重建。窗口隐藏时前端暂停常规轮询，恢复可见时立即刷新。
- **线程体积分级（K／M／G）**：六大平台会话卡片右侧以等宽数字展示实际字节大小，按统一阈值着色：**`< 100 MiB` 绿色**、**`100 MiB – 300 MiB` 琥珀色**、**`>= 300 MiB` 红色**；未知或后台统计中显示灰色 `—`，部分下限结果标 `≥`。统计仅涵盖已确认归属的 rollout、会话 JSONL、专属子目录与压缩日志，不计入项目代码工作目录，也不跟随符号链接。

## 会话删除与全平台清理安全边界

会话列表的直接删除与「更新与维护 → 全平台线程清理」保留各自已有校验，执行范围以确认请求为准：

1. **固定确认范围**：Codex、Antigravity 与 DSH 只删除提交的根 ID 和后代 ID，执行时复核后代归属，不纳入预览后新增的子会话。统一清理另按预览指纹与最新允许集求交集。
2. **保留平台写入边界**：Antigravity 检查所选会话的运行状态与离线占用锁；DSH 归档、恢复与删除须退出对应宿主，并检查所选会话锁。Pi 的改名、删除与空会话清理只在确认会话未被任何 pi 进程打开时执行，占用不明同样阻止。Codex、Claude 与 Grok 的直接删除不因正文读取或活动状态额外设限。
3. **逐项报告结果**：直接批量操作保留每项成功、失败及残留；Antigravity／DSH 单项子树失败时停止该子树后续删除，统一清理沿用首错即停规则。已成功项目不因其他项目失败回滚。
4. **专属范围与符号链接隔离**：仅清理确认归属的会话文件、专属旁路并更新共享索引；符号链接只删除链接本身，不沿链接删除外部文件。

## Probe 通知探针与六平台 Hooks

Probe 仅保留控件、状态、错误、事件数据和确认对象；「全平台实时态势」继续显示现有聚合结果，前端最多显示 12 条。

Bark 通知统一采用 `Provider｜状态｜线程标题` 格式（状态涵盖：`完成`、`需要回复`、`需要授权`、`失败`），正文提炼最多 4 个非空行、300 个 Unicode 字符的纯净摘要，剥离 Markdown、代码块、工具输出与内部元数据。

- **平台通知开关**：Probe 独立控制各 Provider 总开关与事件细项；Grok Bot 默认关闭，开启后在本机按 send-message 文字／附件消息及待回复／待授权请求提醒，沿用消息游标、启用基线和去重。提醒按消息识别，不保证整轮任务彻底结束；会话阅读与原生交互展示保持。Antigravity 与 Pi 通知在本机 macOS 与远端 Linux 同步生效（Pi 默认关闭）；Grok Bot 与 DSH 通知仅本机生效。
- **Hook 安装与轮询对账**：Claude Code、Grok Build、Antigravity 的 Hook 与 Pi 扩展都可在 Probe 对本机或远程 Linux 机器安装／移除，均需确认，请求不带路径。远程服务须与运行代理的账号相同，账号不符时拒绝并说明原因；服务启动时尚不存在的 `~/.claude`、`~/.grok`、`~/.gemini/config` 须由服务账号建立后重启服务。连接缺少 `provider_hooks` 能力的旧服务时，Hook 行只读并提示升级。已安装且有效的 Hook 让该平台改为 Hook 即时通知加对账扫描，对账间隔为 `max(poll_seconds, 300)` 秒；对账若补到 Hook 漏掉的事件，该平台在本次服务运行期间退回每轮轮询。Claude 设置的 `disableAllHooks` 为 true，或其他工具覆写设置使 AgentHub 条目消失时，显示未安装并恢复每轮轮询。Codex（审批没有 Hook）、Antigravity（提问与授权等待没有 Hook）、DSH 与 Grok Bot 照旧每轮轮询。
- **四平台实时 Hooks、Pi 受管扩展与 DSH 原生流**：
  - **Codex**：管理 `~/.codex/hooks.json` 的 Stop Hook，并保留逐问题识别与去重；
  - **Claude Code**：管理 `~/.claude/settings.json` 的 `Stop`、`Notification`、`StopFailure` Hooks，以及只观察的 `PermissionRequest`：计划待批准（`ExitPlanMode`）与提问（`AskUserQuestion`）立即推送「需要回复」，其他工具授权仍由 `Notification` 在约 6 秒无操作后提醒；
  - **Grok Build**：管理 `~/.grok/hooks/agenthub.json`，完成、失败与待回复以 `<1 秒` 实时回调送达，轮询降为对账兜底。Claude 与 Grok 的 Hook 命令都是单一 shell 字符串：旧版写入的 `args` 形式 Grok 不执行、从未生效（Grok 也会执行 Claude 设置中的 Hook），升级后在安装或服务启动时自动迁移；
  - **Antigravity**：管理 `~/.gemini/config/hooks.json` 中 `"agenthub"` 命名空间的 `Stop` Hook（立即返回 `{"decision":"allow"}` 不阻塞 IDE），实现回合结束瞬间实时推送，并与每轮原生 Language Server 轮询共享去重；
  - **Pi**：管理受管扩展 `~/.pi/agent/extensions/agenthub-status.ts`（内容与路径固定，本机与远端 Linux 均可在 Probe 安装／移除），由它登记运行状态与未结束的提问／授权对话框；完成／失败绑定 pi 的最终空闲事件 `agent_settled`，不把自动重试前的中间结束当作终态。本机与远端都在该事件与对话框出现时即时唤醒一次针对该会话的扫描；扩展未更新或未 `/reload` 的 pi 按轮询发现，两次轮询之间开启又关闭的对话框不通知；新会话发出第一条消息前弹出的对话框也不通知；
  - **DeepSeek Harness**：直接通过原生 `session.lock` 与 `.zstd`／v4 JSONL 增量流及 `turn/end` 精确结算，无需外部 Hook 文件即可零侵入实时监测。
- **安全校验与有限重试**：Bark 仅允许 HTTPS 服务或 HTTP 本机回环地址；临时网络故障按既有退避策略有限重试，升级和重启保留已有队列与未确认分段。首次启用或重新启用建立基线，不补发此前历史通知。
- **正文与去重保留**：待发正文加密保存，终态清除正文副本；保留期清理仍保护当前游标需要的去重身份，避免旧完成事件重新发送。桌面端首次运行生成独立密钥，已有配置或密钥异常会明确报错并保留数据。

## 运行与部署

### 本机 macOS App

下载安装 `AgentHub-<版本>-darwin-arm64.dmg`（应用包名 `AgentHub.app`，Bundle ID 保持 `com.lich13.agenthub` 以无缝沿用既有配置、数据库与系统钥匙串）。本机安装脚本会自动退出运行中的旧实例、原地替换 `/Applications/AgentHub.app` 并校验签名与版本号。

### 远程 Linux SSH 服务

在「设置 → 远程连接」选择本机已保存的 SSH Host，按服务器权限选择「使用 sudo」，然后「保存并连接」或「安装并连接」。需要密码、首次主机确认或密钥交互时，先在终端完成认证。App 不复制私钥或保存 SSH 密码，不修改 sudoers。

桌面通过常驻 SSH 通道运行固定的 `agenthub-webd rpc-stdio`，转发至服务端私有 Unix 套接字；通知和后台任务由常驻服务继续执行。断线后由下一次刷新或请求自动重连，保持当前机器和阅读位置；读取最多自动重试一次，写操作不会重放。Linux 不再监听管理 HTTP 端口，也不需要管理员 API Key 或反向代理。

安装入口下载与 App 同版本的正式签名服务包。Ubuntu/Debian x86_64 自动补齐必要依赖，其他 Linux x86_64 须已有 systemd 和依赖。命令行部署仍可使用仓库外的连接参数：

```bash
bash scripts/deploy-cloud.sh SSH_HOST ./dist/agenthub-webd-linux-x86_64.tar.gz
```

升级须先部署服务，再安装 App。旧 HTTP/Nginx、目录、配置及桌面钥匙串迁移须先由 v2.1.0 完成；本版保留正常安装回退、健康检查、现用密钥和用户数据。完整步骤见[云端部署手册](docs/cloud-deploy-runbook.md)。

## 发布资产

当前源码版本为 **2.1.46**；[查看 GitHub Releases](https://github.com/lich13/agenthub/releases)。每次正式发布包含八项资产：

- `AgentHub-<version>-darwin-arm64.dmg` 与 `.dmg.sha256`；
- `agenthub-darwin-arm64.tar.gz` 与 `.tar.gz.sig`（macOS 应用内更新归档与 Minisign 签名）；
- 仅包含 `darwin-aarch64` 平台映射的 `latest.json`；
- `agenthub-webd-linux-x86_64.tar.gz`、`.tar.gz.sha256` 与 `.tar.gz.sig`。

## 开发

```bash
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
MACOSX_DEPLOYMENT_TARGET=12.0 cargo build -p agenthub-ffi --target aarch64-apple-darwin --release --locked
swift build --package-path macos -c debug
swift build --package-path macos -c release -Xswiftc -O -Xswiftc -whole-module-optimization
AGENTHUB_RENDER_TESTS=1 swift test --package-path macos
node scripts/check-wire-types.mjs
node --test scripts/test-wire-types.mjs
node scripts/check-parity-vectors.mjs
bash scripts/test-install-script.sh
python3 scripts/check-versions.py
python3 scripts/check-workspaces.py
python3 scripts/test-install-safety.py
python3 scripts/test-install-signatures.py
python3 scripts/test-privacy-check.py
python3 scripts/test-check-versions.py
python3 scripts/test-check-workspaces.py
node --test scripts/test-security-audit.mjs
python3 scripts/privacy-check.py --git-objects
git diff --check
```

所有单元、集成与离屏视图渲染测试均在独立的临时沙箱目录（`TempDir`）中运行，绝不读写或删除宿主机真实用户会话。GitHub Actions CI 覆盖 Linux 后端与契约检查、Cargo 安全审计及 macOS Swift 6 编译与离屏渲染回归。

## 当前文档

- [README.en.md](README.en.md)：英文版项目说明（English Documentation）。
- [AGENTS.md](AGENTS.md)：协作、安全与交付规范。
- [DESIGN.md](DESIGN.md)：三层表面、组件与交互设计规范。
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)：模块边界、缓存预算与线协议契约。
- [docs/cloud-deploy-runbook.md](docs/cloud-deploy-runbook.md)：Linux SSH 服务部署、升级与回滚手册。
- [docs/progress/MASTER.md](docs/progress/MASTER.md)：维护者版本演进与已验证证据。
