# AgentHub 界面设计规范（维护者文档）

本文记录稳定的布局、交互和可访问性约束，不是面向用户的产品说明。

AgentHub（底层包标识 `com.lich13.agenthub`）follows a quiet, refined reading workspace styled after the ChatGPT macOS Desktop App: a three-tier canonical surface hierarchy (`--bg-rail`, `--bg-surface`, `--bg-stage`), a clean sidebar task list and one centered readable conversation column. Conversation history surfaces and subagent details are read-only, with no floating collaboration footer or duplicate status cards.

## Layout and interaction

- Navigation starts with the cross-provider `工作区` hub (`LucideIcon(.folderGit2)`), followed by Codex, Claude Code, Grok Build, Grok Bot (local only), Antigravity, DeepSeek Harness, Pi, Probe and settings.
- Desktop uses a `196pt` navigation rail (collapsible to `48pt`), a `296pt` task list (`276pt` inner content edge aligned across header, search bar and session cards with zero workspace-title truncation) and a centered message column up to `768pt` within a `1000×680` minimum window (`<=767pt` legacy WebUI mobile top/bottom bars are retired; `<960pt` subagent overlay drawer, `<880pt` Probe compact grid/Hook row stacking, and narrow reading-column insets remain). Working-directory (`cwd`) labels across list rows, workspace group headers, stage headers and subagent drawers use `11.5pt` system body font with `-0.001pt` kerning (suppressing CoreText automatic CJK–ASCII `/` gaps) and middle truncation.
- `工作区` concurrently aggregates Codex, Claude Code, Grok Build, Antigravity, DeepSeek Harness and Pi sessions grouped by canonical workspace root (NFC normalized, case-sensitive, coalescing `.git` worktrees under `parent/repo` with relative `worktree · <name>` row subtitles and `.unassigned` last), prefixing each row with a `14pt` brand icon and mounting the selected provider's native reading stage. The six coding-agent workspaces also provide a `按工作区分组 ↔ 平铺时间流` toggle, remembered per page, and a native-menu workspace filter (with boundary-safe `包含子目录` matching); collapsing a workspace group immediately prunes hidden selections, and `Shift+Click` / `⌘A` follow expanded visual order.
- Search, provider changes, workspace-filter changes and status changes clear batch selection. The list shows the selected count and splits archive/restore into batches of 100 explicit keys. Menus are native `NSMenu`s; focus returns to where it was after menus and dialogs close.
- Running Codex, Claude Code and Grok sessions use the same spinner, accessibility label and reduced-motion behavior. Unknown state remains text.
- Codex, Claude Code, Grok, Antigravity, DSH and Pi pair native calls/results and coalesce consecutive reasoning, confirmed tool-loop transition commentary and tool executions within a turn into one process group at the original position; final/pending replies, Plans, questions and history markers end a group. A muted icon row names the activity and shows operation/failure counts even when closed; process groups containing thinking stay closed by default even when a tool failed (highlighting the failure pill on the summary row), while tool-only non-instruction failed groups open. Inside an opened process group that also contains tools or multiple segments, each thinking/commentary item uses a compact `32pt` second-level disclosure row showing a single-line snippet, whereas single-segment pure thinking groups open directly. Standalone thinking rows always start closed regardless of running state. Disclosure choices use monotonic sequence numbers synced across step aliases and isolated by `sessionScopeKey`, surviving reverse pagination, group merges, polling and session switches.
- Visible assistant replies in all three providers expose a compact copy button that copies Markdown after structured memory metadata is removed. Codex and Grok plan cards add copy and title-named Markdown download actions. Provider list rows enter inline rename on double-click; Enter or blur saves and Escape cancels, while activity-protected or archived rows remain read-only. After a failed save, blurring with the unchanged draft closes the editor without resubmitting; Enter retries.
- AGENTS.md tools and body sections default to closed even when running or failed. Instruction-only outer groups also stay closed; mixed groups retain normal state rules. Summaries show the basename, line/byte counts for body sections and activity status without private paths. Native disclosures preserve user choices across polling, appended text and theme changes. Open file bodies have their own bounded scroll area.
- Remove `oai-mem-citation`, `citation_entries`, `rollout_ids` and standalone `memory_citation` metadata before rendering, copying or downloading. Keep fenced/inline code examples, ordinary memory prose and native session files intact. Plans use the cleaned heading for download names.
- Probe settings show notification and error-monitor controls only. Goal recovery controls are removed. Settings combine update, archive cleanup, hidden-thread cleanup, Codex account-scope clearing and job history under `更新与维护`; the retired system status panel and polling do not exist.
- Markdown file links copy their source path for remote machines, while local macOS threads reveal a resolved path in Finder and offer a neighboring copy action. Codex ordinary final replies that explicitly wait for user feedback use the existing Bark reply-needed event. Native synchronous/asynchronous questions use the same event while unanswered, with their title, question text and options. An asynchronous acknowledgement and background progress do not dismiss a question; native matched answers update only the corresponding items. Claude completion requires terminal evidence and no pending tools; an empty result falls back to the current turn's last assistant text. Compatibility warnings remain readable without disabling safe management; only fatal parse or identity errors suppress notification scanning.
- The reading column has a 22px timeline rail outside the document flow. Its complete user-message index is independent of loaded or folded body pages. Only a bounded range of marks mounts; scrolling and Home/End/arrow keys reach every entry. A single hover/focus preview sizes to its text, capped at 288px, without a duplicate tooltip. Selecting an unloaded entry reads one bounded window; older/newer paging and 返回最新 preserve the reading context. Assistant replies, plans and activities retain search anchors without rail marks. `⌘F` on macOS opens machine-scoped 当前线程/当前 Provider search; the trimmed query is sent once it has been stable for 200ms.

