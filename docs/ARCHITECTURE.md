# AgentHub 架构说明（维护者文档）

本文描述当前实现及维护边界。用户操作与下载见 [README](../README.md)，视觉规则见 [DESIGN](../DESIGN.md)，部署步骤见[部署手册](cloud-deploy-runbook.md)，交付状态见[当前进度](progress/MASTER.md)。

## GitHub CI 通知

`github.ci.status` 通过 AgentHubUseCases 及薄 FFI／SSH RPC 适配返回账号与运行摘要；`github_ci` 为可选能力，旧服务不显示面板。配置沿用 `probe.settings.get/save` 的 `notifications.notify_github_ci`，默认 false，监控还受 Probe 主开关控制。Bark 的启停独立控制实际投递。

现有 serve／monitor 启动独立扫描循环，App 与 Hook 的后台启动判断均包含 CI 开关。关闭 CI 时只读取现有缓存，首次读取与手动刷新均不请求扫描，refreshing 为 false；DesktopState 不再持有独立 Monitor。`gh auth token --hostname github.com` 只在来源机器的当前服务用户下执行，凭据仅驻留后端内存。账号每 60 秒核对一次；`gh` 的 `hosts.yml` 文件身份、大小与时间戳未变时沿用内存中的凭据，不派生 `gh`，也不读取该文件内容，每 10 分钟仍重新向 `gh` 取一次；没有该文件（例如只用环境变量登录）时照旧每 60 秒读取。5 秒扫描复用已有 token；账号、凭据或目录读取失败按 60 秒或实际 Retry-After 重试，失败不延长凭据有效期。ETag 缓存仅保存解析后的账号、仓库和运行摘要，Bot 身份在 200 响应时计算，304 不重复解析完整响应。扫描按到期时间调度，未变快照不新增写入。扫描直接使用 GitHub REST Actions API，复用 HTTP 连接、ETag 及同源校验；账号名下公开／私有／fork 仓库目录每 10 分钟分页刷新，并淘汰已消失仓库的运行缓存。有符合来源筛选条件的未结束运行时每 5 秒、空闲时每 60 秒仅查询该仓库首页 `per_page=10`，不翻运行历史或追查窗口外旧运行／旧重跑。前端先筛选仓库，再按现有更新时间最多展示 20 条，展示上限不限制通知判断。运行日志和产物通过 GitHub 查看。

Linux 服务与独立 Mac monitor 共用配置文件缓存，扫描快照及最终提交都在短 SQLite 事务内读取最新有效配置。设置保存从同一事务内读取文件旧值、原子替换 TOML、写加密设置并更新 CI 基线；网络请求在事务外。扫描期间新增刷新请求由已提交结果满足，设置启停、仓库、Bot 筛选或基线变化时丢弃旧结果并保留刷新请求，同时合并并发确认。限流时间只留在 Monitor 内存，限流期间的刷新及时结束并返回现有错误；状态保留首次读取需要的 last_scan_ms，旧版含 retry_at_ms 的状态可读取但不再写入或公开该字段。

现有 settings 保存基线、有界摘要与待交接事件，未变化时不重写；CI 快照的可缺省 repository_observed_ms 记录各仓库结果变化或首次成功跨过来源基线的时间，失败及其他仓库刷新不推进该证据；设置接口与直接修改配置均处理每次取消 Bot 过滤的截止时间。协议 2、schema 3 无变化。首次启用、重新启用及账号变化的基线轮跳过全部已完成记录，在途任务结束仍通知。Bark 与 Mac 对当前来源基线内已观察到的未完成 → 完成或新 attempt 使用状态变化判定，避免 GitHub 整秒时间戳早于毫秒基线而漏报；无有效前态时仍按截止时间跳过历史。Monitor::tick 直接返回可投递事件，Stored.pending 继续持久化；成功处理的事件批量确认一次，中途失败保留尚未处理项。过期事件过滤、首发有效性和加密队列重试复核保持。账号 ID、仓库 ID、run ID、attempt 构成投递身份；仅 success、failure、timed_out 进入现有加密 Bark 队列。关闭、切号及新 attempt 会停止旧投递，重启保留去重与有限重试。Bark 内部请求增加可选 url，旧队列未含该字段仍可读取；CI 直接使用 GitHub 返回的 html_url。通知历史维护直接使用 SQL 删除结果计数，移除无调用的统计及 dry-run 分支；去重按复合主键原子认领或过期续期，过期标记一次批量删除，保留期、保护集合及范围不变。

桌面通过单个 5 秒串行观察任务读取当前机器缓存，与 Probe 页面可见性无关；来源机器关闭 CI 监控时暂停读取，60 秒后重查，本 App 保存设置或切换机器时立即重查；`github.ci.status` 的 `cached_only` 默认 false，为 true 时不请求扫描，响应带已有 `baseline_ms` 及来源机器的 `monitored_repositories`、`filter_bots`、`scanned_repository_ids`。新加入的仓库首次结果独立建立基线，成功扫描过的空仓库后续新运行照常通知；不读取本机配置替代远程筛选。观察状态仅保留机器修订、账号、启用基线及运行尝试身份，不落盘；首次观察跳过已完成记录，换机、切号和重新启用重新建立基线。读取沿用现有 SSH 通道，迟到响应不参与通知。macOS 使用 UserNotifications，请求系统授权、支持前台呈现和点击打开运行页；Bark 的持久化队列、确认与重试独立保留；桌面详情缓存空闲回收仍为 60 秒。完成记录不再额外受全局 1000 条限制。

CI 比对以本轮临时索引查找新旧运行及待发事件，排序、attempt 与基线语义保持；只对符合通知条件的新增完成结果解析时间。Mac 只在观察到待发事件时申请系统通知授权，由原生授权回调发送该批事件，观察循环不等待；消费前核对来源，已接受事件按原机器名称投递。系统通知标识使用运行事件身份，不包含连接修订。本机 CI 关闭时重置观察状态且不读取数据库。HTTP 客户端与 updater 共用 reqwest 0.13.4 和 ring。

关闭的 Provider／错误监控仅状态或统计变化时写库；启用状态下状态、游标、扫描行数或新增异常变化时立即写库，完全空闲未变的 `"ok"` 心跳与原生扫描时间按 300 秒节流写库。Claude Hooks 设置操作不再读取无用配置；通知扫描仍只在处理启用的 Claude 时读取 Hook 配置。Probe 同步聚合进入既有 `read_tasks::spawn_blocking`，复用本轮定位结果，仅读取候选会话的通知状态，不请求目录大小；没有候选时返回空扫描，保留解析错误计数与重复身份检查。后台通知扫描范围保持；首发和重试先定位目标，再复核对应来源，Grok 目标事件仅复核一次，DSH／Grok Bot 不读无关正文。`probe.status` 只返回界面会读的字段，每次请求当场计算、不另设缓存。实时活动态势（`active_sessions`）覆盖 Codex、Claude Code、Grok Build（`active_sessions`＋内核进程校验）、Antigravity（在线多实例与离线 CLI 锁）、DSH（`session.lock`＋未结回合／提问／审批）、Pi（受管扩展状态登记，缺失时按进程工作目录推断）及本机 Grok Bot（待回复／待授权），通知汇总包含七大 Provider。

