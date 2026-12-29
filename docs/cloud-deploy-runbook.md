# Linux SSH 部署手册

AgentHub 的 Linux 版本通过 SSH 和私有 Unix 套接字提供业务 RPC 与健康检查，不监听管理 HTTP 端口。它不提供网页、登录页或静态资源，也不会安装 Claude Code 或 Linux 桌面 App。

部署时从仓库外显式提供 SSH Host 和归档路径。主机地址、凭据、用户会话和配置不写入 Git。

服务可由 root 或普通账号运行。root 运行时，默认 Linux 配置及 systemd 写入白名单假设宿主普通用户为 `ubuntu`，并保留 root 与 ubuntu 的既有会话根；普通账号运行时只使用该账号 home 下的会话根，不读取其他账号的数据。其他布局沿用 Provider 环境变量与 Codex home 配置；写入范围限制在 Provider 数据根（DSH 与 Pi 只到其下的指定子目录），不开放整个用户 home。

## 服务与隔离

- 程序：`/usr/local/bin/agenthub-webd`
- systemd 单元：`/etc/systemd/system/agenthub-webd.service`
- 配置：`/etc/agenthub-webd/config.toml` 和 `/etc/agenthub-webd/env`
- 数据：`/var/lib/agenthub-webd/`
- 日志：`/var/log/agenthub-webd/`
- 通信：`/run/agenthub-webd/rpc.sock`，systemd 运行目录 0700、套接字 0600；固定 `rpc-stdio` 代理只转发通信

保留 `ProtectSystem=full`、`ProtectHome=read-only`、`NoNewPrivileges=true` 和 `PrivateTmp=true`。Grok／Claude／Antigravity／DSH 数据根使用可选的 `ReadWritePaths`，覆盖主会话、旁路、共享索引及原子替换所需的父目录；Antigravity Hook 所在的 `~/.gemini/config` 另行开放。受管 Hook 文件（Claude `settings.json`、Grok `hooks/agenthub.json`、Antigravity `hooks.json`）可写，凭据与其余配置文件使用可选的 `ReadOnlyPaths`：Claude `.credentials.json`、`.claude.json`、`settings.local.json`，Grok 凭据与配置，Antigravity CLI `settings.json`，以及 `~/.gemini/config/config.json` 与 `mcp_config.json`。只开放 sessions／projects 或单个索引文件不能支持完整删除。Pi 没有共享索引，只开放 agent 目录下的 `sessions` 与 `extensions`（默认 `~/.pi/agent/sessions` 和 `~/.pi/agent/extensions`），不开放存放 `auth.json` 的 agent 目录本身，因此没有对应的 `ReadOnlyPaths`。自定义根从 `GROK_HOME`、`CLAUDE_CONFIG_DIR`、`ANTIGRAVITY_HOME`、`ANTIGRAVITY_CLI_HOME`、`DSH_HOME`、`PI_CODING_AGENT_DIR`（取其下 `extensions`；未设置 `PI_CODING_AGENT_SESSION_DIR` 时另取 `sessions`，设置时会话目录只认后者，与 pi 一致）、`PI_CODING_AGENT_SESSION_DIR`、`CODEX_HOME` 和配置中的 `codex.home` 生成；新增目录或修改根配置后，重新运行安装器生成 drop-in、执行 `daemon-reload` 并重启服务。

可选的 `ReadWritePaths` 只在服务启动时对已存在的目录生效。Pi 的 `sessions` 或 `extensions`，以及 Hook 所在的 `~/.claude`、`~/.grok`、`~/.gemini/config`，在服务启动时不存在的话，之后即使建立也仍是只读：由服务账号先建立目录（例如 `mkdir -p ~/.pi/agent/sessions ~/.pi/agent/extensions` 或 `mkdir -p ~/.grok ~/.gemini/config`），再重启 `agenthub-webd`（账号实例重启 `agenthub-webd@<账号>`），改名、删除、空会话清理、扩展与 Hook 安装才能写入；读取不受影响。遇到这种情况，安装会提示由服务账号建立目录后重启服务。