## User messages and attachments

User messages use a shared right-aligned ChatGPT-style neutral pill (`border-radius: 20px`) with normal-weight system text and preserved whitespace. Markdown characters are literal in user requests; assistant Markdown and Plan rendering keep their existing rules. User role labels are omitted. The bubble stays within the reading column and narrows in compact reading widths.

Confirmed native question-reply envelopes become one bubble per answer. A muted one-line question can expand by pointer or keyboard; the answer remains fully visible and literal. The copy button beside each bubble copies only its answer and reports success/failure locally. Native IDs and JSON/XML transport syntax are not displayed.

Each user message has at most one initially closed “上下文” disclosure. AGENTS.md, complete environment/runtime envelopes and native attachment wrappers share this row, in original order when opened. Collapsed bodies are not mounted. Render attachments first, context second and literal requests last; context-only messages have neither an empty blue bubble nor a timeline mark. Preserve explicit choices by machine, session and message across refresh, history paging and navigation. Both My request: and My request for Codex: preserve the original request line breaks. Code, quoted examples, ordinary XML and incomplete wrappers remain literal. Search includes requests, questions/answers, attachment names and AGENTS.md instructions; AGENTS.md hits open the same context row, while automatic fields and structured memory/Page metadata are excluded.

Image attachments sit above the bubble in reserved 96px square thumbnails, with a modal image preview, Escape dismissal and focus restoration. Loading and failed states retain their footprint. File cards show basenames and reuse path controls. Only confirmed native attachment envelopes are removed; unknown text and literal examples are preserved. Image-only messages have no empty bubble.

## Visual tokens

Light: `--bg-rail: #f8f9fb`, `--bg-surface: #f3f5f8`, `--bg-stage: #ffffff`, `--bg-elevated: #ffffff`, `--user-bubble: #f3f5f8`, `--bg-selected: #e4e8ef`, `--text-primary: #0f172a`, `--text-muted: #4b5563`, `--border-subtle: #e2e8f0`.