隐藏扫描统一 start/poll/cancel，取消旧无模式入口；线程行及其中两种父 ID／JSON 关系只读一次，再在同一连接中补充 spawn edges。来源租约保持至终态写完；统一预览接受可选的范围列表，不带参数（含旧空请求）时只遍历 v2.1.43 既有的六个范围（见[管理与隐藏扫描](#管理与隐藏扫描)），内部固定范围以枚举遍历；执行仍校验外部范围、确认、目标和指纹，不同步扫描隐藏线程；分页器负责开始／停止与终态回调，缺失分页进度直接报错。Probe 两端共用保存入口，使用已有 toml_edit 依赖按语义编辑目标表和键，保留未知内容、注释及多行字符串；待写文本直接解析并加载 env、规范化，仅在文本变化时原子替换配置路径并保留原权限，不维护符号链接；空补丁不写 TOML，Key 仍加密写入，env 仍为 0600。DSH 归档／恢复只定位目标，删除继续使用排他租约并核验 inode 和后代；统一归档清理直接由 execute 扫描与校验一次；改名与归档后复用定位结果及最新归档集合生成摘要。

## 运行架构与模块

Codex `list_threads` 统一负责列表筛选、排序和截取，Linux／FFI 适配直接返回共享加载结果；归档条件仍在正文补充前筛选。

macOS 原生 Swift 6 桌面宿主（协议面标识保持 `desktop_embedded_tauri` 以保持兼容）是唯一图形界面宿主；`linux_server_api` 只提供管理 API 与健康检查，不提供网页、登录或静态资源。SwiftUI／AppKit 视图依次调用类型化 Swift Store、`agenthub-ffi` C ABI 与 `AgentHubUseCases`；Provider 读取与受控写操作位于共享核心，SSH RPC／FFI 只做薄适配。

| 模块 | 职责 |
| --- | --- |
| Codex | 原生 state/index/rollout/log 读取、改名、归档恢复、账号隔离解除与直接删除 |
| Claude Code | 递归发现、分支历史、原生进程身份、改名与按文件名定位的直接删除 |
| Grok Build | 原生目录发现、主回合历史、登记与进程校验、改名及定向删除 |
| Antigravity | 本机在线 Connect-RPC 与离线 SQLite／pbtxt／transcript 双模会话列表、分页详情、改名、归档恢复与含子代理后代的清理 |
| DeepSeek Harness | 明文／多帧 Zstandard 会话读取、`workspace.json` 归档名单、`session.lock` 并发保护改名，以及要求退出运行中 DSH 后的归档恢复与永久删除 |
| Pi | `sessions` JSONL 会话树的活动分支读取、追加 `session_info` 改名、确认未被 pi 进程打开后的删除与空会话清理，以及受管状态扩展的安装与移除 |
| Probe | 错误与终态识别、游标、基线、去重、脱敏、保留策略和加密 Bark 投递 |
| AgentHub 数据库与配置 | 自有设置、任务、事件、投递及迁移；不包含原生 Provider 数据迁移 |
| `macos/`（Swift 6）+ `agenthub-ffi` | 三栏 SwiftUI 外壳、AppKit 阅读表格与显式 TextKit 1 文本视图、执行分组、搜索、附件、Plan 导出及无死锁 C ABI 桥接 |
| 打包 | macOS ARM64 原生 Swift 6 App/updater（`package-macos-swift-arm64.sh`）与 Linux x86_64 无界面 webd（`package-webd-linux-x86_64.sh`） |

主窗口由 `MainWindowController` 隐藏创建，只在初始化时最大化一次或使用工作区回退，首屏就绪显示；Reopen 只显示、恢复和聚焦，不重新设置几何尺寸。

## 共享契约与修改流程（Shared changes）

API 协议固定为 **2**，`system.capabilities` 返回协议、宿主和能力矩阵。产品版本、协议版本和契约文件的 `schemaVersion` 是不同概念，不互相替代。

1. 同步 `contracts/agenthub-contract.json` 及其 schema，明确 action、由 `core` 还是 `host` 应答，以及宿主能力。
2. 同步 Rust 核心 DTO 与共享分派表 `crates/agenthub-core/src/services/dispatch.rs`；只有两端行为不同的动作才写进 `agenthub-webd` 的 `api/rpc_dispatch.rs` 或 `agenthub-ffi` 的 `commands/dispatch.rs`。参数宽松度由 `Args` 区分：RPC 接受历史客户端的各种写法，桌面 ABI 必须带 `request`。
3. 同步 Swift 6（`macos/Sources/AgentHubCore/`）的模型、领域状态和对应测试，再更新 `contracts/wire-types.json`：Rust 部分用 `AGENTHUB_UPDATE_WIRE_FIXTURE=1 cargo test -p agenthub-core --test wire_contract --locked`，Swift 部分用 `node scripts/check-wire-types.mjs --update`。
4. 执行契约、Rust、Swift 6、安装及隐私门禁；准确命令见 [README 开发](../README.md#开发)。

共享动作必须在 registry 中有明确映射；桌面专属 `remote.*`、`plans.save`、`claude.ownershipDiagnostics`、`grokbot.list/detail` 不进入 Linux dispatcher，`claude.hooksStatus`／`claude.hooks` 是共享动作。命令读写属性只按命令名判断，不按参数区分。仅保留现行命令正向注册，未知命令统一拒绝；不保留退役表、空 transport/internal 分类或 retiredActions。新增类型或可选字段必须同步真实序列化结构，不能仅增加同名标记。

`contracts/wire-types.json` 是测试用映射及审阅后的源结构清单：Rust 用已有 syn/quote 开发依赖读取 `agenthub-core`、`agenthub-webd` 与 `agenthub-ffi` 的实际类型、serde 属性、枚举及 `dispatch.rs` 派发分支；Node 契约脚本无第三方依赖直接解析 Swift 6 模型声明与 RPC 调用。自由 JSON 与内联请求必须明确归类；代表性真实序列化测试验证缺省、null 和枚举拼写。仅名称标记不能通过实际类型/注册函数检查，负面 fixture 覆盖缺字段、缺映射和缺适配入口。更新清单必须同时审阅线上 wire shape，不能用重新生成清单代替兼容性判断。

## Provider 读取与历史

### 共享读取模型

`jsonl_cache` 核对文件身份、大小、mtime/ctime 和已消费前后锚点。冷读流式消费，普通追加只解析新增完整记录，半行等待写完。各来源独立串行；解析、分页不持有全局缓存锁，未变化结果复用不可变快照。列表、详情、搜索和子智能体复用快照；管理操作独立重新核验来源。

`read_tasks` 使用持有至真实结束的许可，把耗时读取移入有界后台，避免阻塞 Tokio 执行线程。摘要缓存保留服务端发现的身份，使用前重新校验；macOS/Linux 的派生摘要复用 dev/ino、大小、mtime/ctime，其他缓存保留边缘校验。带附件响应按需复制、重新检查附件，后续追加不能改写旧响应。

`history` 包含 epoch、revision 与有界变更记录。来源替换、截断或分支改变使旧窗口失效。Codex 保留 `b:index`，支持附带块 ID 的位置提示及 `a:block-id`；现有 `before` 同时支持 `j:` 定位、`p:` 向前、`n:` 向后、`w:` 刷新窗口。Grok 的 limit/before 可选，省略时保持原完整响应。

### Codex 与子智能体

详情与通知来源复核通过 WHERE id=? 按原生 ID 定位；通知发现仍扫描全部符合条件的头部，不为候选补充正文或大小。完成工具块保持原顺序，结果与调用配对并放在调用位置，历史压缩保留工具分隔。`history_navigation` 在分页和压缩前建立完整用户消息索引：重复文本仍保留独立原生身份，纯自动上下文不进入索引。最新详情可返回 `timeline`，旧窗口不重复传输；定位窗口使用未压缩块。搜索与主线程附件读取也使用未压缩的完整历史，不受初始详情折叠范围影响，沿用现有 JSONL／Zstandard 解析和块身份。

`MessageBlock.subagent` 通过原生调用 ID 配对创建与结果，再按线程 ID、精确任务路径和父子图关联；不按昵称猜测。`threads.subagentDetail` 从可见主线程检查唯一父链、循环、深度、索引、rollout 身份、符号链接及读取前后指纹，不接受客户端路径。子线程历史独立分页，接受主线程已有的 b:index、b:index:block-id、a:block-id 和 j/p/n/w 游标；JSONL 与 JSONL.ZST 共用身份、状态和任务名解析，解压流完整读取且不落盘。附件以 `rootThreadId` 绑定相同关系验证。`subagent_updates` 可更新已加载但不在最新页的卡片。

`item_completed → SubAgentActivity` 的 started/completed/interrupted/interacted 表示历史活动，不能用外层完成推断子线程终态。同次创建、结果及开始事件去重，续接的开始时点保持独立。`eventKind`、`eventId` 保留原始活动身份；任务名按 task_name、已验证路径末段、标题和昵称的顺序取得。

Codex 子活动的显式 ID 直接查关联索引；路径关联仅检查当前父线程的唯一直属候选，仍拒绝矛盾关联。

`ThreadDetail.subagents` 在分页前按直属原生线程 ID 去重，包含状态计数、完整性及逐项不可用原因，不累计孙级或回合数。当前状态只依据子线程自身回合和未完成工具，父文件未变也需刷新；存在运行中或创建中子线程时采用活动轮询频率。UI 可省略通用完整性说明，但不得改变 complete/warning、关联和未知状态语义。

Codex 普通和 Zstandard rollout 的摘要、详情、子智能体状态及创建任务名共用各自现有 JsonlCache 容量池。压缩文件通过普通文件、O_NOFOLLOW 和原生身份核验后完整解压，未变元数据复用快照，变化后完整重建；不生成磁盘副本、不限制解压总长度，超缓存预算仍正常读取但不保留。详情沿用同一分页、时间线与历史变更元数据，附件按请求刷新。子线程复用主线程的明文／压缩／归档路径定位后继续核验父链、目录和文件，不改写原生索引。Codex 8MiB 摘要与 Grok 2MiB 元数据缓存接入原有五分钟空闲淘汰。

Codex Hook Stop 与 completion 正文选择共用逐行读取，不保留整份转录字符串或新增常驻缓存；回合范围、计划／问题优先级、行号与候选计数保持。完整无换行末行继续读取，无效 JSON 行跳过，UTF-8 与 IO 错误明确返回。

### Claude Code

`claude.detail` 的可选 `agentId` 始终配合父 `sessionKey`，FFI 与 Linux 均接收类型化请求并共用 core；独立 `claude_subagents` 能力缺省为 false，旧服务不发送该参数。主详情每次独立枚举同名目录的 subagents，子正文只在打开时读取。Claude Code 2.1.323 脱敏原生 fixture 保留原生 sessionId、agentId、isSidechain 和 parentUuid；后者仅用于记录分支，目录仅证明父会话归属，不建立子代理之间的父链。名称只取父 Agent 工具及结果精确配对的 agentId/description，否则显示文件名 ID。

子读取核验父文件名身份、授权项目根和逐级目录，拒绝符号链接；沿用 O_NOFOLLOW 与读前后源身份检查。子文件不注册主定位键，不参与主列表或管理。主／子解析模式共享原缓存预算、隔离快照；只有已验证子模式接受 sidechain。事件和游标绑定父键、agentId 及源身份，历史 epoch 同时区分父源；保留原文本脱敏、工具配对、分支和分页。子状态为 unknown，不从父运行、mtime、追加或工具结果推断终态。Hook 关闭也可浏览，原子代理 Stop 通知过滤保持。子附件不读取字节。

opaque session key 绑定项目相对路径和文件名身份，同名 ID 互不混淆；子智能体文件不作为独立主会话。详情按稳定事件身份分页，保留分支和原生事件顺序。兼容常见 2.x user/assistant、标题、工具、queue/history/usage、compaction、API 请求辅助、会话设置、续接及已核实 system subtype。兼容 warning 仅展示，未知记录不伪造完成或权限；损坏、半行、身份冲突、路径和权限异常继续阻止改名。非 2.x 的主版本同样阻止改名，但不影响通知。

完整的原生命令包装呈现为斜杠命令与原始参数。`isMeta`、`isCompactSummary` 与完整的自动包装在改变提示状态之前先分类：自动记录不开始用户回合，也不清除未结束的工具。相邻元数据原位归入默认关闭的系统或上下文分组（含开场部分），压缩摘要可搜索；原生锚点、展开别名、字面示例与指令搜索保持。会话归属、请求路由、数据流与来源链等原生记账记录不算对话内容；未识别的记录留在关闭的系统分组内可读，不拆开相邻工具活动。

原生会话登记结合会话 ID、PID、进程身份、启动标识和主机进程域判断占用，打开 transcript 与显式恢复参数补充证据；PID 复用或不匹配登记不能证明占用。已明确属于其他会话的进程不锁住同 cwd 的全部历史会话。不使用静默时间窗口。运行状态取自已核验登记的 `busy`／`waiting`／`idle`，`shell` 见[后台命令与暂缓完成](#后台命令与暂缓完成)；原生安装以版本号为进程名，须核验可执行文件后才认作 Claude，登记的工作目录改变不影响会话归属。登记的进程启动时刻按平台原生形式核对：macOS 为启动时间文本，Linux 为内核启动 tick。占用及版本判断用于改名；canDelete 保持可用，删除不依赖这些判断。

改名仅追加原生 `custom-title`，执行前核验归属和指纹。删除按文件名定位主 transcript、同名目录和原生旁路，专属目录包括 subagents、工具结果和元数据；共享索引只移除对应记录。删除范围详见下方管理与隐藏扫描。

### Grok Build

活动快照用一轮进程表校验登记数组/对象、原生可执行文件身份与进程启动时间。退出、僵尸或复用 PID 不能证明仍运行。只有活跃归属与未结束主回合同时成立才显示运行；不可读、损坏和身份不确定保持未知。

冷读消费完整历史，不截取尾部；增量缓存保留文件身份、ctime 和前缀锚点。优先读取 updates.jsonl，缺失时使用 chat_history.jsonl。可选 `deletionEligibility` 保留协议兼容并返回可删除；删除按原生目录定位，不采集进程快照或核验指纹。

### Grok Bot

仅 macOS 桌面通过 `GrokBotUseCases` 暴露 `grokbot.list`／`grokbot.detail`；能力字段 `grokbot_sessions`／`grokbot_notifications` 为可选扩展，Linux 不注册读取入口。当前账户槽确定 roster 与 transcript 切片路径，按原生键读取短名 `.blob` 或带键头的 `.kblob`，校验格式及身份。列表只读 roster 与文件元数据，未缓存项仍存在；复制路径重新读取详情，缺失时不替换为共享目录或其他文件。

历史映射用户、助手、工具、附件与交互记录，保留原生 ID 和顺序；详情复用共享历史快照、分页与时间线，搜索和附件复用同一投影。账户与线程共同确定身份，未变化切片复用有界缓存；不导出历史、不增加监听进程或状态库，不提供写操作。

Probe 复用原生轮询、启用基线、消息游标、加密队列与有限重试。Grok Bot 恢复 v2.1.16 的消息级通知：非失败 send-message 文字／附件可产生 completion，明确待回复／待授权继续按原生请求提醒；更新的交互覆盖旧回复，沿用原有筛选。完成候选以消息 ID 去重，不能证明父轮、工具、审批及子任务全部终结。账户隔离、首发与重试来源复核、缓存淘汰及重新启用基线保持；升级保留 v2.1.17 已推进的消息游标，不补发已扫描消息；升级截止时间只在既有 settings 中建立一次，覆盖已有非零游标与该秒全部毫秒，后续扫描不推进。原生缓存仅覆盖近期内容，不代表完整云端历史。

### Antigravity 与 DeepSeek Harness

Antigravity 的子会话只认 `invoke_subagent` 调用返回的 ID，按调用配对；其他工具输出中出现的会话 ID 不算，子会话自身记录指向其他父会话或自为根时排除，删除范围同此。当前回合遍历完整相关子代理树，沿用循环去重；每个子代理提取待处理任务、子代理 ID 与时间锚点后释放原始 steps，逆序评估时共享最终状态表，保留较晚发现后代的最新时间，不为优化新增深度或数量限制。进程表在一次根会话读取中按需取得一次，由根与相关子代理共用，下次读取重新取得。

`antigravity.{list,detail,rename,archive,restore}` 与 `dsh.{list,detail,rename,archive,restore}` 经共享 `SessionUseCases`、Linux RPC、FFI 及远端 allowlist 暴露，同时扩展 `sessions.bulkPreview`／`sessions.bulkExecute`（`archive`、`restore`、`delete`）与 `sessions.search`／`sessions.attachmentRead`。六个代码 Provider 列表摘要统一附带可选 `workspaceRoot`（单次只读解析 `<cwd>/.git` worktree 指针文件，零 `git` 子进程，兼容 `ProtectHome=read-only`）供 macOS 跨平台「工作区」总览页与页内工作区分组归并。API 协议保持 **2**，`LinuxServerApi` 完整声明 `github_ci`、`codex_account_scope`、`hidden_cleanup_scan`、`antigravity_sessions`、`antigravity_notifications`、`pi_sessions`、`pi_notifications`、`provider_hooks`（DSH 会话保持 `dsh_sessions: false` 以探测或平滑提示）。

Antigravity 优先通过本机同用户运行中的 language server Connect-RPC（兼容命令行 `--csrf_token` 与 2.34.0+ 的 `~/.gemini/antigravity/daemon/hub_<httpPort>.json` 同 UID／本机回环监听端口核验，Linux 支持 `/proc/<pid>/net/{tcp,tcp6}` + `/proc/<pid>/fd` 无子进程探测）读取桌面会话摘要与轨迹并执行在线改名、归档和删除，拆分运行（`running`）、等待处理（`waiting`）、待回复（`reply_needed`）与错误终态（`failed`）；同时合并 `ANTIGRAVITY_HOME`（默认 `~/.gemini/antigravity`）尚未加载的根会话与 `ANTIGRAVITY_CLI_HOME`（默认 `~/.gemini/antigravity-cli`）的 `agy` CLI 离线根会话（在线条目优先；子代理与原生存储已不存在的索引行不列出；含未入索引的 `.db`／`.pb` 及持锁活跃根会话，按转录排除未入索引子代理与孤立 `brain/<id>`，结合 `presence` 锁、`steps.status` `1/2/8/9/7` 与转录尾部判定实时状态），仅认领主存储归属会话并排除跨端幽灵摘要与 `implicit/*.pb`。用户回合在摄取层统一剥离 `<USER_REQUEST>`／`<ADDITIONAL_METADATA>`／`<USER_SETTINGS_CHANGE>`／`<SYSTEM_MESSAGE>` 与截断占位，在线 Connect-RPC 优先读取 `userInput.userResponse` 原文并共用无硬编码页数截断的分页器，离线 `.db` 按精确 Protobuf 子字段解码（`f19.f2` 用户原文、`f20.f8`/`f20.f1` 回复与 `f20.f3` 思考、`f24.f3.f2` 错误摘要，排除 `f19.f3` 展开工作流与 `f19.f12` 系统提示词章节占位），输出 `contextBlocks = []` 的纯净 `UserMessage` 且跳过纯设置变更空回合；子智能体优先读取 `.system_generated/subagents/<id>.json` 的 `subagentDescriptor.role` 与 `conversation_summaries.agent_name`，提纯 `<original_task>` 并剥离 `<prior_attempt>`／`<instructions>` 后在抽屉顶部可折叠「委派内容」展示。通过可缺省能力 `antigravity_subagents` 在单一归属存储内校验无符号链接、唯一无环父链（`<= 32` 层），于 `HISTORY_CACHE` 外动态富化直属子智能体集合、内联活动卡、`subagentUpdates`、多级详情（`{digest}:` 隔离游标与 `epoch`）及子智能体图片附件。离线写入均先校验目标及后代 `presence/<id>.lock` 未被占用，同步 `.pbtxt`、`conversation_summaries.raw_summary`（`ConversationAnnotations` 字段 `1`/`4`/`5` 保损补丁）、整型 FTS5 `archived`、`cache/conversation_metadata.json` 与四类 proto 缓存文件。永久删除按叶节点优先拓扑逆序清理确认集合（对未水合后代的在线 `404/not_found` 继续清理磁盘与 SQLite 记录）及 CLI 共享文件（`history.jsonl`、`cache/conversation_metadata.json`、`cache/last_conversations.json`），本机与远端 Linux 共用 `antigravity_archived` 批量清理已归档会话与祖先链已移除的无锁孤立子会话。

DeepSeek Harness 从 `DSH_HOME`（默认 `~/.dsh`）的 `storages/workspace.json`、`storages/session_projcache/*.json` 与 `sessions/<project>/<id>/session.v1..v4.jsonl[.zstd]` 无锁只读列表和分页详情。读取只取索引中的归档名单，不核对版本、布局与未完成变更；名单缺省为空，认不出时会话照常显示并附 `read_warning`。写入与归档清理只接受标准布局下的索引版本 2、3，版本 3 另核对工作区引用的环境；读取失败或不认识时不写盘，只有索引确实不存在才新建。来源由会话头 `origin` 统一判定：`subagent` 与 `side`（旁支对话）不列出，随 `parentSession` 一并删除；同一 ID 在不同项目下的副本来源或父会话不一致时，拒绝删除该项；`rewind` 与一般 fork 是独立会话；未知来源按普通会话显示，归档清理不处理。fork 的继承边界取最后一个 `inherited:true` 的 `session/end-seed`，旧日志沿用 `inheritedEventCount`；其后补写的工具结果仍与继承段的调用配对。图片按 `attachmentId`（`sha256:` 加 64 位小写十六进制）读取 `attachments/v1/objects`，原样保存的文件不当作图片读取。改名先核对索引与布局，再对 `session.lock` 获取非阻塞排他 `flock`（占用时立即拒绝），按 80 UTF-8 字节规范化标题，并以明文 JSONL 或带内容校验和的独立 Zstandard 帧追加 `session/title` 记录，同时最佳努力同步 `session_projcache`。归档、恢复与含 `subagent`／`side` 后代闭包的永久删除均先扫描宿主进程表，若检测到运行中的 `DeepSeek Harness`／`dsh` 进程则拒绝写入，避免被宿主进程内存快照覆盖；归档与恢复另以只读方式探测会话锁，被占用或无法核验时拒绝。归档在同一次写入中加入归档名单并取消置顶，恢复只移出归档名单；版本 2 归档时为未登记的会话补登工作区，版本 3 不登记。改名追加前校验完整记录与压缩帧：合法末行缺换行时补分隔；半条 JSON 或半帧报错并保持原文件，不自动修复历史。

Antigravity 与 DSH 共用有界 `ReadCache`，快照包含不可变事件及按需建立的时间线，分页只复制请求页，附件单独刷新。DSH 以原生日志身份、大小及 mtime/ctime 失效；Antigravity 离线同时检查完整／简要转录及 SQLite／WAL（读缓存与错误监控的 `-wal` 指纹只比对设备／inode、大小与 mtime 而不取 ctime，避免 root 服务只读打开 WAL 库时 SQLite 对 `-wal` 执行 `fchown` 仅更新 ctime 导致读缓存每轮失效；Codex 子代理父链复核仍保留完整 ctime 比对），在线仅复用原生 owner、摘要和完整终态未变化的结果，运行中不缓存。详情与附件复用同次请求的摘要扫描；本路径未实现追加增量解析，超预算快照仍可读取但不保留。

### Pi

`pi.{list,detail,rename,extensionStatus,extension}` 是共享动作，经 `PiUseCases`、Linux RPC、FFI 及远端 allowlist 暴露：`pi.list`、`pi.detail`、`pi.extensionStatus` 为读取，`pi.rename` 与 `pi.extension`（`action` 只有 install／remove）为写入，写入不自动重放。删除走 `sessions.bulkPreview`／`sessions.bulkExecute`，搜索与附件走 `sessions.search`／`sessions.attachmentRead`，统一清理范围为 `pi_empty`。Provider 线值为 `pi`，沿用共享 `Provider*` DTO 与 Antigravity／DSH 的有界历史缓存，不新增数据库表或迁移；`pi_sessions` 与 `pi_notifications` 由 macOS 桌面和 `LinuxServerApi` 同时声明，API 协议保持 2。

会话目录按 `PI_CODING_AGENT_SESSION_DIR`、`PI_CODING_AGENT_DIR/sessions`、`~/.pi/agent/sessions` 的顺序解析，只认环境变量与默认目录，`settings.json` 的 `sessionDir` 与命令行 `--session-dir` 指向的位置不发现。AgentHub 只读写 agent 目录（`PI_CODING_AGENT_DIR`，默认 `~/.pi/agent`）下的 `sessions` 与 `extensions`，对 `agenthub-status/` 只读，不接触 `auth.json` 等凭据和设置文件。扫描 `sessions/*/*.jsonl` 与平铺的 `sessions/*.jsonl`，跳过符号链接，忽略首行不是 `type:"session"` 的文件；定位键是 sessions 根下的相对路径，cwd 取自会话头，不反解目录名。摘要与事件快照按文件身份（设备、inode、大小、mtime）复用，未变化的文件不重读，容忍未写完的尾行；摘要附带 `workspaceRoot` 与 `storageSize`。

会话文件是带 `id`／`parentId` 的 JSONL 树。叶取文件最后一条记录并沿 `parentId` 回溯，只呈现这条活动分支，同一文件的其他分支不可浏览；允许多个根，缺少父记录时截断并返回读取提示，不整份报错。v1／v2 在内存中升级后呈现，只是不能改名（改名需 v3），删除与 `pi_empty` 清理不受格式限制，之后新增的字段不靠版本号判断。事件 ID 以原生记录 ID 为底（v1 没有原生 ID，改用原始行号），一条记录拆成多行时附加区块序号与阶段，`callId` 只负责工具配对，保证分页、时间线与搜索锚点稳定。用户与助手文本、thinking、`toolCall`／`toolResult`（按 `toolCallId` 配对，`edit` 的 diff 并入结果）、`bashExecution`、`compaction` 与 `branch_summary` 映射到现有事件类型；回合结束仍未配对的工具调用标为中止，`stopReason:"error"` 呈现为失败。`system` 消息、模型与思考级别切换、`usage`、`label`、`custom`、`session_info` 与 `context_edit` 不成行；助手和工具结果中的图片以文字占位，附件只属于用户消息。阅读、搜索与附件一律呈现原始历史，不套用 `context_edit`：该记录只服务模型上下文，pi 自己的界面同样渲染原始记录，AgentHub 仅在通知的终态判断中使用它。标题取全文件最新一条 `session_info` 的非空名称，名称为空表示已清除，回退到活动分支首条用户文本，再回退到会话 ID；更新时间取最后一条消息，改名不改变排序。详情沿用共享分页、时间线与 revision，`agentId` 请求被拒绝。`history.epoch` 由会话键、格式版本、文件 inode 与活动路径经过的分叉点组成：同一分支追加时不变，换分支（`/tree` 后续写）或文件被替换时改变，App 收到后整批重载，不混入废弃分支的事件。

运行状态以受管扩展写入的状态登记 `agenthub-status/<pid>.json` 为准：pid 存活、进程启动时间相符且 `sessionFile` 位于 sessions 根内才算有效，AgentHub 对该目录只读。没有登记时按 `pi`／`pi-rpc` 进程的工作目录推断，Linux 非 root 服务只统计本账号的进程。占用分三态：**打开**——有效登记指向该会话，或同 cwd 恰有一个未登记的 pi 进程且恰有一个会话在它启动后写入过；**不明**——同 cwd 还有未登记的存活 pi 进程，而该会话未被判为打开（含恢复后尚未写入的情形）；其余为**未打开**。登记的 `sessionId` 与会话头不符时按不明处理，并忽略该登记的对话框；同一会话有多个进程登记时，依次取有等待对话框、运行中、最新的一条。摘要状态沿用 `running`／`waiting`／`failed`／`idle`，有登记时取登记值，无登记时只有尾部未结且判为打开的会话显示运行。未登记的 pi 进程以 `--session <路径>` 打开其他目录的会话时无法识别。

改名、删除与 `pi_empty` 清理只在占用为未打开时执行，打开与不明一律阻止并返回原因，执行前重新判定：pi 打开既有会话后只追加写入，删除被打开的文件会让它下一次追加重建一个没有会话头的残缺文件。改名以 `O_APPEND` 追加一条 `session_info`（`parentId` 为当前叶），与 pi 选择器内的改名一致，不启动 pi 子进程；另要求 v3、无读取错误、文件以换行结尾，且追加前重新 stat 与解析快照一致。删除按文件身份与占用复核，没有后代，同步清除通知游标；已预览的文件在确认前已不存在时该项视为成功，与其他 Provider 一致。`pi_empty` 只收会话头有效、全文件没有 user／assistant 消息、没有无法解析的行、最后一行已写完（以换行结尾）且占用为未打开的文件，保留预览指纹；其目标 ID 是相对键，至多两段、均为普通路径段、以 `.jsonl` 结尾且不含控制字符与反斜线。`can_archive` 恒为 false，不提供归档／恢复、子智能体面板和隐藏扫描。通知与受管扩展见[通知与监测](#通知与监测)。

## 消息、搜索与界面状态

用户消息与助手 Markdown 分开处理，保留用户字面文本和换行。三个 Provider 的原生消息/图片分组形成稳定 user message；共享投影拆出正文、附件及可选 `contextBlocks`，类别固定为 instructions/environment/runtime/files。只在代码和引用之外识别完整白名单包装；允许相邻标签和完整 INSTRUCTIONS 的同行结束标签，内部标题不截断包装。原生问答回复、用户 shell 操作和中断保留专用解析。

新旧 `My request:` / `My request for Codex:` 附件包装均可识别；按原生身份去重并优先已有嵌入图片，失效临时文件不隐藏请求。消息按附件、一个默认收起的“上下文”、正文排列；上下文展开才挂载，纯上下文不产生空气泡或时间线刻度。展开原文按原顺序保留，全部清理仅用于展示，不回写会话。

`visibleMarkdown` 在解析前按源范围去除结构化 memory 与完整 `external_codex_apps_open_page`/page_id 元数据，并有渲染保护；CommonMark 代码、引用和普通示例不被误删。显示、复制、预览、Plan 内容和文件名共用清理结果。指令分段、GFM AST 解析（Rust `pulldown-cmark`）与 `NSAttributedString` 排版按原文复用有界缓存，不保存路径解析结果或折叠状态；文件链接的路径范围与代码块复制在原生视图渲染时取得。

`sessions.search` 是当前机器内的只读动作，输入 Provider、线程/Provider 范围、opaque key、query、cursor 和 limit，不接受文件路径。搜索摘要与有界正文页，返回稳定 block/event position key；达到现有 200 条上限立即停止后续历史读取，保持原顺序和分页规则。当前线程按选中身份直接读取，不扫描最近 200 条列表。用户搜索取实际正文、问题/回答、附件名和指令块，自动字段不重复命中。Provider 范围只搜最近 200 个会话，超出时在结果中提示。AGENTS.md 命中仍能展开上下文。Plan、工具、助手回复保留搜索锚点，但不成为用户时间线刻度。

Swift `PagedHistoryStore` 分离最新窗口轮询与历史取页；静态页不重复请求，只刷新变化的已加载身份，快速追加时补齐中间窗口。`HistoryScrollAnchorCoordinator` 统一首次底部定位、向上滚动意图门控、搜索分页、请求互斥和可见消息＋合并别名像素偏移恢复；失败或游标不前进停止自动重试。时间轴窗口直接请求定位游标，复用最新变更记录，无需下载中间全部历史。

搜索命中折叠内容后自动展开并定位，优先精确原生 ID，其次最深别名节点；Codex 压缩只豁免当前机器/线程最近命中的一个块，不展开整段历史。时间线位置由独立 `TimelineActiveTracker` 局部订阅，刻度有界挂载且键盘可达全部记录。工作区按需加载，隐藏窗口暂停界面轮询，后台 monitor 独立运行。

普通与归档会话选择通过同一选择入口互斥，点击、快捷键、原生菜单和浮动栏均清除另一范围。归档按钮展开时全选已加载归档项，收起时消费全选而不选中普通列表；输入框与弹窗继续独立处理。

显式折叠选择按机器、Provider、会话、活动身份保存在有界内存中，不写数据库。机器、线程或来源变化取消无效请求并丢弃迟到响应；子智能体面板有独立分页、滚动与嵌套返回，父视图保持挂载。连续工具组保持原位置，完成默认收起，活动/失败默认展开，指令组始终默认收起；用户选择优先于默认值。

### 附件、路径与 Plan

`sessions.attachmentRead` 经共享 use case、身份校验和薄适配读取；只接受 Provider、session/message/attachment ID，以及子线程必要的根线程上下文。重新解析来源及文件身份，PNG/JPEG/WebP/GIF 单张预览限 20MiB。视口附近才读取图片，前端缓存按机器隔离并在切换时清除；轮询只携描述，不含图片，不抓取仅有远程引用的附件。

文件链接在解析 URL 前从原始 Markdown target 提取，剥离行列后缀并按线程 cwd 解析相对路径，保留来源路径，不构造网页来源。远程只复制，本机 macOS 通过 `NSWorkspace.shared.activateFileViewerSelecting` 在 Finder 定位。`plans.save` 始终是本地保存导出，校验有界 Markdown 文件名/正文并独占创建，不覆盖既有下载、不经过远程 RPC。

## 管理与隐藏扫描

六种 Provider 共用同一选择逻辑。⌘ 切换单项、Shift 按可见顺序追加区间，切换机器／Provider／筛选或退出多选清空选择。轮询不选择新行。删除没有批量数量上限；归档、恢复保留原有规则，客户端按 100 项分批提交。普通点击、⌘／Shift 选择及全选清除旧预览／执行错误；批量操作忙碌时，各 Provider 的详情写入与普通／归档选择共享 busy 状态，关闭已打开的改名框并阻止提交。分批执行发生请求错误时保留前序已确认结果、清除对应选择并刷新列表，后续批次停止；结果不明的请求不自动重发。

直接删除预览展示目标，一次确认后仅执行提交的根 ID 和 descendants，重新计算的父子关系只用于归属校验，不扩大集合。Codex、Claude 与 Grok 的直接删除不依据正文、活动进程、writer 锁、终态或旧 fingerprint 阻止执行；Antigravity 与 DSH 保留所选目标的运行、占用和原生写入校验；Pi 只在确认目标未被任何 pi 进程打开时执行。统一清理另复核预览指纹及最新允许集，Antigravity 的指纹包含后代集合，集合变化须重新预览；API 协议保持 2。目录流式遍历，没有文件大小、深度或文件数量业务上限；符号链接只删除链接本身，共享文件只移除目标记录，原子替换保留 uid／gid／mode，并与读取前的文件身份比较；发现并发变化时明确报错，由用户重试。

Codex 依据原生父子关系生成后代集合，循环去重；includeDescendants 和 SessionBatchSelection.descendants 明确传递确认范围。执行不再发现新后代，也不扩大到引用目标历史的其他线程。直接清理普通／归档 rollout、压缩副本、writer 锁、shell snapshots、visualizations、原生数据库、分页历史和名称索引，不调用 helper。归档、恢复仍使用原有指纹和状态规则。归档／恢复预览在本批次复用数据库连接、字段信息、目录清单、名称索引及反向文件引用；执行不复用预览快照，每批在写事务之外重新读取一次清单，逐项在独立短事务内复核线程行、文件身份、内容与指纹后更新，单项失败不回滚其他目标。记录中的 rollout 路径按明文／压缩候选解析，已被原生压缩的线程沿用相同的身份、运行信号、终态与引用校验。Antigravity 批量预览共用一次实时摘要和父子索引，DSH 删除预览共用一次进程检查、归档索引和完整会话发现；Grok 删除预览只枚举一次工作区，批内逐项定位并统计大小，执行仍重新定位全部同 ID 目录。原有执行检查和逐项结果保持。

Claude 的稳定定位键由项目相对路径和文件名身份生成，与正文解析独立。主列表、缓存／回退定位及删除索引共用目录过滤：同名主 JSONL（含正常或失效符号链接）拥有其附属目录，内部 JSONL 不作为独立主会话；子代理只读入口保持独立。精确匹配 `jobs/*/state.json` 的原生 ID、`sessionId` 或 `resumeSessionId` 后，先使用来源机器已有的 `claude rm` 清理后台记录及工作树；原生命令未支持或未成功时保留历史，不强制移除或停止原生进程。没有匹配后台记录时不需要 CLI。删除主 JSONL、同名专属目录、按 ID 定位的 file-history、tasks、session-env、debug、todos，以及项目索引、共享历史和会话登记中的对应记录。Grok 直接删除各工作区下的目标 ID 目录，并移除 active_sessions.json 对应登记；摘要缺失或损坏不阻止定位。

单条、批量和统一清理共用删除实现。统一清理先核验当前允许集、指纹和活动状态，再把固定目标交给 Codex／Claude／Grok 已有批量入口，合并共享索引写回。仅保留 cleanup.unifiedDryRun／cleanup.unifiedExecute 与渐进 cleanup.hiddenDryRun，旧独立 archive／hiddenExecute／dshArchive 入口及适配器已删除。缺失文件视为完成；权限、文件系统和数据库失败返回逐项 failed/residuals，继续处理其他独立目标及平台，不回滚整批；DSH 共享索引或原生运行状态变化仍停止相关写入。新执行不会因单项失败停止整批；移除恒为 false 的 stoppedEarly 响应字段。数据库修改按目标事务执行。原生程序之后新写入的数据在刷新后显示，不启动重复删除任务。

Claude 列表右键确认与批量删除共用原生清理入口。同批首次匹配后台登记才执行 rm 帮助检查，成功后复用至批次结束；下一批重新核验。帮助输出非阻塞读取、上限 64 KiB，等待最多 5 秒；单次 rm 最多 30 秒。超时或读取失败时 kill 并 wait 本次 helper，保留历史，不向原生会话或进程组发送信号，不自动重放。

Codex 账号隔离：Codex 0.168 起在新会话 rollout 首行写入 `account_scoped`，其历史与 resume 列表只按该行过滤其他账号创建的会话，不读取数据库。`threads.accountScopeStatus` 只统计带标记的线程和文件；`threads.accountScopeClear` 把首行中 Codex 写出的精确片段替换为等长空白，替换后的 JSON 必须等于原值去掉该字段，文件名、`session_meta` 与 `payload.id` 不一致或写法不同的文件记为格式不支持。明文 rollout 以 O_NOFOLLOW 读写打开、同一描述符复核后原地写入并恢复 mtime，Codex 只追加写入，inode、长度与历史偏移不变。压缩 rollout 先解压得到长度和预期摘要，在同目录以 zstd 3 级重编码临时文件，复制属主、权限与 mtime，同步并核对解压摘要后，在 Codex 协调锁内确认线程写入锁空闲、来源身份未变且没有同名明文文件，再原子替换；线程锁只在协调锁内探测，与 Codex 的取锁顺序一致。失败时删除临时副本；副本存续期间持有文件锁，进程被终止遗留的副本由下一次解除清理。Codex 的维护锁、协调锁和线程锁只以只读方式打开已存在的文件，从不创建；维护进行中整次返回错误，缺少协调锁或线程被占用记为忙碌。同一线程先处理原始文件，回退副本仅在原始文件可读、`payload.id` 属于该线程且已无标记时处理。配置的 Codex 数据目录即根目录，两个入口都不进入符号链接的 `sessions/`、`archived_sessions/`，也不跟随其下的符号链接。扫描完成后计时，单次调用约 20 秒后返回 `remainingFiles`，界面在仍有进展时继续调用。响应只含数量、线程 ID 与原因，审计只记数量；不读取 Codex 凭据。可选的 `probe.hooks.clear_account_scope` 由 Codex Stop Hook 在回应 Codex 之前、建立通知事件之前同步执行，通过原生数据库的父子关系定位本回合线程及后代，只处理明文原始文件；失败不影响 Hook 输出，压缩文件、回退副本和未安装 Hook 的机器由手动动作处理。解除改变 rollout 首行，该线程正在等待重试的 Codex 通知按来源已变处理，不再发送。Codex 若日后在恢复时校验账号，本功能不能使其通过。

cleanup.hiddenDryRun 保留 start/poll/cancel、扫描 ID 与游标和旧完整响应。只扫描元数据及原生父子关系，不核验正文或指纹；每页最多 100 项，候选总数没有业务上限。同源最多一个活动扫描，进程最多两个上下文；五分钟无请求释放。界面加载完整确认范围后允许执行，停止结果不能执行，切换机器隔离迟到响应。

DSH 归档清理纳入统一 CleanupUseCases、Linux RPC 与 FFI 入口，能力字段 dsh_archive_cleanup 可缺省为不支持，API 仍为 2。独立会话入口另由 dsh_sessions 能力声明。DSH_HOME 默认为用户 .dsh，以 storages/workspace.json（版本 2、3）归档名单为准，读取明文／Zstandard session 头，只有 origin 为 subagent 或 side 且 parentSession 可核验的后代随归档根入选，独立 fork 与 rewind 保留。预览可在 DSH 运行时读取，执行必须先退出 DSH；固定 id/archiveId 经重新核验后按叶节点优先删除：先清投影缓存与 `resume-pins` 中的对应项，再删专属目录和锁，子线程未清理时父线程保留并报告失败，可直接重试；仅移除成功身份的归档、置顶及工作区引用。后续新增归档不自动纳入，恢复或归属变化跳过，文件／索引并发变化停止相关写入，失败项目保留原因供重试。共享附件、项目和配置不清理，损坏或自定义持久化格式明确拒绝，缺少存储为空状态；systemd 仅对 sessions 和 storages 子目录授权写入，覆盖默认及自定义根。

Pi 空残余会话清理以范围 `pi_empty` 纳入同一统一预览与执行入口，候选条件、相对键校验和占用门槛见 [Pi](#pi)；不属于归档清理，也不进入隐藏扫描。`cleanup.unifiedDryRun` 接受可选的 `{"request":{"scopes":[…]}}`：不带时只回传 v2.1.43 既有的六个范围，先升级服务时旧版 App 不会看到、也不会自动勾选并提交它无法显示的 `pi_empty`；v2.1.44 App 明确请求全部七个范围。未知范围名被拒绝，旧版服务忽略此参数。

Claude 空文件、命名记录和仅元数据会话显示“暂无对话”；缺少 cwd 或版本不产生读取失败。Grok 优先读取 updates.jsonl，缺失时读取 chat_history.jsonl，映射用户、助手和工具调用／结果，复用分页、增量缓存、搜索和时间线。系统提示、system_reminder 和加密推理不作为普通对话展示。

## 远程连接与认证

Swift 界面只向 `agenthub-ffi` 传命令、参数及连接 revision。桌面读取用户 OpenSSH 配置及 Include 中的明确 Host 别名，实际连接交给系统 ssh，复用密钥、ssh-agent、钥匙串和跳板设置。桌面仅保存 Host、显示名称与 useSudo；需要交互认证时先在终端完成。原生层沿用命令 allowlist、协议 2 和能力验证。

当前机器保持一条自有 SSH 通道，固定执行 `/usr/local/bin/agenthub-webd rpc-stdio`，useSudo 时加 `sudo -n`。代理只转发至私有套接字：调用账号有自己的实例套接字 `/run/agenthub-webd-<账号>/rpc.sock` 时连接它，否则连接默认的 `/run/agenthub-webd/rpc.sock`；服务端监听 systemd `RUNTIME_DIRECTORY` 下的 `rpc.sock`。代理不打开数据库或启动扫描器。常驻服务继续承担通知、缓存和后台任务；systemd RuntimeDirectory 为 0700，套接字为 0600。请求使用带 ID 的 JSON 帧与四字节长度前缀，并发响应按 ID 配对，沿用 32MiB 响应限制。

切回本机、切换机器和退出均释放自有通道；断线显示重连入口，写操作不自动重放。连接 revision 隔离请求缓存、工作区、预览、选择、分页、滚动、标题、附件和折叠，迟到响应丢弃。仅尚未返回的写请求阻止切换；已受理作业继续在远端运行，返回该机器后从执行记录查看。jobs.list 只返回摘要，展开时通过 jobs.detail 读取完整日志，逐完整行解码和脱敏并保留尾行。

「安装并连接」经 SSH 发送 App 内置固定引导脚本，下载同版本正式服务包，复用可信公钥、签名验证及现有安装器。Ubuntu/Debian x86_64 自动补齐必要依赖；其他 Linux x86_64 需要已有 systemd 和依赖。失败按认证、依赖、下载、签名、安装或健康检查阶段报错，可明确重试；不修改 sudoers。能力验证核对连接修订号与目标，错误使用固定文案，不含原生异常、Key 或地址。

TCP/HTTP 管理监听、API Key 鉴权和限流已删除；旧 HTTP/Nginx、目录、配置和桌面钥匙串迁移由 v2.1.0 完成，本版不再执行。本机 Codex 桌面连接对话、发送队列与 CredentialAccess 已退役（存量钥匙串条目保留不触碰），业务审计独立保留。systemd 继续保留隔离及 Provider 数据根的精确 ReadWritePaths，另开放 Antigravity Hook 所在的 `~/.gemini/config`；受管 Hook 文件（Claude `settings.json`、Grok `hooks/agenthub.json`、Antigravity `hooks.json`）可写，凭据与其余配置使用可选 ReadOnlyPaths：Claude `.credentials.json`、`.claude.json`、`settings.local.json`，Grok `auth.json` 等配置，Antigravity CLI `settings.json`，以及 `~/.gemini/config/config.json` 与 `mcp_config.json`。可选写入路径只对服务启动时已存在的目录生效。Pi 只授权 agent 目录下的 `sessions` 与 `extensions` 两个子目录，覆盖默认位置及 `PI_CODING_AGENT_DIR`／`PI_CODING_AGENT_SESSION_DIR` 指定的自定义位置；设置 `PI_CODING_AGENT_SESSION_DIR` 时由它取代 agent 目录下的 `sessions`，不开放存放凭据的 agent 目录本身，因此没有对应的 ReadOnlyPaths。

更新任务与 Probe helper 使用内部 `ProcessCommand` 的 program/args 直接启动，不执行配置 shell 字符串。现行默认更新命令映射到固定包装器及参数；自定义 shell、环境赋值、管道、重定向和命令替换返回固定错误。任务名称、状态、输出处理、互斥与审计字段保留；备份清理直接运行固定 Python 参数，保留最近三份。序列化 command 字段仅保留兼容展示，不改变 wire shape；Hook/配置文本的 shell_quote 统一实现并保留既有引用策略。

按需恢复复用原刷新或请求，不增加轮询任务或连接修订号。同轮请求共享一个握手结果；读取最多重试一次，业务错误不触发恢复，写操作不重放，传输写失败与超时关闭旧通道。切换或退出后迟到握手不能恢复旧目标。启动时已保存的远程目标立即返回连接视图，首次握手在后台进行并由首个远程请求共用；远程不可达不阻塞界面显示。Probe 设置读取与保存、Bark 测试及 Hook 作业、事件与作业读取、Codex 归档／恢复和更新状态等桌面命令在既有有界阻塞任务池执行，不占用主线程。

桌面专属 remote.sshDelete 接收 revision 与 alias，返回更新后的 RemoteConnectionView，不接收前端文件路径。用户配置与 Include 按显式别名编辑，保留注释、权限、其他别名与密钥；系统配置不能删除。删除指令时同时移除其行尾注释，保留独立注释。逐文件写同目录唯一临时文件，保存前核对原文未变再原子替换；中途失败时报告已更新的文件数，不反向恢复已替换的文件。删除对应 AgentHub 记录，当前连接被删除时回到本机。

Linux 派发经 `rpc_dispatch` 直接返回 `Box<RawValue>`／`Result<Value, ApiError>`，出站通过 `ssh_rpc::write_raw_response` 三段流式写出帧头与 JSON 字节并附带单连接 `Semaphore::new(16)` 背压，客户端 `agenthub-ffi` 通过 `read_raw_response` 原文透传给 Swift `RpcSink`（保留握手、单次读重试与机器修订号隔离），无任何 HTTP 路由器或 `axum` 依赖。宿主进程存活性、工作目录、命令行与打开文件统一由跨平台内核探针（macOS `libproc` `proc_pidinfo`／`PROC_PIDVNODEPATHINFO`／`KERN_PROCARGS2` 与 Linux `/proc/<pid>/{cwd,cmdline,fd,stat}`，零外部 `lsof` 热路径阻塞）核验。仅常驻 `serve` 与 `probe monitor-errors` 使用双工作线程 Tokio，`rpc-stdio`、`health` 及各短时 CLI／Hook 子命令统一使用单线程 Tokio。作业日志按 CR、LF、CRLF 分记录，整条脱敏后在现有读取任务中累计 16KiB 或 200ms 写入，结束前排空。jobs.detail 的可选 includeOutput 默认为 true，所有后台轮询（包括终态）传 false，展开时读取全文，终态仍刷新相关状态。作业注册表仅持有互斥组；启动、等待或读取失败统一收尾，日志排空与终态处理后释放，无现成运行时时使用单线程 runtime。前端不改写文件名或地址，后端保留凭据脱敏。

## 通知与监测

设置读取、Probe 新鲜状态及被动扫描复用 config/env 元数据指纹缓存，原子替换或内容变化后刷新内存，读取失败明确报错。Linux 服务及 CLI 使用实际启动配置路径，设置保存、Hook 作业、状态检查与生成的 Hook 命令保持该路径。probe.status 的可选 refresh 参数用于手动刷新、保存完成及 Hook 作业终结，当前机器的查询缓存接收新鲜结果，普通轮询保持原快照和频率；桌面 FFI 状态始终读取新鲜配置。Hook 写回沿用原子替换并保留原文件属主与权限，监控每两秒比较文件指纹，扫描与投递使用同一份配置。

Probe 关闭时普通 Bark 待发项结束并清除加密正文，重新启用推进已有通道基线；显式测试只受 Bark 通知开关控制。错误监控的有效关闭／开启重置已有游标，首次扫描建立末尾基线，重新开启到首次扫描之间的错误也不补发；其待发项服从错误监控开关。Codex 普通反馈与异步问题基线随有效开关在保存事务内同步，监控／Hook 同步在同一事务内读取配置，来源复核只读基线，不用旧配置改写。

Codex 通知先按当前配置与旧去重记录判断通道关闭、事件开关关闭和重复事件，命中即返回原跳过结果；确定入队后才对 rollout 计算内容摘要并写入候选，重试前的来源复核保持。错误监控每轮读取上限为扫描函数已有的 1,000 行。Codex 会修剪每个线程的旧日志行；游标所指的行消失而行号仍能证明是同一个库时，从游标继续读，换库或重建的库仍只建立基线。安装／移除 Codex Hook 用 toml_edit 就地编辑 `config.toml`：只改 `features.hooks` 的值并移除 `hooks.json` 对应的过期状态表，其余注释、键顺序与文本逐字节保留；缺少 `[features]` 时追加到文件末尾，响应只在实际复制了备份时返回备份路径。

Antigravity 通知在本机 macOS 与远端 Linux `agenthub-webd`（只读离线 `antigravity-cli`／桌面存储，`LinuxServerApi` 开放 `antigravity_notifications`）同步运行，两端都可安装 `~/.gemini/config/hooks.json` 受管 Stop Hook 即时推送，提问与授权等待没有 Hook，由监控发现；DSH 的通知仍仅在本机运行（`dsh_notifications` 仅由 macOS 桌面声明），协议仍为 2。每种来源提供总开关及完成、失败、需要回复、需要授权四类开关，默认关闭，沿用现有 Probe 间隔、数据库、持久化认领和加密队列；存量开启 Antigravity 通知的实例首次扫描 CLI 存储时持久化一次性 `antigravity_cli_resume_cutoff_ms`，跳过升级前历史会话。

Antigravity 通知优先从已运行且同用户的原生 language server 读取摘要、轨迹及执行段元数据（限回环并禁止代理和重定向），桌面未启动或会话位于 `~/.gemini/antigravity-cli` 时回退离线 SQLite／转录快照，统一产出完成、`ask_question`／`RequestFeedback`／正文追问需要回复、权限等待及重试结束后的明确错误终态；子代理 `Stop` Hook 识别后静默忽略且 `scan_one` 对串联 Hook 结算延迟做有界重试，Linux 离线时 Stop 先于目标落盘同样有界重试。服务未运行不阻塞离线 CLI 扫描，身份不明或读取损坏在 Probe 来源状态显示异常。

DSH 复用标准存储边界，读取 v4 JSONL 或逐帧解压追加的 Zstandard，未写完整的尾部等待下次扫描，完整记录按序列核验。turn/start 与 turn/end 决定主回合终态；approval/asked 与 approval/decided 配对授权；ask_user_question 调用、结果及 user-question-reply 身份配对问题。超时返回 pending 的异步问题跨正常回合结束仍保持待回复，实际回答、取消或明确失效解除。DSH 事后补写的 `interrupted`／`forked` 结束记录只收尾、不通知，也不要求配对的开始记录；重新打开会话写入的 `session/end-seed` 使未结回合、待决请求与后台命令失效，已产生的事件保留。子代理、旁支、归档和 fork 继承范围不产生主线程通知。不认识的记录与结束原因跳过，不影响后续回合；其中结束原因及 `turn/`、`approval/`、`job/`、`user/` 类记录可能改变上述状态，计入来源的读取异常数，会话照常通知。不支持的会话格式版本、序号不连续及损坏记录仍显示读取异常。通知来源扫描以 1 万条为限，该限制不用于普通列表。

Pi 通知由 `pi_notifications` 声明，本机 macOS 与远端 Linux 均运行，提供总开关 `notify_pi` 及 `notify_pi_completion`／`notify_pi_failure`／`notify_pi_reply_needed`／`notify_pi_authorization` 四类开关，默认关闭；连接未升级的服务时这些键缺省，按关闭读取且不影响其余设置。终态取活动分支上最后一条助手回复，其后已有新的用户消息则不通知，不要求回复前有用户消息：`stop` 为完成，正文为空时使用默认文字「Pi 已完成本轮任务，请打开 Pi 查看结果。」；`error` 与 `length` 为失败（`length` 的正文为「回复因长度上限而中断」），其后有指向它的 `context_edit{replacement:null}` 即视为已撤销，不通知；`aborted` 不通知。`agent_end` 之后 pi 仍可能自动重试、压缩后重试或续跑排队消息，只有 `agent_settled` 才是最终空闲：有有效登记时，只在登记为 settled（且非 aborted）、且当时记下的叶不早于该终态回复时产生事件，回复之后只有压缩、改名等非对话记录也算，例如 pi 回复后自动压缩再 settle（取不到叶时退为比对时间）；登记为运行中时等待。没有登记时属于推断，`stop` 需要文件静止 15 秒，`error`／`length` 需要静止 75 秒（涵盖 pi 默认最长 60 秒的重试退避），确认会话已无 pi 进程占用时立即视为终态。会话未能完整读取（超过 512 MiB、单行超过 64 MiB、记录超过 200,000 条等读取错误）时，该会话的扫描记为错误并保留游标，不依截断的内容通知；会话目录或文件暂时不可读同样计为扫描错误。需要回复／需要授权只来自登记中未结束的对话框，不从会话文件推断；只算执行中打开的（登记为运行中，或打开时间不晚于最近一次 settle），闲置时打开的扩展菜单不通知：`confirm` 为授权，其余为回复，标题取对话框标题；pi 的对话框没有原生 ID，重叠时合并为一段等待，由扩展为每段等待生成稳定身份。终态尚在宽限或等待 settled 时，游标停在该回合之前，事件实际产生后才推进；对话框事件的位置固定为其开始前最后一条记录之后，文件继续增长也不变，同一位置的连续对话框以各自身份区分。新会话在发出第一条消息之前，pi 尚未建立会话文件，此时弹出的扩展对话框没有可归属的会话，不通知。首次启用与重新启用建立基线，不补发历史。

Pi 受管扩展是 agent 目录下的 `extensions/agenthub-status.ts`：内容随版本内嵌，安装时只替换状态目录与唤醒命令两处占位，文件头带受管标记和正文摘要。扩展只做两件事，并自行捕获全部异常、不向 pi 抛出。其一，在 `session_start`、`agent_start`、`agent_settled`、`ui_prompt_start`／`ui_prompt_end` 与 `session_shutdown` 时以临时文件加改名串行更新 `agenthub-status/<pid>.json`（目录 0700、文件 0600），记录 pid、进程启动时间、会话 ID 与文件、cwd、运行状态、settled 时的叶、未结束的对话框，以及有唤醒命令时的 `wake: true`；退出时删除登记，启动时清理已死进程的残留，没有会话文件（`--no-session`）时不写。其二，本机 macOS 与 Linux 都在 `agent_settled` 与 `ui_prompt_start` 以脱离的子进程执行 `agenthub-webd --config <配置> pi-hook <会话 ID>`，唤醒一次针对该会话的扫描、入队与投递，沿用 Hook 的五秒看门狗。`pi-hook` 的会话 ID 是可选位置参数：带 ID 时用已验证登记的 `sessionFile` 直接定位，复核身份后只读该文件，不建立全部来源；旧扩展不带 ID 时退回全量扫描 Pi。没有 `wake` 的旧登记（扩展未更新或未 `/reload`）由监控在登记变化后读取，两次检查之间开启又关闭的对话框不通知。`pi.extensionStatus` 返回所选机器的安装状态；`pi.extension` 的 install／remove 须带 `confirmed`，请求不接受路径，拒绝符号链接、硬链接、非普通文件以及没有受管标记的同名文件，原子写入后读回比对。serve／monitor 启动时，文件存在、标记摘要与正文相符但与本版内容不同就自动重写；被用户改动过的文件保留不动并报告未安装，本机与 Linux 各自渲染内容。未安装扩展、以 `--no-extensions` 或其他 `--agent-dir` 启动，或扩展安装前已在运行且未 `/reload` 的 pi 没有登记：只有按推断产生、带宽限延迟的完成／失败通知，其工作目录下未能确认的会话视为占用不明。

设置保存与原生平台／Bark 启用基线在同一事务完成，首次 Hook 按保存时间排除历史。重新启用重建该平台流游标，保留已投递身份；单会话 Hook 只更新所见流，不标记全量扫描完成或覆盖全量统计。两者首次启用及重新启用建立基线，不补发历史；按来源、会话和回合／请求身份认领，同一请求不因摘要变化重复发送。首次发送及每次重试前读取原生状态，恢复执行淘汰旧失败，已处理问题／审批清除重试正文；正常完成沿用既有有效期补发。无法复核时按来源待定等待，不猜测终态。

Hook 按 Provider 筛选待发队列，带会话 ID 时再只取本会话，然后才限量、解密和领取，其他会话的待发项留给监控循环；没有会话 ID 时退回该 Provider 全部。后台全量轮询不加来源筛选。Grok、Antigravity 与 Pi 的 Hook 共用同一个带可选会话 ID 的入口：`grok-hook` 不收参数，从 stdin JSON 依次取 `sessionId`、`session_id`，再退回环境变量 `GROK_SESSION_ID`，经 core 按 ID 扫描只读该会话（复用来源定位与校验，不全量扫描）。Grok 等 Stop Hook 返回后才结束回合，并把它的输出当作是否停止的决定，因此前台只读完输入、派生脱离的子进程，随即无输出返回；子进程先于目标回合的结束记录落盘时，在 4.8 秒预算内有界重读。脱离的子进程都自成进程组，不随宿主或终端结束，同受五秒看门狗约束；派生失败由监控循环补上。失败数与待发数由单次分组查询汇总，状态口径、平台过滤及 Provider 顺序保持。扫描入库后仅保留 Grok 当轮全文快照；Claude、Grok Bot、Antigravity、DSH、Pi 继续按原路径复核来源。

通知缓存快照的事件数组由不可变 Arc 共享，缓存命中及流复制不再深拷贝正文；序列化数组形状和投递语义保持。

通知首发、重试、Hook、CI 与 monitor 共用配置读取回调；服务端和文件入口复用按 TOML／env 文件身份、修改时间及长度失效的既有缓存。原生扫描入库及 Bark 启用同步在设置保存所用事务内重读配置，避免旧扫描覆盖新启停基线。监控的两个循环每次醒来都检查配置文件，变化后立即以新配置完整扫描。来源检查结束及每段发送前读取当前开关和目标，排队事件保留原目标指纹；身份解析不会将旧事件改投新目标。配置读取失败沿用错误处理。

原生通知待发正文用既有 SecretBox 加密；交接到 Bark 重试队列后清除原生正文副本，终态只留身份、结果和界面短摘要。保留期清理包括 unknown，保护待发、重试和当前游标仍需要的去重身份，Antigravity 游标推进后再淘汰旧身份。会话身份或游标未变时不更新该行；原生待发队列使用 pending／delivering 局部索引；同一 `notification_event_key` 在 probe_events 只有一条：Hook 与轮询先后上报时沿用已有的一条，更新投递结果并保留较完整的摘要，旧库中已有的重复记录不清理。通知结果按实际变化的事件键更新关联 probe_events、原生投递和错误事件，借助 JSON 事件键及 event_id 索引避免历史全表扫描。没有状态变化时不执行结果回写，必要扫描状态照常持久化。原有三项通知关联索引与后续新增的四项增量索引（审计／作业时间、原生投递更新时间及 Claude 会话局部索引，合计 7 项）均在现有迁移锁内幂等补建，schema 保持 3。

Mac 普通启动和保存设置使用非强制 kickstart；仅 helper 内容变化且服务已加载时执行一次 kickstart -k，plist 变化仍沿用 bootout／bootstrap。

桌面 App 与 monitor 共用 `Config::load_runtime`。新环境在既有受限 env 文件中生成独立随机密钥；有效密钥继续使用，缺失私有密钥、损坏配置及解密异常明确报错并保留数据。旧开发密钥迁移已移除；不提供桌面加载失败的密钥回退。

事件识别与 Bark HTTP 投递分离。Codex 错误绑定规范主任务身份；普通自然语言反馈仅在确认终态后本地识别，monitor、Stop Hook 和完成入口共享 `assistant_question` 与持久化认领。Grok 使用主回合结束证据；本轮启动的后台命令仍在跑时各平台的完成一律[暂缓](#后台命令与暂缓完成)；Claude 轮询要求明确终态且无 pending tools，空完成内容回退到本回合最后一段助手回复。兼容警告继续可读，仅致命解析/身份错误禁止扫描。

原生 Codex 问题解析位于 `codex/user_input.rs`，统一同步 question、异步 title 和字符串/对象选项。tracker 以原始 turn/call/question 身份配对完整回复，处理明确取消与替换；工具确认、背景进度或正常完成不能关闭尚未回答的问题。异步 monitor 独立于列表状态，与 Hook、passive、Stop 共用发送前复核。启用基线和原子 per-call 认领保证首次跳过旧历史、部分回答不产生新身份，重启/TTL 过期不重发已确认调用。

Codex Stop Hook（`probe hook-stop`）的前台只做 stdin 读取与账号隔离解除，把原载荷经 stdin 管道交给脱离的子进程后，固定输出 `{"continue":true,"suppressOutput":false}`；取证、入队与投递都在子进程内，不拖住 Codex。输入或配置无效、派生失败及五秒看门狗到时，回应不变。Codex 不读取成功 Hook 的 stderr，投递结果只记入事件。

漏掉的 Codex 完成由 `codex_completion_monitor` 在提问监控之后补上。它与提问监控共用主线程清单，只读上一轮之后有变化的 rollout 尾部，以线程自己最后一个回合的 `task_complete` 为证据：带 `error`、状态不是完成、中断、其后已有新回合或用户消息、`completed_at` 缺失或早于本线程创建时间（fork 复制来的历史）、正文是计划或提问的都不补；子智能体与内部任务不读取。回合结束后先留 6 秒给 Hook，超过 24 小时的不补。Hook 与对账读到的正文可能不同，去重键因此不同，所以两者在同一事务内先认领 `settings` 中的 `probe_completion_delivery:<线程与回合摘要>`：对账只领取无人认领的回合，领取后迟到的 Hook 作废；同一回合因其他 Hook 续跑而多次 Stop 时仍按原去重键判断。认领随其他投递标记清理，至少保留 7 天，长于补发范围。启用基线 `probe_completion_baseline` 独立于提问：首次启用、重新启用及升级后第一次运行都从当时算起，不补发历史。补上的完成照样遵守暂缓规则与发送前复核。

Claude 轮询复用 provider monitor 游标；已核验 owner 为 busy 的当前完成事件保留在原生加密待发队列，就绪后才领取 Bark 发送任务，不消耗发送次数或阻塞有效 Stop hook；busy 早于本回合终态时也要等（可能有其他 Stop Hook 让回合继续），登记一直不更新则在终态后 10 分钟放行；已明确撤销且尚未被原生发送者或 Bark 领取的完成候选直接结束并清空密文，不创建可见完成事件。来源读取失败的事件不领取，留到下一轮且不影响其他通知，事件时间超过 1 小时仍读不到则结束；领取之后由投递队列等待来源或重试。仅明确完成／失败、未解决 AskUserQuestion、等待批准的 ExitPlanMode（正文为计划内容）或绑定 pending 主工具的权限请求符合条件，不从普通 pending tool 猜权限。回合结束时仍有原生子代理或工作流未完成（`turn_duration` 的待决计数、Stop 载荷 `background_tasks` 中的 `subagent`／`workflow`，或已核验 owner 为 busy）的，不算线程完成。带自己 `origin` 与 `promptId` 的原生唤醒记录开始独立的通知回合，但不成为用户消息、标题或时间线刻度。带 `agent_id` 的 Stop／StopFailure 属于子代理，不为会话通知；待回答原生提问对应的权限通知按该提问认领。解析器保留有效分支上先前回合的终态，后续新用户消息不清空未暂缓过的旧完成，增量游标可补发未处理事件；一轮共享扫描或按目标读取完成投递复核，避免每项全库重扫。

`claude.hooksStatus`（读取）与 `claude.hooks`（写入）是共享动作，经 FFI 与 Linux RPC 对所选机器执行，服务端由可选能力 `provider_hooks` 声明。`claude.hooksStatus` 只收 `{provider}`（多带 `request` 即拒绝），`claude.hooks` 收 `{provider, request: {action, confirmed}}`；`provider` 必填（`claude`／`grok`／`antigravity`），参数内外层都只接受 JSON 对象（数组等位置形式被拒绝）、拒绝未知字段且不接受路径，配置位置取该机器实例自己的 Provider 路径（`CLAUDE_CONFIG_DIR`、`GROK_HOME`、`~/.gemini/config`）与实际启动配置；`claude.hooks` 的 `request.action` 只有 install／remove 且须 `confirmed: true`，`status` 被拒绝。旧服务缺 `provider_hooks` 时 App 不发送这两条命令，该机器的 Hook 列只读并提示升级服务。安装须 Probe 页明确确认，App 安装和服务部署都不启用；受管条目须完整符合「本程序 `--config` 单一可还原的配置路径 专属子命令」的现行 shell 格式或旧 exec 格式；运行本程序与专属子命令但另带参数等无法识别的条目保留不动，并以 `blockedReason` 报告冲突，安装与移除拒绝执行。结构化合并并原子替换，保留用户／插件 hooks。安装、修复、移除幂等，格式错误或并发修改停止。安装、移除与启动修复前复核账号：账号只按元数据核对、先于读取内容，已存在的受管根目录与设置文件属主必须是服务的有效 UID（即服务账号与代理执行账号相同），否则拒绝并说明原因；他账号的私有目录或无权读取的文件同样回账号说明（状态回 `blockedReason`，安装／移除回错误）；缺少的子目录由同账号建立。只读文件系统（目录在服务启动时不存在）提示由服务账号建立目录后重启服务。Antigravity 只有 `agenthub` 命名空间内有可辨识的受管条目才算受管，同名但无法核实归属时跳过并报告，不整块覆盖也不删除；分组的 `enabled` 与条目格式分开判断，`enabled` 不为 `true` 时不算有效安装，启动修复保留用户的 `enabled: false`，只有确认的安装才设为 `true`。`ClaudeHooksStatus.installed` 表示有效安装：条目齐全、为当前格式、指向本实例的程序与配置，且未被 Claude 的 `disableAllHooks: true` 停用；停用时另回 `disabled: true`，归属冲突、账号不符或只读时回中文 `blockedReason`。Orca 等工具写入设置时不做并发核对，若覆盖掉 AgentHub 条目，状态回到未安装，通知改由监控发现。Pi 扩展的 `pi.extensionStatus`／`pi.extension` 同为共享动作，只在所选机器的固定路径写入内容固定的文件，不接受客户端路径或内容。

受管 Claude 与 Grok hook 是单一 shell 命令字符串 `'<程序>' --config '<配置>' <子命令>`（单引号包裹，内含单引号写作 `'\''`），不写 `args`。Claude Code 支持 exec 形式，但 Grok 的解析器只执行 `command`：旧 exec 形式在 Grok 下从未生效（路径含空格直接失败，否则以不带子命令的程序退出码 2 结束，Stop 会被当成阻挡），而 Grok 默认也执行 Claude 设置中的 Hook。`command` 为程序、`args` 为 `--config <配置> <子命令>` 的旧 exec 条目视为旧版受管条目，安装时移除并写入新格式；serve／monitor 启动时以实际启动配置路径修复 Claude、Grok 与 Antigravity，只重写能核实归属的过期条目；归属判定与写入在设置锁内基于同一份快照，写入前该文件若已变化即放弃。Claude 条目保留 `async: true`，Grok 不加；handler 自行限制总时间五秒，不依赖异步 timeout 字段，不输出审批、模型上下文或唤醒指令。Stop 使用 last_assistant_message；Notification 的 permission_prompt 为授权，elicitation_dialog／elicitation_url_dialog／agent_needs_input 为回复；StopFailure 仅使用过滤后的错误类别。只观察的 `PermissionRequest`（matcher `ExitPlanMode|AskUserQuestion`）不输出决定、退出码为 0：`ExitPlanMode` 为需要回复且正文取 `tool_input.plan`，`AskUserQuestion` 为需要回复，均立即推送；其他工具权限仍走 Notification，在约 6 秒无操作后触发。PermissionRequest、Notification 与转录轮询共用 prompt 级键与别名，同一提示只送一次。外来 payload（Grok 兼容模式触发、转录路径不在 Claude projects 内）静默拒收，退出码保持 0。idle_prompt 不独立提醒，仅在尚未通知完成、未被启用基线覆盖且可核实终态时作为完成兜底，同样受暂缓约束；以 API 错误结束的回合不会再有完成，其闲置提醒直接结束。

hook 先进入现有加密队列，再至多进行一次有界发送，重试由 monitor 处理。Hook 执行时 Claude 往往还没写完转录：身份或终态未就绪、owner 仍为 busy 时，Hook 每 250 毫秒重读一次，最多 8 次，且不超过可用时间的一半（其余留给发送），仍未定案才交给队列。Stop 不等于回合已结束，不论是否带任务清单，都与轮询共用同一套终态与暂缓判断。prompt_id 与 transcript promptId 必须经原生映射验证，消息 uuid 不能代替 prompt ID；不明确时保留队列等待核验。去重绑定机器、Provider、会话、文件来源身份、prompt 和类别；仅 Claude hooks 及其同机轮询每回合每类认领一次，兼容旧投递键与成功记录。已确认回复／授权不因新回合撤销；完成还须具备对应回合终态，保留有效分支上较早回合的完成补发，暂缓过的除外。StopFailure 为 API 错误结束的候选；Hook 首次处理、首次发送与每次重试均核验当前主回合、执行活动及终态，轮询失败使用相同规则。新回合、同回合恢复、成功或取消使旧失败过期并清空待投递正文；普通元数据追加和仍打开的进程不表示恢复执行；独立后台命令只暂缓完成，不影响失败、回复与授权。身份或终态未写完整时按来源待定等待；授权通知收到 60 秒后转录仍没有对应调用的，按普通授权推送。Codex 的逐问题身份、Stop、PreToolUse 与问题跟踪不变。

监控分成扫描与投递两个循环，各自每 2 秒醒来，Linux 服务与 Mac monitor 共用同一实现。扫描循环比对各来源文件的戳记（只 `stat`，不打开，来源根目录以下不跟随符号链接），有变动才读取；它只负责入列，发送全由投递循环完成，推送服务停滞不影响发现。

- **监看的文件**：Claude 为主转录与 `~/.claude/sessions/` 的进程登记；Grok 为 `summary.json`、`events.jsonl`、`updates.jsonl` 与活动登记；Grok Bot 为账号、名册与各副本切片；`agy` CLI 为索引库、会话库、转录与 `presence`；DSH 为两种会话日志与 `storages/workspace.json`；Pi 为会话文件与状态登记；Codex 为状态库、错误日志库与近期 rollout。SQLite 含 `-wal`，比对时不取 ctime。目录变化时才重新列举；每个来源只比对最近写入的 200 个会话，更早的由目录、登记或索引的变化带出，最晚由对账补上。
- **读取范围**：Claude、Grok 与 DSH 只读有变动的会话，其他来源整体读取。
- **确认**：戳记在读取前取得，读取期间的写入留给下一轮。读取或入库失败、`NativeScan` 标记证据未齐时，`poll_seconds` 后完整重读，文件再变则立即重读。Codex 错误日志读满一批就接着读，补完成的 6 秒宽限期满即复查。
- **对账**：每个来源至少每 `max(poll_seconds, 300)` 秒完整读取一次，按系统时间计，睡眠唤醒后立即补上。启动后，以及配置文件、数据库或数据根变化后，先完整读取一轮。停用的平台不监看。
- **投递**：扫描有结果时立即唤醒，否则每 2 秒查一次到期的重试。暂缓复核、中断投递恢复与仍在等待会话的事件每 `poll_seconds` 处理一次；回合刚结束 10 秒内的事件每 2 秒复查。
- **`poll_seconds`**：只决定上述重读与复核的间隔，以及 Antigravity 桌面端的探测间隔——它的回合状态只在内存中，没有文件可监看。

扫描不看 Hook 是否安装，Hook 只让通知更快。扫描 Claude 时才判断 Hook 是否有效（与 `installed` 相同，`disableAllHooks: true`、条目被覆盖或指向其他实例都算无效），用来选用与 Hook 相同的去重键。UI 的会话列表与实时态势仍由 App 拉取。

### 后台命令与暂缓完成

回合结束时仍有本轮的后台命令在跑，该回合的完成通知先暂缓。本轮的命令指最后一则真人消息之后启动的命令：自动唤醒、自动续跑与后台任务通知不算真人消息，此前启动的长驻命令不暂缓，也不影响放行时间；启动位置不明的按本轮处理。初判、复核与静默时间都按这一范围。事件先分类再判断是否暂缓：失败、需要回复、需要授权照常推送。

完成事件照常产生，游标照常前进，入列时写为 `probe_notification_deliveries` 的 `held` 状态：正文沿用既有加密，并在此时绑定投递目标、事件时间、来源证明与去重身份。领取与重试只认 `pending`，所以 `held` 不占每轮名额、重试次数、来源等待时间和投递有效期，也不挡其他通知。Hook、闲置提醒与轮询共用同一去重身份。监控每 `poll_seconds` 逐项复核：

- **继续暂缓**：命令仍在运行，或状态读不到。未知不当成已退出。
- **放行**：命令全部结束且其后 15 秒内没有新回合，或确认会话进程已退出。转为 `pending`，补推一次；首次发送与每次重试前再确认会话没有新回合。
- **作废**：平台已开始新回合，或用户已发出新消息，由新回合自己的终态推送。没有暂缓过的历史完成不受影响。
- **到期**：自回合结束起最多 4 小时，到期补推一次。

更换设备、关闭完成开关或停用平台时，`held` 一并作废，不改投新目标。服务停机后重启时早已超过上限的直接作废，不补推旧消息。v2.1.46 及更早版本不认 `held`，回退后这些通知不再送出，也不会误推。补推的时间精度取决于 `poll_seconds`；本轮启动的开发服务器持续运行时，本轮的完成最多晚 4 小时。

各平台只回答本轮的后台命令是否结束：

| 平台 | 判定来源 |
| --- | --- |
| Claude Code | 带 `origin` 的自动唤醒不移动这条界线，回合中途送出的真人消息会。Stop 载荷 `background_tasks` 以任务 ID 对上转录中的启动记录，对不上的算本轮的。没有该清单时看已核验登记的 `status:"shell"`：只有转录显示仍在跑的都是更早启动的命令才不暂缓，否则暂缓；monitor 由转录中的启动与结束记录补判。`shell` 与 `busy` 分开判断，不套用 busy 的规则；登记停在回合结束前的其他状态时最多等 3 秒；唤醒回合开始即把上一回合记为等待过后台，由更早的命令唤醒的除外 |
| Codex | rollout 的 `world_state` 中 `command_sessions` 增量记录（按顺序合并）与 `CommandExecution` 结束记录。启动位置取首次列出该命令的记录，压缩后的完整重列不算新启动；真人消息取 rollout 的用户消息，Stop Hook 续跑（`<hook_prompt>`）与定时自动化（`<heartbeat>`）除外。命令结束不会唤醒新回合，由 AgentHub 补推；`codex exec` 与关闭的终端不记录命令结束，以线程写入锁已释放判定退出；`shell &` 没有原生证据。Stop 缺回合 ID 时取已核实的终态回合，仍无法确定则不暂缓 |
| Grok Build | `updates.jsonl` 的 `background_tasks`、`task_backgrounded`／`task_completed`，按任务 ID 跨回合跟踪，启动位置取任务首次出现的记录；回合由真人还是自动开始，按 `turn_completed` 的 prompt ID 前缀区分，回合中插入的消息（`interjection`）算真人消息；唤醒回合没有正文时，仅在能证明由同一任务唤醒才沿用旧正文。会话进程与 leader 都不在才算退出。格式取自 Grok 开源代码，未经真实样本核对 |
| Antigravity 桌面 | `notFullyIdle`、进程比对与任务日志；按命令步骤与 `USER_INPUT` 步骤的先后划分，`SYSTEM_MESSAGE` 不算真人消息，更早的命令仍在运行时不再单凭 `notFullyIdle` 暂缓；命令进程仍存活时不按静止时长放行，系统消息只认「结束」格式，桌面退出后仍可放行 |
| agy CLI 与离线存储 | 转录中后台任务的开始与结束、会话数据库中的步骤状态（未关闭的步骤按回合结束时距命令启动不足 4 小时才计入）、`presence` 锁；按转录的用户行划分，没有转录时取数据库的用户步骤；`IsDaemon=true` 不算。没有锁文件时不推断退出 |
| DSH | 本会话 `bash`／`pwsh`／`pty-send` job 的 `job/registered`／`job/settled` 配对与 `session.lock`，排除继承记录；按登记与最后一则用户消息的先后划分 |
| Pi、Grok Bot | 没有后台命令的原生证据，不适用 |

### 摘要与 Bark 投递

所有通知来源共用摘要格式：标题 Provider｜状态｜线程标题，状态仅完成／需要回复／需要授权／失败，缺失标题回退项目名再固定名称。正文先完整脱敏，再去 Markdown、代码块、工具输出及内部元数据，最多四个非空行、300 个 Unicode 字符；一旦确定截断便停止整理后续正文，保持空白和省略号规则。仅完整有效的图片语法被删除，普通感叹号、数组和未完成图片文字保留，链接文字复用内联标记与控制字符清理。不附线程／回合 ID。每个新事件一条摘要；group 为既有前缀加 Provider，回复／授权 level=timeSensitive，其余 active，保留声音与合法显式 URL，不构造 AgentHub 深链。

Bark 保存和发送前共用 URL 校验。HTTPS 拒绝回环、未指定、链路本地、IPv4 私网、IPv6 ULA 及对应映射地址；拒绝数字 IP 别名、非法 authority 和 URL 凭据。保留普通 HTTPS 主机名与真实 HTTP 回环服务，不作 DNS 解析。无效配置保留原值并停止投递，不改用默认服务携带原密钥发送。

`bark` 使用 HTTP/1.1 连接池（reqwest 未启用 `http2`）并禁重定向，分类 DNS、连接、TLS、超时、读取、HTTP 及业务拒绝；已知永久 APNs 错误优先。原始异常仅用于内部分类，对外保留安全分类、状态码、耗时、次数及匿名关联，不输出 Key 或正文。

`notification_delivery` 将不可变请求加密入队，事务化认领／确认／事件回写；新事件保存单条摘要，旧在途请求仍按原内容和分段确认继续，不重新格式化。租约持有者才能确认，过期租约只恢复未确认内容。成功项不重发，稳定通知 ID 由机器实例、事件与分段组成；保留默认关闭、Provider 开关和启用基线，不清空数据库或凭据。

来源待定与发送失败分开计算：

- **来源待定**：来源尚未就绪、暂时读不到，或核对来源时进程中断（尚未发出 HTTP 请求）。归还租约，不计次数，结果也不算未知，约 2 秒后再核对；自入列或暂缓放行起最多 10 分钟，期满以失败结束并保留原因。已真正发送过的，从来源变为待定时起算。
- **发送失败**：网络失败、结果未知与明确的临时拒绝。等待 15 秒、1、2、5 分钟，之后每 10 分钟，加 ±20% 抖动，不限次数；自首次真正发送起 2 小时内有效，尊重 Retry-After，超出剩余期限即终止。

Hook 短等待，后台每轮最多领取 10 项。单项出错只记录警告，不影响同轮其他项；推送服务连不上（DNS、连接、TLS、超时）时结束本轮，其余项不领取、不计次，留到下一轮，原生事件的交接同样如此。重试在来源验证前后检查当前配置、身份、开关、目标与事件有效性。正常追加以原始前缀和文件身份复核，不因长度变化取消。Codex 事件入列时读不到 rollout 的，恢复可读后补上来源证明，此时事件所属回合须仍是最后一个回合。Codex 提问只在首次发现时要求所属回合在 10 分钟内结束，入列后只要仍未回答就不因时间久而作废。结束清除队列正文，同一 UI 事件更新状态。旧终态失败/未知不回放，新网络未知可在有效期内重试且可能重复提醒。主动测试使用独立身份和同一队列，只推进自己这一项，最多 3 次、约 2 分钟内结束，最终未受理以失败退出；受理不代表手机实收。测试只使用已保存的设置：界面有未保存的 Bark 修改时先保存，保存失败不启动测试，未保存的 Key 不显示为已配置。

## 大小统计与资源预算

`session_storage` 只统计已验证归属的逻辑字节，不读正文或计算完整内容哈希。Codex 统计 rollout，Claude 统计主 JSONL 及同项目内确认身份的同名会话目录，Grok 统计专属目录；独立线程、共享数据、工作目录和外部附件不计入，不跟随符号链接。

Antigravity／DSH 列表在筛选、排序与截取后才请求大小；详情与最终删除确认继续按需统计。DSH 附件读取、Antigravity 删除预览摘要及清理允许集、Claude／Antigravity／DSH 失败预览摘要不再统计大小。六个平台摘要的可选 `storageSize` 使用 bytes/scope/status，未知不等于零。普通追加可复用身份缓存；截断、替换和归属改变立即失效。后台扫描收尾按同一规则复核，扫描期间的追加保留本次结果，替换或截断不发布。K/M/G 按 1024 换算，颜色按准确字节：小于 100MiB 绿色，100MiB 至不足 300MiB 琥珀色，至少 300MiB 红色。未知灰色，部分结果按确认下限分色并保留 ≥，提示准确字节和不完整状态。

固定预算由 Rust `resource_limits` 与 Swift 缓存常量命名管理，不是设置项。每个 JSONL/普通读取缓存默认最多 64 个来源，Codex 活动扫描与 Grok 摘要为 2,000 个来源；以下字节数独立计重，条目与字节上限先到者生效：

| 缓存或工作 | 当前预算 |
| --- | --- |
| Codex 正文 / 活动扫描 / session index | 128 / 8 / 16MiB；活动扫描（`SCAN_CACHE`）按结构与嵌套字符串／问答堆容量真实计重，至多 2,000 个线程驻留，超出条目或字节预算按 LRU 淘汰 |
| Codex 线程行 / 子线程关联 | 4 / 1MiB；子线程关联最多 2,000 个来源。问答与活动共用一份扫描 |
| Claude 正文 / 列表摘要 / 通知扫描 / 追加解析状态 | 160 / 8 / 32 / 32MiB；列表与通知共用一次解析，列表摘要与通知扫描不限条目数 |
| Claude 输入文件 / 单条记录 | 512 / 32MiB |
| Grok 正文 / 活动 | 64 / 2MiB |
| 原生通知派生读取 | 各 32MiB；DSH 不限条目数，沿用空闲释放 |
| Antigravity／DSH／Pi 历史与时间线 | 合计 32MiB、64 项 |
| DSH 折叠摘要 | 8MiB、2,000 项，按旧项淘汰 |
| Pi 折叠摘要 / 活动分支状态 | 8MiB、2,000 项 / 8MiB，按旧项淘汰 |
| 历史变更记录 | 64 个 revision，合计 4,096 个变化身份；超限要求安全刷新 |
| 大小缓存 / 队列 / worker | 512 项 / 128 项 / 2 个；TTL 30 秒 |
| 单次目录统计 | 10,000 项、16 层、250ms |
| 阻塞读取 | 按可用并行度限制为 2–4 个 |
| Swift 阅读器已挂载行视图缓存 | 最多 128 个已渲染单元格，配合增量行高表与 Lucide 图标光栅缓存 |

Antigravity／DSH 时间线随历史快照生成，按实际分配容量计入现有缓存预算；revision 在快照生成时按实际内容计算，不新增增量变更日志，保留保守旧页重读。Antigravity 在线缓存修订只依据会话 ID 与摘要，终态判断复用来源层结果，身份、解析或提前空页错误明确返回且不进入缓存。分页以首批总数为目标，末页允许因原生追加超出目标，不设 50,000 步硬上限；仅服务不可达或无在线内容时回退离线。

各读取缓存共用 5 分钟空闲释放入口，常驻监控每 60 秒检查一次，不受轮询间隔影响；实际发生缓存淘汰时在 Linux glibc 下触发 `malloc_trim(0)` 归还空闲堆页，空轮询不触发；释放缓存引用后再次读取按原数据重建。

DSH／Grok 通知派生条目只在内容变化时计重并维护总量，Grok JSONL 缓存使用共享不可变数组。扩大 DSH 缓存覆盖可能增加驻留内存。上述缓存各自计重，**不是进程内存硬上界**：正在引用的 Arc 快照可能暂时不可淘汰，解析、响应序列化、已渲染的 `NSAttributedString`、AppKit 视图与并发请求有额外内存；App、helper 和远程服务又是独立进程。目录条目按数目而非完整堆内存计重，隐藏扫描预算见管理章节。超大快照可返回但不长期保留；不能以改变成功读取行为的方式把配置预算解释成全局 RSS 限额。

## 兼容与自有数据迁移

Goal、自动恢复链与本机 Codex 桌面协作（`codex.desktop.*`）已退役：没有调度器、恢复重试或 Goal 表，Codex 原生日志只作错误监控的只读输入，不保留退役命令名单。

最低兼容边界继续由协议 2、宿主及能力响应判断，不仅看版本字符串。下表的版本表示字段/能力首次随 Release 提供，不宣称旧服务拥有后来新增的能力。

| 能力引入 | 缺失时的现有行为 | 未来删除回退的前提 |
| --- | --- | --- |
| 1.2.11 直属集合 | 保留既有阅读和摘要状态回退，缺能力按不支持处理 | 最低服务具备对应集合和能力 |
| 1.2.16 storageSize | 显示未知，不能当作零 | 最低服务保证大小 DTO |
| 1.2.17 history/稳定 cursor/Grok 分页 | 旧 cursor、全量快照或逐页刷新 | 最低服务保证变更元数据及分页 |
| 1.2.20 hidden_cleanup_scan/deletionEligibility | 单次扫描无虚假进度/取消；Grok 使用原活动资格判断 | 最低服务保证两项能力 |
| 1.2.21 contextBlocks/timeline | 正文按原文显示，不拆出上下文，也不显示时间线刻度 | 最低服务保证结构化内容及索引 |
| 1.3.5 codex_delete_tree／includeDescendants | 保留旧能力字段兼容；删除以确认时提交的目标和后代集合为边界 | 最低服务保证整树预览、执行和复检 |
| 1.3.6 压缩 rollout／Claude 过程显示 | 旧客户端忽略可选阶段字段；压缩目标继续按旧能力边界拒绝离线回退 | 最低服务保证压缩只读核验、引用复检和可选 Claude 阶段字段 |
| 2.1.27 codex_account_scope | 不显示「Codex 账号隔离」入口；`probe.hooks.clear_account_scope` 缺省为关闭 | 最低服务保证状态查询与解除命令 |
| 2.1.44 pi_sessions／pi_notifications | Pi 页显示升级提示，不显示 Pi 通知开关；`notify_pi*` 缺省按关闭读取；统一预览的 `scopes` 被忽略，结果不含 `pi_empty` | 最低服务保证 Pi 读取、管理、扩展与通知命令 |
| 2.1.46 provider_hooks | Probe 的 Claude Code／Grok Build／Antigravity Hook 行只读并提示升级服务；旧服务仍按原规则每轮轮询 | 最低服务保证共享的 `claude.hooksStatus`／`claude.hooks` |

现行版本支持新安装及已由 v2.1.0 完成迁移的配置。更早版本先升级至 v2.1.0；早于 schema 3 的数据库须先经过 v2.0.10。协议保持 2、数据库 schema 保持 3。旧 `thread_followups` 与退役 `codex_desktop_submissions` 表在存量升级库中保持不删除，可直接完整回退至 v2.1.30；`v2.1.38+` 全新创建的数据库仍标记 schema 3 但不再创建 `codex_desktop_submissions` 表，将该全新库回退至 v2.1.30 时会话阅读、管理与通知正常可用，旧版本机 Codex 发送队列因缺表不可用。

新库在现有迁移锁和事务内建立最新结构，schema 3 打开时不再运行旧开发密钥重加密、明文正文迁移或抽样解密预检。实际读取密文时仍验证 GCM tag。配置加载保留真实解析错误，缺失或空运行密钥在现有 env 文件中以 0600 原子写入，替换空条目；有效 Base64、Base64URL 与 hex 密钥保留。

Claude reader 一次性升级查询已删除，通知基线仅首次建立或启停变化时写入，重新启用建立新基线。保留当前通知队列、去重、认领、重试次数、成功分段、任务、审计及其他业务数据；不打开或迁移原生会话数据库，也不执行额外空间回收。

## 构建、CI 与发布

单一根 Cargo workspace 统一纳管 `agenthub-core`、`agenthub-ffi` 与 `agenthub-webd`，共用一份 `Cargo.lock` 与一致的 `edition`／`rust-version`；`macos/Package.swift` 声明 Swift 6（`swift-tools-version: 6.0`、`.macOS(.v12)`、零第三方依赖）并链接 `libagenthub_ffi.a`。开发与 CI 使用 `rust-toolchain.toml` 声明的 stable 工具链；`check-workspaces.py` 核对三成员继承声明、共同外部依赖解析一致性及 Swift 6 包清单；`check-versions.py` 核对 Cargo workspace、`Cargo.lock` 本地包与 `DesignTokens.swift` 回退版本号一致。

升级依赖时先确认 manifest、feature 和实际依赖链，再定向更新 `Cargo.lock`、运行 Rust 与 Swift 检查及两项 CI；不得自动全量升级。契约 `schemaVersion` 与 API 协议单独校验。

CI 保留 `Backend & contract checks`（`ubuntu-24.04`）与 `macOS Swift 6 checks`（`macos-15`）。第三方 Action 固定 SHA，权限按作业收敛，超时均为 45 分钟。Cargo test、clippy 和正式构建均使用 `--locked`；缓存拆分为 `restore`／`save` 并只在 `refs/heads/main` 未精确命中且前置步骤成功时保存（标签与 PR 只读不写）。Backend 只缓存 Cargo 下载内容，不缓存 `target`：还原构建目录比重新编译更慢。macOS 缓存含 `target`、不含 `macos/.build`，键区分平台、架构、工具版本与锁文件。两者都只按锁文件精确匹配，不用 `restore-keys` 前缀回退，避免旧构建产物逐次累积。固定版本 `cargo-audit` 缓存键不含 `Cargo.lock`。`cargo audit` 保留 JSON artifact：高危、严重及无法判级的活动漏洞阻断，低/中危和 RustSec informational 警告进入 summary；扫描失败、数据库获取失败或报告不完整也阻断。`macos-15` 同时验证 Debug 编译、Release `-O -whole-module-optimization` 编译、`agenthub-ffi` 测试与开启 `AGENTHUB_RENDER_TESTS=1` 的全部 Swift XCTest（含离屏真实视图光栅化断言）；非标签触发时，按排除根目录 `*.md` 与 `docs/**/*.md` 后的 Git 代码树哈希（`scripts/ci-code-tree-hash.sh`）查找 `main` 已完整通过的 `macos-verified-<hash>` 标记，命中时跳过工具链与原生构建测试步骤并以原作业名成功结束，标签发布与 Backend 作业始终完整执行。

Release guard 检出完整历史，核对标签与各处版本号、全部可达 Git 对象的隐私扫描，以及发布说明确实属于该版本；`scripts/release-notes.py` 只保留当前版本，历史说明由 GitHub Release 保存。同一标签运行内两项 CI 与两份打包都成功后才发布。guard/Linux/macOS/publish 超时为 10/45/60/15 分钟。发布仅有 macOS ARM64、Linux x86_64 webd 和汇总阶段，共八项资产：DMG/校验文件、updater 归档/签名、`latest.json`、`agenthub-webd-linux-x86_64.tar.gz`/校验文件/分离签名。updater 只映射 `darwin-aarch64`，文件名的 darwin-arm64 是同一架构；webd 不能成为桌面 updater 条目。

`scripts/package-macos-swift-arm64.sh` 通过 `--remap-path-prefix`、`-file-prefix-map` 与 `-no-serialize-debugging-options` 剥离本机路径，在生成 DMG 和无 `./` 前缀顶层 `AgentHub.app` updater 归档前完成代码签名（默认 ad-hoc，支持 `MACOS_CODESIGN_IDENTITY` 覆盖），并检查完整 App 的 deep/strict 签名与 `--payload` 隐私门禁。代码签名与 updater Minisign 独立，ad-hoc 不代表 Developer ID 或 Apple 公证。桌面端更新在 Rust `agenthub-ffi` 内使用 `minisign-verify` 校验 `"ED"` 签名、安全解包并原子替换安装。

正式安装复用同提交成品，先远程服务后 App；部署输入不进入仓库。两端归档统一通过 `scripts/sign-minisign-archive.py` 调用 `minisign` 生成带版本 trusted comment 的 Base64 分离签名，私钥仅从 GitHub Secrets 环境提供。在线下载先校验发布 SHA-256，再用预装 Minisign 与固定公钥验签，失败不解包；指定版本需与已签名版本相同，解包后核对布局、ELF x86_64 平台及程序版本。显式本地 `--archive`/`--binary` 运维方式保留。部署另比对本地与远端文件 SHA-256。解包拒绝路径穿越、链接、特殊文件及重复成员；目录与可执行文件统一 0755，普通文件 0644，不继承特殊位或可写权限。程序与部署文件通过同文件系统临时文件原子替换，普通安装失败恢复本轮替换项，不回滚业务数据库或原生会话；在线更新仍使用既有异步重启，成功调度不等于新进程已启动，也不提供崩溃自动恢复。安装成功/启动检查与用户功能验收分开报告。维护当前文档并使用普通增量提交，历史由 Git 和 Release 保留。

Claude 删除按批次建立不读取正文的文件元数据索引，项目文件及索引按实际结果处理；同 ID 的其他副本保留或失败时不删除全局文件、历史、登记和原生后台作业。Claude 与 Grok 的统一清理执行时只接受重新核验为 Inactive 的会话，占用不明记为失败；普通删除沿用显式选择规则。Grok Bot 当前交互先按小时续期终态去重标记再维护保留期，来源读取失败时保留其标记；附件通知只显示名称，通用摘要完整移除括号或尖括号包裹的链接目标。Antigravity 检查当前回合相关子代理图，不按数量截断，保留身份去重、循环检测及完整轨迹检查。