Grok 原生 leader 使用 `/var/lib/agenthub-webd/grok-leader.sock`。凭据和 Provider 配置保持隔离，原生管理操作需要在服务命名空间中可见的工作目录。

## 服务账号与同机多账号实例

安装器按 `--user NAME`、现有单元的有效 `User=`、`root` 的顺序确定服务账号，按该账号生成主单元，并把配置、数据、日志目录及 `env` 的属主设为该账号；升级不会把已改用普通账号的服务改回 root。普通账号运行的服务只读取本账号的会话：Provider 根只在本账号 home 下发现，进程登记只核对本账号的进程。Hook 与 Pi 扩展写入服务账号自己的 Provider 目录，只对以同一账号运行的代理生效；代理以普通账号运行时，用该账号运行主服务或账号实例。已存在的 `~/.claude`、`~/.grok`、`~/.gemini/config` 属主不是服务账号时，安装被拒绝并说明原因。

同一台主机可为其他账号各运行一个实例 `agenthub-webd@<账号>.service`，模板为 `/etc/systemd/system/agenthub-webd@.service`，隔离选项与主单元相同，各实例使用自己的路径：

- 配置：`/etc/agenthub-webd-<账号>/config.toml` 和 `/etc/agenthub-webd-<账号>/env`
- 数据：`/var/lib/agenthub-webd-<账号>/`
- 日志：`/var/log/agenthub-webd-<账号>/`
- 通信：`/run/agenthub-webd-<账号>/rpc.sock`

`rpc-stdio` 与 `health` 按调用账号查找自己的实例套接字，存在则连接，否则连接默认套接字。实例账号在 App 中用自己的 SSH 登录直接连接，不勾选 useSudo；主实例账号与 `sudo -n` 连接主实例。

新增实例由 root 一次性完成：建立上述三个目录并把属主设为该账号（0700），从服务包的 `config.example.toml` 和 `env.example` 生成 `config.toml` 与 `env`（0600，`AGENTHUB_SECRET_KEY` 使用该实例自己的随机密钥），在 `config.toml` 的 `[paths]` 中把 `data_dir`、`db_path`、`log_dir` 指向该实例自己的目录，然后执行 `systemctl enable --now agenthub-webd@<账号>`。此后每次安装或部署会为运行中的实例生成 Provider 写入白名单 drop-in，随主服务一并重启，并以各自账号执行健康检查；任一实例失败按整体回滚，并重启同一批实例。安装器不会建立新实例；模板假设账号 home 为 `/home/<账号>`，其他位置需自行添加 drop-in。

普通账号运行的服务没有 App 内「远程服务更新」和「清理备份」所需的 root 权限，这两项会以作业失败结束；此类主机统一使用命令行部署。

## 安装与升级

发布页提供八项资产：macOS ARM64 DMG、校验文件、updater 压缩包及签名、`latest.json`，以及 Linux x86_64 `webd` 服务包、校验文件和分离签名。`latest.json` 的平台键为 `darwin-aarch64`，文件名中的 `darwin-arm64` 表示同一架构；Linux 服务包不能用于桌面 updater。

在 App「设置 → 远程连接」选择本机 OpenSSH 配置及 Include 中保存的 Host，按权限选择 useSudo，然后「安装并连接」。引导脚本随 App 提供，下载同版本正式服务包并以内置可信公钥验签。Ubuntu/Debian x86_64 在缺少依赖时尝试通过发行版软件源安装 curl、python3、Minisign 等包；其他 Linux x86_64 需要已有 systemd 和依赖。所有发行版均需另行保证 Python 为 3.11 或更新版本，Ubuntu/Debian 默认 python3 包也可能不满足要求；低版本会在依赖阶段停止安装。服务包沿用正式 Linux 构建环境的运行库要求。