Dark: `--bg-rail: #111318`, `--bg-surface: #1b1f27`, `--bg-stage: #161920`, `--bg-elevated: #222731`, `--user-bubble: #262d3d`, `--bg-selected: #2a313d`, `--text-primary: #f8fafc`, `--text-muted: #94a3b8`, `--border-subtle: #262c36`.

Corner radii come from four steps in `CornerRadius`: 6 (icon tiles, checkboxes, inline tags), 8 (buttons, fields, list rows and cards inside a panel), 12 (panels) and 16 (dialogs). Capsules, brand artwork and the user bubble keep their own shapes. Full-width pages (Probe, settings) share one centered column and a 22pt semibold title that starts at the same height.

Buttons, session rows and navigation rows show a hover fill and a stronger pressed fill; disabled controls show neither, and the short fade is skipped with reduced motion.

Use system fonts, stable control sizes and at least 4.5:1 text contrast. Focus indicators and essential borders meet 3:1. Long titles and paths wrap; only code and tables scroll horizontally.

## Verification

Automated Swift 6 offscreen render & parity checks (`AGENTHUB_RENDER_TESTS=1 swift test --package-path macos`) cover Light and Dark themes, workspace accent sRGB accuracy, `1280×820` layout geometry, full-data `ReaderSelectableTextView` glyph ink presence, process/tool/context disclosures, reverse-pagination pixel anchor locking, native menu contents, Plan export and provider empty states. The installed native macOS `AgentHub.app` is the desktop surface; remote checks use the same App through SSH and explicit deployment inputs.

## Machine scope

Place a compact 本机/远程机器 selector below the navigation brand, with an icon in the collapsed rail and an accessible native selector. Keep the current target visible; errors never trigger a silent fallback. Disable switching only while a write request is awaiting its response; accepted background jobs continue on their original machine. Settings use 更新与维护 and 远程连接; no login, system-status or security panel remains. Show only the selected machine’s update panel: 本机 App 更新 or 远程服务更新. Use one compact row with 当前版本, 检查更新 and, only for a confirmed new version, 更新至 followed by its version. Normalize the version prefix; the server also offers 清理更新备份. Show 已是最新版本 only as feedback from a successful check, and keep progress/errors beside the controls.

Remote connection inputs are the saved SSH Host selector, 名称 and 使用 sudo, followed by 保存并连接 and 安装并连接. Saved connections offer 连接／重新连接, 编辑 and 移除; the current remote machine also has a reconnect action. Connection errors and save results stay near the controls. Machine changes clear unexecuted confirmations and selection; stable disclosure identities include the machine. All previous conversation layout, themes, keyboard and reduced-motion rules remain.

Plan export uses native local file saving, including remote sessions. Show success only after UTF-8 content is written; never overwrite an existing download.

Claude Code keeps a fixed navigation entry on both machine targets. Missing native data shows an empty state. Reuse provider lists, reply/Plan actions, attachment previews and stable tool disclosures; paged history prepends without moving the visible anchor. Compatibility warnings remain available in a closed disclosure; fatal reading errors remain visible. Only fatal record, identity, path, permission or uncertain ownership errors block the affected management action.

## 线程菜单、清理与窗口

线程项右键立即在指针处打开操作菜单，不改变当前详情。右键、省略号、Shift+F10 和菜单键使用同一动作列表，工作区筛选也用同一套菜单；全部为系统原生 `NSMenu`，键盘操作、关闭和屏幕边缘避让由系统处理。停用项保留在原位，原因显示在悬停提示中；危险操作单独成组、图标为红色，执行前仍有一次确认。键盘打开的菜单作用于当前打开的会话，多选两项以上时作用于所选项；批量模式不混入单项操作。

应用菜单提供「关于 AgentHub」「设置…」（⌘,）与「关闭窗口」（⌘W，仅隐藏窗口）。

六个 Provider 通过共享选择逻辑处理行点击：⌘ 进入多选并切换目标，普通点击退出多选并仅打开当前项；Shift 按可见顺序追加连续区间，连续 Shift 保留锚点，无有效锚点仅选当前项。键盘生成的点击忽略修饰键，Ctrl 点击仍打开菜单。点击行显式聚焦，⌘/Ctrl+A 与 macOS Edit → Select All 共用当前列表或选择操作栏的全选动作，仅覆盖已加载的筛选结果；归档范围独立，输入控件和弹窗保留自身文字操作。保留全部已有选择；归档、恢复按 100 项分批执行；机器、Provider、筛选和退出多选清除选择及锚点，轮询不自动选择新项。

Codex 列表菜单不提供重复的“复制答复”，会话头部保留。Claude 菜单统一提供改名、复制线程 ID、复制文件路径、复制恢复命令、在 Finder 中显示和删除；改名理由独立显示，删除不按读取或活动状态禁用。远端 Finder 明确显示不可用原因，恢复命令仅复制，Claude 不提供归档。Antigravity 与 DeepSeek Harness 提供列表底部“已归档”抽屉、搜索、大小徽标与多选批量归档／恢复／永久删除；列表行右键／省略号菜单与会话头部菜单均提供改名、归档／恢复（取消归档）、复制 ID、复制路径和永久删除（头部另含复制答复），均不提供“复制恢复命令”。Pi 菜单提供改名、复制 ID、复制路径、复制恢复命令（`pi --session '<id>'`，仅复制）、在 Finder 中显示和删除；不提供归档与“已归档”抽屉，批量操作只有删除。会话被 pi 进程打开或占用不明时，改名与删除禁用并显示后端给出的原因；v1／v2 旧格式会话不可改名。连接尚未升级的远端服务时，展示升级提示而非协议报错；未安装 pi 或没有会话的机器显示空状态。

列表项与外层改名容器均填满可用宽度，保留 min-width: 0；长短标题、运行 spinner、复选框和选中背景的左右边界一致。

批量首个请求失败只显示错误，不显示空的成功统计；已有部分结果时，保留确认成功项，当前中断批次显示“请求中断，结果未确认”，后续批次显示“前序请求中断，未执行”。仅移除已确认成功的选择，不自动重发；切换机器丢弃旧结果。

永久删除只保留一次确认，展示已定位的目标集合和定位错误。清理结束后显示已删除、失败及残留；没有候选时显示“无可清理项目”。执行不因文件变化或活动登记重新要求确认。

Codex、Antigravity 与 DSH 删除确认展示本次选中的后代、文件与总大小，执行不纳入之后新增的后代。Claude 展示主文件及专属目录完整路径集合。结果以整棵树或独立会话为单位；部分失败展示已删除 ID、残留类别和可行的下一步，详情及缓存按实际删除 ID 清理。残留路径只出现在操作结果中。

Grok 的列表菜单、详情和批量操作共用直接删除，不按活动、摘要完整性或旧资格字段禁用。Claude 与 Grok 空会话显示“暂无对话”。

隐藏扫描自动顺序获取结果，状态行显示准备、扫描、完成、停止或失败以及已处理／总数。候选和逐项结果每页最多 100 行；全部完成后才启用清理确认。停止保留已显示结果并禁用清理，重新扫描清空旧结果。切换机器或离开页面停止请求、取消扫描并丢弃迟到响应。

主窗口隐藏创建，初始化时一次最大化，必要时一次工作区回退，然后显示；已保存的远程目标不可达时界面照常显示，连接错误在请求处反馈。Dock 重开、最小化恢复和机器切换不重新调整尺寸或位置；不切换 macOS 独立全屏 Space。

## Codex 账号隔离

「更新与维护」在全平台线程清理之后显示「Codex 账号隔离」卡片，仅当所选机器声明 `codex_account_scope`。标题右侧状态标记为待检查、检查中、N 个会话、无隔离会话、等待确认或解除中。「检查」只统计；有带标记会话才启用「解除」，再点一次「确认解除」执行，可取消。结果显示已解除会话数、剩余文件数与逐项未完成原因（格式不支持、Codex 使用中、文件已变化、缺少原始会话、失败），每页最多 100 行，错误就地显示。开关「回合结束后自动解除」保存到该机器的 Probe 配置；未安装 Codex Hook 时停用并显示「未安装 Codex Hook」。不显示说明小字，切换机器重置卡片。