SSH 复用现有密钥、agent 与跳板配置，不复制私钥或保存密码。需要主机确认或交互认证时先在终端完成；useSudo 使用 `sudo -n`，不改 sudoers。已有服务可直接「保存并连接」，断线后由下一次刷新或请求自动恢复，也可使用「重新连接」；未确认写操作不能自动重放。

命令行部署客户端和服务器需已有 Minisign，归档旁保留同名 .sha256 和 .sig，验签信任根来自已核验仓库或预装文件。使用明确的外部参数：

```bash
bash scripts/deploy-cloud.sh SSH_HOST ./dist/agenthub-webd-linux-x86_64.tar.gz
```

部署已发布版本时可另设 `AGENTHUB_RELEASE_URL` 为该服务包在 GitHub Release 的下载地址（版本须与归档一致）：服务器先自行下载，失败时再从本机上传；两种方式都在服务器上按本机已验签归档的 SHA-256 核对后才安装。

v2.1.46 支持新安装及已由 v2.1.0 完成迁移的配置。更早版本先升级至 v2.1.0；早于 schema 3 的数据库须先经过 v2.0.10。协议保持 2、数据库 schema 保持 3。先升级服务再升级 App；保留安装回退、健康检查、现用密钥和通知队列，不再执行 HTTP/Nginx、旧目录或旧配置迁移。

## 更新与回滚

v2.1.31 开始写入绑定记录身份的新密文。需要回退时，部署 v2.1.30 的 webd 和 Mac App，保留现有数据库、附件索引和密钥。v2.1.30 可以读取两种格式。

App 的“更新与维护”页面在本机目标显示“本机 App 更新”，在远程目标显示“远程服务更新”。两者使用各自的更新接口和状态缓存；切换机器不会复用另一台机器的结果。