## 紧凑阅读与子智能体

保留 768px 阅读列上限，标题栏约 56px，正文 15px、行高 1.65，普通块间距 12px。用户新指令保留额外分隔。正文、工具摘要和子智能体活动文字共用左侧基线，图标使用固定侧栏位置。工具摘要约 30px 高，按读取、搜索、命令和集成生成中文文案；长名称单行省略，展开内容独立滚动。

助手正文不重复显示 Provider 标签。桌面复制按钮位于正文侧边，悬停或键盘聚焦时出现，触屏保持可见；成功和失败反馈不撑高消息。线程 ID 保留复制菜单入口。

Codex 子智能体行独立于工具组，显示任务名称和自身回合状态，缺少已验证关联时显示不可用原因。可用阅读区至少 960px 时详情并排显示，宽约 420px；较窄时覆盖显示并约束键盘焦点。支持 Escape、关闭、焦点返回和嵌套返回；主线程保持挂载与滚动位置。面板独立分页、滚动和折叠，机器、Provider 或主线程变化时关闭并丢弃旧响应。面板只读，不提供子智能体执行或管理动作。

Claude 主会话使用“本会话子智能体”平铺入口，沿用 420px 并排／覆盖面板。子标题来自子代理名称或 agentId，状态显示“状态未知”；正文复用 Claude renderer，未配对工具显示“未见结果”，不转圈或宣称完成。列表返回保留焦点和位置，主视图保持挂载；附件仅显示名称，没有预览或管理动作。标题与状态保持间距，列表名称使用剩余宽度，沿用现有字体和主题，不添加说明小字。

## 远程连接反馈

SSH 连接、认证和安装错误就地显示，不自动切回本机。需要交互认证时提示先在终端完成；断线提供重新连接。保存、安装与移除期间保留变更保护，已受理后台作业不持续锁住机器选择。连接变化后丢弃旧响应。

## 原生活动与直属汇总

子智能体历史活动显示“开始工作”“已完成”“已中断”或“已交互”，与当前运行状态分离，刷新不改写过去的文案。任务名优先于随机昵称，活动行、列表和详情标题保持一致。

只在线程详情标题栏下显示紧凑“子智能体”汇总：运行中、已完成及非零异常数量。确认无直属子智能体时不占位；未知和不可用状态保留在对应条目。点击汇总打开右侧列表，运行中的排在前面，点击进入详情并可返回列表；子线程详情使用自己的直属集合。列表、详情、嵌套返回与 Escape 关闭保留阅读位置和焦点。

完整内部页面包装默认不显示，也不进入复制、导出和搜索；纯包装消息不留空气泡或用户指令短线。普通正文、代码与引用示例保留，未确认结构不误删。

## 说明精简

子智能体汇总和列表移除通用完整性说明。清理面板标题右侧只有一个状态标记，扫描后以一行摘要说明已选范围、可清理项数与预计释放空间；各范围只显示自己的数量与大小，可清理时才出现勾选框。具体错误和逐项处理结果仍就地展示。

Probe 与 GitHub CI 的每个面板标题和每一行最多一个状态胶囊，取最需要处理的状态；数量、账号、地址、去重等其余信息用灰色文字，零值不显示，首次读取完成前显示“正在读取…”而不是未安装或空列表。

## 完整指令与通知

完整原生 AGENTS.md 包装默认关闭，包括结束标签与后续环境标签同行的记录。摘要按完整片段计算行数和字节数，展开使用受限高度的原文区域，普通请求独立显示。