服务器更新在受保护的常驻服务外启动短时 root unit，写入完成并记录成功后再安排服务重启。在线更新验证 SHA-256 与分离签名，核对签名版本、平台及包布局；部署校验本地与远端传输内容，安全解包并原子替换程序；普通安装失败恢复本轮替换文件，不回滚业务数据库或原生会话。异步重启调度成功不等于新进程已启动，仍需检查服务与套接字健康。安全机制见[构建、CI 与发布](ARCHITECTURE.md#构建ci-与发布)。

不再使用 listen 或反向代理配置。更新任务直接使用现行固定命令常量，不再维护旧 Codex 包装脚本或配置命令字段。Bark HTTPS 私网或无效目标不能继续投递，也不会替换成默认服务；HTTP 回环仍可用于隔离测试。具体地址边界见[架构说明](ARCHITECTURE.md#远程连接与认证)。

## 部署后检查

```bash
sudo /usr/local/bin/agenthub-webd --version
sudo systemctl is-active agenthub-webd
sudo /usr/local/bin/agenthub-webd health
```

预期结果：版本为本次标签版本、服务为 `active`、健康命令输出 `ok`。旧 HTTP 入口不再提供管理能力。

有账号实例的主机逐个检查，并确认主单元的服务账号没有变化：

```bash
systemctl show -p User --value agenthub-webd.service
sudo systemctl is-active 'agenthub-webd@<账号>'
sudo runuser -u <账号> -- /usr/local/bin/agenthub-webd health
```

在正式 App 中验证远程连接、会话读取、搜索、附件按需读取、路径复制、Plan 本地保存和用户指令时间线短线。没有原生 Claude 会话的机器显示空状态；空会话仍可读取并进入删除定位流程。未安装 pi 或没有 Pi 会话的机器，Pi 页同样显示空状态而不是错误。

## 原生数据边界

Claude Code 从 CLAUDE_CONFIG_DIR/projects 或用户配置目录读取已有 JSONL。改名保留身份、版本和占用判断，删除按项目相对路径及文件名定位，覆盖专属目录、file-history 等旁路和共享索引对应记录。普通历史的读取失败、活动登记或未知版本不阻止删除。列表右键删除并确认、多选删除及统一清理都走同一后端入口：若匹配原生后台记录，先由来源机器已有的 `claude rm` 完成后台清理；CLI 缺失、不支持、拒绝或超时时保留历史。帮助检查最多 5 秒，单次 rm 最多 30 秒；超时只回收本次 helper，不自动重放，不额外终止原生会话。没有后台记录时不要求 CLI；原生进程仍可能重建历史。Grok 和 Codex 同样只操作当前机器的原生数据根。

Codex 删除直接处理确认的目标和原生后代，不依赖本机原生 helper。覆盖普通／归档 rollout、压缩副本、旁路、状态和分页历史数据库及名称索引；外部引用不阻止执行，也不扩大目标。文件系统或数据库失败逐项报告，其他目标继续。API 协议保持 2，先升级服务再安装 App。

Pi 的会话目录按 `PI_CODING_AGENT_SESSION_DIR`、`PI_CODING_AGENT_DIR/sessions`、`~/.pi/agent/sessions` 的顺序确定，只认服务环境变量与默认目录，`settings.json` 的 `sessionDir` 和 `--session-dir` 指向的位置不会被发现。服务只写 `sessions`（改名追加 `session_info`、删除与空会话清理）和 `extensions`（受管扩展 `agenthub-status.ts`），对扩展写出的 `agenthub-status/` 状态登记只读，不读取 `auth.json`。只呈现会话的活动分支，v1／v2 旧格式会话不能改名，删除与清理照常。改名、删除与清理只在确认会话未被任何 pi 进程打开时执行；同一工作目录下有未登记的 pi 进程时，未能确认的会话按占用不明处理并阻止这些操作，未登记的 pi 以 `--session <路径>` 打开其他目录的会话则无法识别。

Pi 受管扩展在 App 的 Probe 页对所选机器明确安装或移除，路径与内容固定；部署服务和安装 App 都不自动安装。服务升级后启动时会重写未被用户改动的旧版受管文件，改动过的文件保留并显示未安装；已在运行的 pi 须 `/reload` 才载入新版扩展。扩展在完成与对话框出现时以 `pi-hook <会话 ID>` 唤醒服务，只扫描该会话；所有存活登记都带唤醒标记且没有未登记的 pi 进程时，Pi 的轮询降为对账扫描。仍运行旧扩展（登记不带唤醒标记）的 pi 由 Probe 轮询（`poll_seconds`，5–3600 秒）发现，两次轮询之间开启又关闭的对话框不通知。新会话发出第一条消息前（pi 尚未建立会话文件）弹出的对话框不通知。没有扩展登记的 pi（未安装、`--no-extensions`、其他 `--agent-dir`，或安装前已在运行且未 `/reload`）只有按文件静止推断的完成／失败通知，并带宽限延迟。

Claude Code、Grok Build 与 Antigravity 的 Hook 在 App 的 Probe 页对所选机器（本机或远端 Linux）明确安装或移除，部署服务和安装 App 都不自动启用。服务可写 Claude `settings.json`、Grok `hooks/agenthub.json` 与 `~/.gemini/config/hooks.json`，其余凭据与配置保持只读；安装前核对账号，见[服务账号与同机多账号实例](#服务账号与同机多账号实例)。缺少 `provider_hooks` 能力的旧服务在 App 中只显示 Hook 状态并提示先升级服务。服务升级后启动时把旧版 exec 形式（带 `args`）的受管条目迁移为单一 shell 命令，只改能核实归属的条目；Grok 从未执行过旧格式，迁移后 Grok 的 Hook 才开始生效。已装且有效的 Hook 使该 Provider 的轮询降为对账扫描，间隔 `max(poll_seconds, 300)` 秒；对账补到 Hook 漏掉的事件时，该 Provider 在本次服务运行期间退回每轮扫描，日志记一条警告。`disableAllHooks` 为 true，或 Orca 等工具覆写设置使 AgentHub 条目消失时，显示未安装并恢复每轮扫描。Hook 失效且在对账间隔内开始新回合时，旧回合的通知可能漏掉。会话仍有后台命令时完成通知先暂缓，规则见[后台命令与暂缓完成](ARCHITECTURE.md#后台命令与暂缓完成)；未暂缓过的 Claude 有效旧完成可跨回合补发；Bark 新事件使用单条摘要，旧队列保留内容和分段确认。默认开关、启用基线、成功去重、凭据及 Codex 逐问题提醒保持。

Claude 过程折叠仅在本机详情显示：同一原生回合的思考、明确的过程说明和工具活动按原顺序收起，最终答复单独显示。旧服务缺少阶段字段时采用保守展示；过程折叠状态按机器、会话和回合身份保存在内存中，不写入会话或远端服务。

关闭桌面 App 后两台机器继续独立监测；停止远程服务会同时停止该服务内的远程监测。清理只针对本次部署产生的暂存文件；不要删除用户会话、凭据、Keychain 项或与 AgentHub 无关的服务文件。

## 上下文与时间线兼容

1.2.21 的可选 contextBlocks、timeline 和较新页游标仍使用 API 协议 2；旧客户端忽略新增字段，新客户端连接旧服务时本地整理原始包装并保留逐页加载。先升级服务才能在远程使用完整时间线索引和有界跳转。升级不改写原生记录，也不新增客户端文件路径权限。

本机 Codex 桌面连接对话（`codex.desktop.*` / `codex_desktop`）已退役，全部会话统一为只读阅读与受控管理动作。存量升级数据库中的 `codex_desktop_submissions` 表、遗留 `<db>.desktop-attachments/` 目录及既有 Keychain 条目保持原样不删除，可直接完整回退至 v2.1.30；`v2.1.38+` 全新创建的数据库仍建立当前 schema 3 但不再创建 `codex_desktop_submissions` 表，若将该全新库直接回退至 v2.1.30，会话阅读、受控管理与通知队列正常可用，旧版本机 Codex 发送队列因缺表不可用。正式发布先升级远程 RPC，再原地替换原 bundle 身份的 macOS App，不保留旧版 App 副本。

## 升级验收

部署或安装时只核对对应提交、资产校验、服务版本、健康状态和 App 启动。以下功能、交互与真实入口项目由用户验收；助手仅在明确要求或定位已证实的硬性故障时执行必要部分。未执行项标记“待用户验收”，不把 fixture 或服务启动视为功能通过。

删除与空会话的验收入口：打开仅元数据的 Claude、仅系统上下文的 Grok 会话，应显示“暂无对话”且删除入口可用。确认删除后核对列表、主文件、专属旁路及对应登记消失。在“更新与维护”确认隐藏扫描分页、停止和重新扫描；加载完整目标后再确认删除。真实删除由用户执行。

- 在包含环境、AGENTS.md 和附件包装的主线程及子线程中，默认应只看到附件、真实请求及一行“上下文”；展开可读原文。搜索真实请求或 AGENTS.md 应定位并展开，自动环境字段不应产生消息命中。
- 打开长线程并悬停、点击最早时间线刻度，检查窄预览、较早/较新分页和返回最新；大量刻度可用滚动及 Home/End 到达。检查机器切换后迟到结果不会出现在新线程。
- 在正式 App 的本机与远程目标验证列表、设置版本、详情、搜索、按需附件、Plan 本地保存、路径与用户指令时间线。SSH 连接或认证失败必须就地显示，不能静默切回本机；SSH 健康检查不能替代正式 App 验收。
- 用长 Codex、Claude、Grok 和子智能体样本检查初始最新定位、连续上滚、加载中继续滚动、工具展开和机器切换；轮询不能丢失历史或重置父线程位置。父线程不追加时仍检查直属子智能体的当前状态。
- 三种 Provider 按 100MiB、300MiB 字节阈值分色；在仓库外独立只读核对实际字节与统计范围。大小统计无需开放工作目录或附件根。旧服务缺字段显示 —，部分结果保留 ≥，不能冒充完整大小。
- `system.capabilities` 保持协议 2，子智能体能力使用 `thread_subagents`。详情及附件只接受原生身份、主线程上下文和有界游标，不能接受任意路径。缺少真实样本时只记录空状态、接口或 fixture 覆盖。
- 用隔离数据检查改名、归档、删除和混合清理；改名与归档保留指纹规则，删除和清理只处理确认的目标集合。保留 Bark、通知状态和 systemd 隔离；不使用用户会话进行破坏性验收。
- 从本机与远程分别发起新的“AgentHub 推送测试”，等待真实作业终态，并核对设备实收。HTTP 与 Bark JSON 同时成功仅表示服务端受理。关闭 App 后 monitor 应继续运行且无额外监听端口。

旧远程钥匙串条目迁移已由 v2.1.0 完成；存量 Keychain 条目保留不动。系统要求授权时只在系统对话框处理。

## 迁移与通知保护

v2.1.0 直接使用 schema 3，不再执行旧开发密钥和明文通知迁移。更早数据库先经过 v2.0.10；旧库被拒绝时保留原数据，不删除队列。桌面与 monitor 共用运行密钥，新环境或空密钥条目生成随机密钥并以 0600 原子替换；现有有效密钥保留，配置错误和实际读取时的解密错误正常返回。服务端使用既有显式配置密钥；存量系统钥匙串条目保持不触碰，不再运行已退役的 Keychain 发送队列。

升级不执行 VACUUM 或空间回收。旧 web、Goal、Pi 与 Gotify 数据迁移由 v2.0.10 完成，原生程序、会话及其他应用数据库不受影响。

Bark 保留成功记录、游标和启用基线，不补发历史失败或未知事件；结果未知仍可能重复提醒。重试参数见[通知与监测](ARCHITECTURE.md#通知与监测)。故障与重启验证使用隔离 HTTP 服务，不能破坏生产网络。

monitor 日志目标使用 `agenthub_webd`，只输出安全分类、状态码、耗时、次数和匿名标识。外部退休服务的卸载属于独立运维操作，需要明确归属；不修改共用 Nginx、TLS 或其他服务。

验收结束关闭本轮预览和转发，仅清理确认归属的下载、测试和部署暂存；保留正式服务、用户数据、连接、凭据与共享缓存。性能收益与实际回收空间分别计量。

Grok Bot 近期缓存与通知仅属于本机桌面。服务端不注册 grokbot.list／grokbot.detail，不扫描 Grok Bot 目录；协议 2 和 schema 3 保持不变。升级后本机 Probe 开关默认关闭，首次启用建立基线，实际 Bark 实收及通过复制路径交接由用户验收。

## GitHub CI

服务以其 systemd 用户的 GitHub CLI 登录为准；SSH 登录用户不代表服务账号。先在服务用户下完成 `gh auth login --hostname github.com`，然后在 App 选择该机器并进入「Probe → GitHub CI」刷新账号。本机与服务端开关均默认关闭，选择一端开启监控并保存，Bark 需已配置及启用。首次开启、重新开启及切号的基线轮跳过全部已完成记录；该轮在途任务以后完成时正常通知。每仓库只取首页 10 条，列表筛选后最多展示 20 条，窗口外旧运行及旧重跑不保证发现。后续成功、失败及超时推送，点击进入 GitHub，关闭后停止待发通知。全部后台监控关闭时，本机首次读取／手动刷新仍可查询，不启动额外守护进程或发送通知；CI 单独开启仍会启动既有监控。

部署不复制 gh 凭据、不切换账号、不启用 CI 监控；正式包与原地升级后仅核对版本、健康及启动，真实 Bark 实收由用户验收。