Probe 默认展开核心配置区并保持运行诊断区紧凑可折叠：常驻「通知配置」（探针与终止错误监控开关、按当前机器能力展示的平台级通知总开关，开启总开关的平台卡片内联展示 `22pt` 完成／需回复／需授权／失败类别胶囊开关，Grok Bot 保持单总开关，Pi 在本机与远端目标均展示且默认关闭；高级设置默认收起并在参数校验报错或点击时展开），默认展开「GitHub CI」「Bark」（保存按钮并入顶栏右侧，桌面单行排列开关与服务／密钥输入）与「Hooks 与宿主接入」（合并 Codex、Claude Code、Grok Build、Antigravity 受管 Hooks 行内安装／修复／移除、Pi 受管扩展行内安装／移除与 DeepSeek Harness 原生 `.lock` + `.zstd` 流直连状态），而「全平台实时态势」「最近事件」「执行记录」默认收起为 `48pt` 单行摘要披露卡（折叠时不挂载正文，右侧平级放置独立刷新或操作按钮）。各配置面板独立校验并仅提交各自暴露字段子集草稿；新异常按 `(机器, 区块, 异常签名)` 自动展开一次，手动收起后跨 15 秒轮询不再被同一旧异常顶开。Claude Code、Grok Build、Antigravity Hooks 行与 Pi 扩展行在本机与远端目标均可操作，状态、安装和移除都作用于所选机器；远端服务缺少对应能力时显示升级提示，Hook 被 `disableAllHooks` 停用或无法写入时显示原因。安装、修复和移除均需明确确认并保留用户其他 hooks；App 安装不自动启用 hooks 或 Pi 扩展。退休通道不保留卡片或占位。移除说明小字、重复统计卡、卡片副标题、平台事件解释和 Hook 机制说明；保留控件、实际状态、错误、事件数据及操作确认对象。实时态势沿用原聚合范围、前端 12 条限制与后端截断。

## Bark 状态与测试反馈

同一事件卡片显示最新投递结果，重试成功不新建卡片。“等待重试”显示下次时间；“重试中”显示当前次数；确认成功显示“Bark 已受理”；最终拒绝、结果不明和停止投递分别显示“发送失败”“结果未确认”“已跳过”。错误仅使用安全中文分类，旧队列分段通知继续显示已确认进度。

新事件标题为 `Provider｜完成／需要回复／需要授权／失败｜线程标题`；缺失标题回退项目名和固定名称。正文最多四个非空行、300 个 Unicode 字符，移除 Markdown、代码、工具输出与内部元数据，截断加省略号。Claude hooks 及同机轮询同回合每类提醒一次，完成后没有单独空闲提醒；Codex 保留逐问题提醒。

Bark 地址保存和投递共用安全校验；无效配置在既有错误位置显示失败，不新增入口，也不悄悄改用默认服务。HTTPS 服务与 HTTP 回环测试保持既有操作方式。

测试标题统一为“AgentHub 推送测试”，正文分别为“来自本机的测试通知。”或“来自远程机器的测试通知。”。任务入队不显示发送成功，等待期间保留运行状态；受理和失败结果就地呈现。旧程序名称、配置导入入口和无用诊断字段不进入产品输出。

## 历史与大小

- Codex 主线程、Claude、Grok 和 Codex 子智能体共用顶部加载逻辑。首次完成底部定位后，向上阅读至距顶部 200px 时加载一页；搜索与滚动使用同一请求协调，不并发请求相同游标。
- 搜索命中折叠历史时，仅显示命中的旧消息或问答；命中工具或指令时展开对应内容并定位原生身份。保留其他手动折叠选择，再次搜索已关闭的目标会重新展开。
- 顶部只在加载中显示紧凑进度；失败显示“加载失败，重试”，停止自动重试。历史耗尽时不保留占位。轮询、追加、工具展开及加载中继续滚动都应保留可见消息的像素偏移，不拉回底部。
- 大小位于原状态行右侧，使用等宽数字和固定数值位置，不增加卡片高度；保持标题省略、批量复选框和 spinner。K／M／G 按 1024 换算，最多一位小数，去除 .0。颜色独立按实际字节分级：小于 100MiB 为绿色，100MiB 至不足 300MiB 为琥珀色，300MiB 及以上为红色；浅暗主题保持可辨识。
- 零字节显示 0K，不足 1K 显示 <1K，未知或后台统计中显示灰色 —，部分结果使用 ≥。悬停或键盘聚焦显示准确字节数、文件／目录口径及不完整状态，不把下限当作完整大小。
- 历史和大小均沿用机器隔离。Codex 子智能体面板独立滚动，分页不重置父线程位置或手动折叠状态。

工作区切换按需加载内容，列表首击立即选中，双击仍进入原有改名流程。隐藏窗口暂停界面轮询；恢复后继续使用现有刷新时效。折叠正文仅在展开时挂载，复制、搜索定位和用户明确的折叠选择不能因此丢失。时间线滚动复用位置缓存，图片、工具或窗口布局变化后重新测量。

## Claude 自动内容

完整原生命令包装显示为斜杠命令和原始参数，真实请求保持换行、空格和附件。命令回显、任务通知、提醒和自动上下文不显示用户气泡、不产生用户指令标记，也不创建用户回合。相邻自动记录按原位置合并为默认关闭的“系统活动”；指令与环境归入“上下文”，压缩摘要默认关闭。首条输入前的设置与快照同样合并。搜索通过原生事件身份展开对应内容，分页与轮询复用已有展开选择；非阻断兼容提示置于“读取提示”折叠中。

## 远程连接

输入框、SSH 下拉框和操作按钮统一 36px 高、13px 系统字体，使用相同圆角与间距。原生下拉框关闭平台外观，箭头垂直居中。名称等于 Host 时只显示一次；没有远程记录时隐藏空卡片。删除 SSH 配置只显示一次明确目标确认，不增加说明小字。窄窗口按钮按自然宽度换行，保留统一高度和对齐。

## Grok Bot 只读工作区

本机导航将 Grok Bot 放在 Grok Build 旁，使用现有列表、阅读区、菜单、搜索、时间线与工具折叠。系统字体、13px 控件、15px 正文及行高间距保持统一，新增导航不缩小字号。远程机器隐藏本机专属入口。

状态仅使用“近期缓存”“未缓存”“需要回复”“需要授权”。交互记录保持原生顺序，待回复和待授权使用状态标签，不伪装运行中的工具或完成回合。未缓存线程仍显示，复制路径和 Finder 动作禁用；其他菜单为复制 ID、复制答复，无管理或发送动作。Probe 仅增加默认关闭的 Grok Bot 平台开关，不增加 Hook 卡片、说明小字或占位开关。

## GitHub CI

Probe 标题下第一块放置全宽可折叠 GitHub CI 面板（默认展开，支持手动收起为 `48pt`）：顶栏以灰字展示账号与运行数，仅在异常或失败时出现一个胶囊，另有独立刷新／局部保存按钮；展开后在桌面宽度以单行 `36pt` 排列监控开关、过滤 Bot 开关与仓库选择器（点击展开搜索框与上限 `180pt` 的有界滚动仓库胶囊列表），窄窗口自动换行；下方运行列表采用上限 `260pt` 的有界内部滚动容器（少量运行紧贴实际高度无留白，多条运行支持触控板内层惯性并在首尾触边及外层飞掠惯性时无缝透传外层页面）。先筛选仓库再按更新时间最多展示 20 条，不增加说明文字。控件和元数据统一 13px 系统字体，工作流标题 14px；沿用状态标签和现有面板间距，不增加说明小字。每条显示工作流、仓库、分支、短提交、状态、时间及 GitHub 链接，工作流长名称换行，元数据长名称省略并保留完整悬停内容。切换机器隔离账号、列表、筛选与未保存开关。

CI 的成功、失败及超时通过 Bark 和 macOS 通知展示机器、仓库、工作流、分支及短提交；排队与运行中只在列表展示。Mac 通知沿用监控开关，后台和最小化期间有效，点击进入对应 GitHub 运行。
