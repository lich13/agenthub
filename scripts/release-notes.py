#!/usr/bin/env python3
"""Render concise Chinese release notes for GitHub Releases and updater metadata."""

from __future__ import annotations

import argparse
import sys


VERSION_NOTES: dict[str, dict[str, list[str]]] = {
    "2.1.46": {
        "summary": [
            "Linux 服务端也可安装 Claude Code、Grok Build、Antigravity 的 Hook，通知改以 Hook 即时推送为主、轮询降为对账；修复 Grok Hook 从未生效"
        ],
        "features": [
            "Probe「Hooks 与宿主接入」中 Claude Code、Grok Build、Antigravity 的 Hook 与 Pi 扩展均可对本机或远程 Linux 服务安装／移除（需确认）；新增读命令 `claude.hooksStatus`、写命令 `claude.hooks` 与能力 `provider_hooks`。服务账号须与运行代理的账号相同，否则拒绝并说明原因；Hook 被 `disableAllHooks` 停用、目录无法写入或条目归属无法核实时显示原因。",
            "Claude Code 新增只观察的 `PermissionRequest` Hook：计划完成等待批准（`ExitPlanMode`）与 `AskUserQuestion` 提问即时推送「需回复」，与权限通知、轮询共用一次认领；其他工具的授权仍在约 6 秒无操作后推送。",
            "通知以 Hook 为主：已有效安装 Hook 的 Claude、Grok、Pi 改为 Hook 即时推送加对账扫描（间隔 `max(poll_seconds, 300)` 秒；首轮、配置变化、读取错误或证据未齐时照常扫描），对账发现 Hook 漏报时该平台在本进程内回到每轮扫描。Grok、Pi、Antigravity 的 Hook 只读取并投递触发它的会话；Pi 扩展在 Linux 服务端也会唤醒推送。DSH、Grok Bot、Antigravity 与 Codex 的轮询不变。",
        ],
        "fixes": [
            "修复 Grok Hook 从未生效：Grok 不读 `args` 字段，Claude 与 Grok 的受管 Hook 改为单行 shell 命令，旧格式在安装或服务启动修复时自动迁移；Antigravity 已停用的分组修复时保持停用，格式不符或归属无法核实的条目原样保留并报告冲突。",
            "Claude Hook 被移除或停用后，对账扫描不再重推 Hook 已送出的通知；同一计划或提问的权限通知与 `PermissionRequest` 只推送一次。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3，无数据迁移。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App；连接未升级的服务时 Hook 行显示升级提示。",
            "Linux 服务单元不再把 `~/.claude/settings.json` 设为只读，并新增 `~/.gemini/config` 可写路径（其中 `config.json`、`mcp_config.json` 仍只读）；目录在服务启动时不存在的话，由服务账号建立后重启服务才能安装。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.45": {
        "summary": [
            "修复 Claude Code 计划完成、等待批准时没有推送通知"
        ],
        "features": [],
        "fixes": [
            "修复 Claude Code 在计划模式完成计划、等待批准时不推送：等待批准的 `ExitPlanMode` 现与 `AskUserQuestion` 一样计为「需回复」，通知正文为计划内容（与 Codex 计划一致），批准或继续规划后撤销；等待批准期间会话显示为等待状态。Linux 服务按 Probe 轮询发现，本机 Hook 仍只推送一次。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3，无数据迁移。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App；需在 Probe 中开启 Claude Code 的「需回复」通知。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.44": {
        "summary": [
            "重新原生支持 Pi：会话浏览、检索、改名、删除与空会话清理、实时态势、四类通知，以及可在本机和 Linux 服务端安装的受管状态扩展；并修补 serde_json 安全公告"
        ],
        "features": [
            "新增 Pi 平台（pi coding agent 1.9.0）：读取 `~/.pi/agent/sessions`（支持 `PI_CODING_AGENT_DIR`、`PI_CODING_AGENT_SESSION_DIR`）下的 JSONL 会话树并呈现活动分支，支持上滚分页、时间线、`⌘F` 检索、图片附件、跨平台「工作区」分组、复制恢复命令（`pi --session`）与在 Finder 中显示。改名以追加原生 `session_info` 完成，与 `pi -r` 选择器一致；改名、删除与「Pi 空残余会话」清理只在确认会话未被 pi 进程打开时可用，否则显示阻挡原因。",
            "Pi 实时态势与通知：Probe 的「Hooks 与宿主接入」可在本机和 Linux 服务端安装受管扩展 `agenthub-status.ts`，pi 进程据此登记所开会话、运行状态与等待中的对话框；新增 Pi 通知总开关与完成、失败、需回复、需授权四类（默认关闭）。本机扩展在回合结束与对话框出现时立即唤醒推送，服务端按 Probe 轮询间隔发现；未安装扩展时仍按会话文件推断完成与失败通知。",
        ],
        "fixes": [
            "升级 `serde_json` 至 1.0.157、`pin-project-lite` 至 0.2.19，修补 RUSTSEC-2026-0649、RUSTSEC-2026-0650、RUSTSEC-2026-0659 并替换已撤回版本，同时并入 Dependabot 兼容升级。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3，无数据迁移。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App；连接未升级的服务时 Pi 页显示升级提示，旧版 App 连接新服务时统一清理预览不含 Pi 范围。",
            "Linux 服务单元新增 `~/.pi/agent/sessions` 与 `~/.pi/agent/extensions` 可写路径；目录在服务启动时不存在的话，由服务账号建立后重启服务才能改名、删除、清理或安装扩展。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.43": {
        "summary": [
            "修复 Linux 上 Claude Code 会话登记核验误报与新记录类型造成的未识别活动和折叠断裂，Bark 测试推送改为先保存再测试，并原生支持普通账号运行服务与同机多账号实例"
        ],
        "features": [
            "Linux 服务原生支持普通账号与同机多账号实例：安装器保留现有服务账号并按该账号生成单元与目录属主，新增 agenthub-webd@<账号> 模板实例；rpc-stdio 与 health 自动连接调用账号自己的实例套接字，每个服务只读取本账号的会话。",
        ],
        "fixes": [
            "修复 Linux 上 Claude Code 会话顶部误报「会话进程登记未通过核验」「同工作目录存在未登记的会话进程」：登记的进程启动标识按平台原生形式核验（macOS 启动时间文本、Linux 内核启动 tick），普通账号运行的服务只统计本账号的进程。",
            "修复 Claude Code 新增的会话归属、请求路由、数据流与派生来源记录显示为「未识别的活动」并把工具分组切碎：这些记录不再作为对话内容，其余未识别记录收在关闭的「系统活动」组内，不再打断相邻工具活动。",
            "修复 Bark 密钥尚未保存时显示「密钥已配」且「测试推送」必然失败：未保存的密钥显示「密钥待保存」，测试推送先保存当前修改，保存成功后再发送。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。",
            "普通账号运行的服务使用命令行部署；App 内「远程服务更新」与「清理备份」需要 root 服务账号。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.42": {
        "summary": [
            "根治跨平台中文路径与进程探针导致的全平台会话状态失准，完成深度减法与六大平台缓存收口，并实现 SSH 大响应零双缓冲流式透传、Claude 增量摘要缓存与 macOS 120Hz 阅读器局部刷新"
        ],
        "features": [],
        "fixes": [
            "根治全平台会话状态不准与假死：引入跨平台零子进程内核探针（macOS libproc / sysctl 与 Linux /proc/<pid>），彻底消除 ps Octal 转义导致中文工作目录（如「程序开发」）失配、lsof 64KiB 输出截断与反向 DNS 阻塞；修复 Claude Code 多会话同目录归属判定、--resume 历史未结会话误判运行、版本目录进程识别、已核验 busy/waiting/idle 原生状态与未决提问及流式半行防抖、2s TTL 进程快照单飞同步采集与僵尸 PID 残留；补齐 Codex thread-writer-locks/<id>.lock 排他锁与宿主 Worker 存活核验及子代理流式半行防抖，修正 Grok Build kill(pid, 0) / ESRCH 存活性与活跃回合归属，补齐 Antigravity 多窗口多实例并发端点枚举路由（覆盖未水合冷会话、未响应存活实例写门禁与 Linux root 服务跨 UID 探测）与 3600s 崩溃锁兜底，并将 DeepSeek Harness 与本机 Grok Bot 完整纳入 Probe 全平台实时态势。",
            "完成全仓深度减法与六大 Provider 基础设施统一：彻底移除工作区退役 axum 依赖与 6 个零逻辑转发空壳文件，清理 Probe 高级设置三个无效输入框（服务端保留旧请求与存量配置无损兼容）及 Rust/Swift 死分支；将通知与会话定位缓存统一收口至 JsonlCache（含读前前缀锚点与并发尾追加兼容）/ ReadCache / 有界 LRU，合并 Antigravity 五处重复父子图扫描、泛型分页窗口、跨平台检索驱动与防符号链接原子替换。",
            "大幅降低服务端峰值内存、CPU 与磁盘 WAL 开销：SSH RPC 服务端改用 write_raw_response 三段流式写出帧头与 RawValue 字节并加单连接 16 并发背压，FFI 端直接透传 Box<RawValue> 原文免除客户端 serde_json::Value DOM 膨胀（22.4 MiB 大响应子进程峰值 RSS 下降 44.6%）；Claude 列表摘要缓存改为 JsonlCache 增量追加与惰性 UUID 摘要（18 MiB 长会话单行追加列表刷新由 25.9s 降至 7.6ms）；session_storage::scan 复用已校验根路径与 WalkDir 元数据（耗时下降 65.5%）；单轮 daemon tick 共享一次配置读取并将空闲未变错误监控心跳节流至 300s 写库，配合未决标记去重实现 300s 空闲窗口零 WAL 写入；补齐 Codex 失效游标校验与多处 O_NOFOLLOW + (dev, ino) 防护。",
            "打磨 macOS 原生界面细节并提速 120Hz 阅读器：补齐 Claude 与 Grok 顶栏需回复／等待处理／异常／未知状态胶囊及跨平台「工作区」左栏即时状态回写；精确核算 296pt 列表顶栏宽度确保 DeepSeek Harness 等长标题零截断并与卡片边缘对齐；统一全端工作目录 11.5pt 系统字体、-0.001pt 中西文字距与中部省略；上调 Probe 紧凑断点至 <880pt 适配 1000×680 窄窗，补齐多行问答选项与回答动态高度测量防裁切、选中行连续圆角与 36pt 输入框整框聚焦热区；阅读器纯尾部追加与流式末行裂变改走局部插入／单行刷新（提速 16.4×），宽屏保持 768pt 阅读列缩放跳过全表高度重测（提速 75.5×）。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。新库不再创建 codex_desktop_submissions 表，存量升级库保留历史表与钥匙串项以兼容二进制回退目标 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.41": {
        "summary": [
            "完成全仓死代码与空壳分层减法清理，修复空闲状态重写、WAL 读缓存失效、锁探测吞错、坏密文阻断通知与附件缩略图重试隐患，统一前端文案去噪并优化 GitHub Actions 快取与代码树门禁"
        ],
        "features": [],
        "fixes": [
            "完成全仓深度减法与重复实现收口：删除 Probe 无库分支、Antigravity 只写不读字段、仅测试辅助包装、Swift 无引用测试挂钩与已退役前端注释，精简 axum/tokio/uuid/rustls 依赖特性；合并三平台只读 flock 锁探测、webd 与 FFI Provider 会话转发胶水、Antigravity 原生 SQLite 投影与开库、原子文件写入及设置页分页条。",
            "修复服务端空闲负载与可靠性缺陷：GitHub CI 在比对前统一排序 incoming 运行列表，消除空闲轮询重复重写 github_ci_state；为错误监控与 Antigravity 离线读缓存引入不计 -wal ctime 的 SQLite 配对指纹（保留主库完整指纹与写后 mtime 失效），消除 root 服务只读开库 fchown 触发的每轮缓存失效；统一只读锁探测显式传播非未锁 IO 错误并在写门禁、范围裁剪与纯显示场景按边界处理；原生通知队列逐行解码越过损坏密文（保留密钥异常整体报错与 Provider 隔离），修复作业后备执行器启动失败遗留永久 running 状态；Grok Bot 检索单轮复用已核验账户与名冊。",
            "优化 macOS 前端发布频率、附件容错与界面一致性：未变化的会话详情、子智能体抽屉与后台作业轮询不再触发冗余 objectWillChange，侧栏工作区分组改为按需延迟构建并静态化高频 NSRegularExpression；附件缩略图读取或解码失败时即时刷新为「图片不可用」并在视口内抑制重复 RPC、滚出视口后允许重试；清理 Probe 重复提示语、等宽副文案与零状态重复句，以类型化状态替代字符串子串判断，统一「复制答复／已复制答复」、「计划」与子智能体状态计数文案，并同步 DESIGN.md 色值表。",
            "优化 GitHub Actions CI 快取与仅文档变更执行耗时：将 Backend、cargo-audit 与 macOS 编译缓存拆分为 restore/save 并仅在 main 未精确命中且步骤成功时写入，移除 cargo-audit 缓存键中的 Cargo.lock 与 macOS 缓存中的 macos/.build；新增 scripts/ci-code-tree-hash.sh 按排除根目录与 docs 下 Markdown 后的 Git 代码树哈希复用 main 已验证标记跳过非标签 macOS 原生构建测试步骤。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。新库不再创建 codex_desktop_submissions 表，存量升级库保留历史表与钥匙串项以兼容二进制回退目标 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.40": {
        "summary": [
            "重塑 GitHub CI 260pt 有界滚动与 Probe 核心设置默认展开，完成全仓深度减法清理，并全面优化前后端算法、内存占用与产物体积"
        ],
        "features": [
            "GitHub CI 有界内部滚动与 Probe 核心设置默认展开：GithubCiCardView 筛选栏收敛为桌面单行 36pt，引入兼容 macOS 12 的 BoundedPassthroughScrollView 将最多 20 条运行记录限高在 260pt（1–4 条紧贴实际高度无留白，5–20 条内部支持触控板惯性滚动，首尾触边及外层飞掠惯性无缝透传外层页面，自适应滚动条宽度零截断）；Probe 默认展开「GitHub CI」「通知配置」「Bark」「Hooks 与宿主接入」四大核心配置区，在已开启总开关的平台卡片内联展示事件细项胶囊开关（完成／需回复／需授权／失败），并保持「高级设置」「全平台实时态势」「最近事件」「执行记录」默认收起。",
        ],
        "fixes": [
            "完成全仓深度减法与统一基础设施收口：清理 Rust 与 Swift 零调用死接口、退役墓碑字段、孤立空壳模块与破损未用正则，收口 6 套重复文件指纹为共享 FileStamp（含 O_NOFOLLOW 安全打开与 StampedCache），合并 Swift 重复 RPC 请求信封并收紧内部符号可见性。",
            "显著降低服务端 CPU、峰值内存、SQLite 开销与产物体积：Antigravity 长转录改为单次打开＋按回合滚动缓冲与末条延迟格式化（消除整文件 Vec<Value> 峰值并提速近一倍），离线 .db 倒序扫末回合，缓存 StoreAuxiliaryIndex 并在单会话／统一清理路径复用内存目录；Codex 列表将工作区根路径解析延后至归档与可见性筛选之后（耗时下降约 66%），单点边表查询改用 EXISTS，详情块免克隆归并并补齐 .jsonl.zst 压缩会话通知／提问扫描；Claude 后台通知改走轻量增量快照免冲刷前端详情缓存（耗时下降约 32%）；GitHub CI 直解强类型 RunsEnvelope、支持 HTTP-date Retry-After 并在 Linux 服务内通过 Notify 即时唤醒；补齐新空库增量自动清理、审计修剪按小时节流、循环 SQL 预编译缓存、超 1 MiB 响应空闲内存归还、附件／会话改名 O_NOFOLLOW + (dev, ino) 校验与保权限原子写回、更新作业互斥及 SSH rpc-stdio 三阶段取消安全；Release 启用全量 LTO（保留 unwind）。",
            "打磨 macOS 原生阅读器交互细节并引入 O(1) LRU 缓存：新增深浅色高对比用户气泡色板（userBubble）、挂载态连续旋转运行环、激活刻度坐标转换防时间线预览漂移、披露行与刻度键盘焦点环、围栏代码块对称 12pt 内边距＋悬停半透明复制按钮、子智能体抽屉分页加载条／重试／右箭头指引、侧栏拼音安全搜索 150ms 防抖及弹窗关闭焦点恢复；新增 O(1) BoundedLRUCache 统一管理排版／上下文／预览／披露与会话历史槽位（窗口隐藏自动回收离屏池与光栅缓存），修复行单元格复用双键冲突、代码内未闭合 HTML 注释标记跨段污染、多处切机 revision 竞态，以及系统通知中心（UNUserNotificationCenter）与更新重启（NSWorkspace）后台队列回调在 Swift 6 下误继承 @MainActor 断言引发的 EXC_BREAKPOINT 崩溃。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。新库不再创建 codex_desktop_submissions 表，存量升级库保留历史表与钥匙串项以兼容二进制回退目标 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.39": {
        "summary": [
            "重设计单屏可折叠 Probe 控制台，完成全仓死代码与空壳分层清理，并大幅降低服务端 CPU／内存／SQLite 占用与前端渲染耗时"
        ],
        "features": [
            "重设计 Probe 控制台为单屏紧凑可折叠布局：移除全部重复统计卡，顶部仅常驻精简「通知配置」（高级设置默认收起），将 GitHub CI、Bark、Hooks 与宿主接入（五卡合一）、全平台实时态势、最近事件与执行记录收敛为 6 张 48pt 单行摘要披露卡（健康默认态总高约 662pt，单屏完整呈现），支持分面板局部独立保存与按新异常签名触发一次的智能展开。",
        ],
        "fixes": [
            "完成全仓深度清理与契约对齐：清理零调用 DTO 目录、死枚举器与重复门面测试，拍平 31 字段 Probe 配置合并与双端重复只读分发胶水；显式区分 Grok 直接删除与统一清理的执行门禁，补齐 ClaudeDeleteResult 与 GrokDeleteResult 契约映射。",
            "显著降低服务端 CPU、峰值内存与 SQLite 占用并修复后端隐患：新增 Antigravity 离线双源（.db 含 -wal 与转录）指纹缓存（瞬时锁／读错不入缓存）与单 ID 原子事务删除重试、Codex 15 秒通知头与双源任务身份单连接批量查询、列表延迟体积统计、检索零克隆访问与 CJK 无小写拷贝扫描；DSH 明文与多帧 .zstd 改为定长缓冲 DCtx 增量流式解码并严检损坏帧头，Claude 冷列表改走轻量摘要缓存避免冲刷详情缓存；补齐空闲轮询只读短路、更新作业 SQL 按类型预筛、schema 3 局部索引与 WAL 截断前置落库，修复 DSH sha256 校验、Codex 通知原子认领与瞬时权限容错、Bark 队列跨轮回绕游标防饿死及 Grok 统一清理逐项复核。",
            "全面提速 macOS 前端交互并修复异步竞态与对比度：消除用户消息投影 O(N²) UTF-16 切片与重复解析并增加含上下文块 8 MiB 总容量预算，补齐侧栏／工作区分组缓存、120Hz 滚动二分锚点与图标路径缓存；修复深色实心危险按钮与关闭态胶囊开关对比度、1000×680 窄窗附件折行与搜索框高度、超 64 张缩略图局部刷新签名与切会话在途读取取消、Probe 保存栅栏隔离陈旧读取、缺失作业终态解忙、表格协调器引用环及切机／翻页代次竞态。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。新库不再创建 codex_desktop_submissions 表，存量升级库保留历史表与钥匙串项以兼容二进制回退目标 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.38": {
        "summary": [
            "彻底退役本机 Codex 桌面连接对话，完成全仓深度减法、前后端渲染提速与服务端资源占用优化"
        ],
        "features": [
            "彻底移除本机 Codex 桌面连接对话功能：下线 codex.desktop.* 全部 9 个动作、codex_desktop 能力、侧栏新建空线程按钮、底部悬浮输入协作区与「在 Codex 中打开」入口，移除本机发送队列加密账本模块、剪贴板／拖放图片转码与流订阅胶水，100% 保留 Codex 会话只读阅读、子智能体、搜索、附件、Plan 导出、改名、归档／恢复、直接删除、统一／隐藏清理、账号隔离解除与 Probe 通知监测。",
        ],
        "fixes": [
            "完成全仓深度去重与可见性收口：合并单平台与跨平台工作区侧栏分组列表、归档抽屉切换与批量操作栏模板，统一四类详情轮询快照管道并消除历史回复逆序全量正则扫描，收紧内部模块导出边界。",
            "显著降低服务端与 FFI 的 CPU、内存、磁盘 I/O 与产物体积：修复 Codex 活动扫描缓存虚高计重导致的 2,000 线程频繁抖动重扫，检索改为零 serde_json::Value 强类型可见语料构建与 ASCII 快速预筛，归档坏行校验改为流式逐行读取；异步任务补齐有界阻塞池卸载，收敛常驻 Tokio 工作线程并让短时 CLI／Hook 子命令改用单线程运行时，复用 Antigravity HTTP 客户端并抑制 lsof 反向域名解析，补齐会话索引空闲淘汰与 Linux glibc malloc_trim(0)，收敛 SQLite 页缓存与 WAL 日志上限并补建局部索引及开启 Release Thin LTO。",
            "全面提速 macOS 前端渲染并修复潜在缺陷：修复 UnifiedProviderWorkspaceView 非惰性 @StateObject 重建缺陷，预计算会话毫秒时间戳与纯 ASCII 规范路径零分配快路径，AppKit 阅读器改为增量行高与单行披露局部刷新并在切会话／释放时取消高亮任务，GFM 表格改为单层自绘网格视图（消除每单元格包装视图与图层及重复排版测量），修复减少动态效果切换下运行指示器停摆与顶栏毛玻璃边缘溢出问题。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。新库不再创建 codex_desktop_submissions 表，存量升级库保留历史表与钥匙串项以兼容二进制回退目标 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.37": {
        "summary": [
            "修复超大 Claude 会话无法向上滚动与 Codex 表格首行截断，完成代码深度瘦身与前后端资源占用优化"
        ],
        "fixes": [
            "修复超大 Claude 会话无法正常向上滚动：JsonlCache 改为确定性历史 epoch，消除超容量或空闲淘汰重读时误判重置已加载分页；Claude 解析器保留物理行游标，跳过 progress 等遥测记录的去重与记录上限权重（流式规范 JSON 摘要零堆分配），去掉附件双重 detail 拷贝并压缩文件历史快照体积；阅读器新增 ReaderOuterScrollView 顶边上滚与欠屏自动回填（自动升级 limit = 500）、防橡皮筋回弹误清向上意图、展开态首行前置翻页锁定底边 maxY，并修复时间线窗口 w:/n: 游标误传合成过程组 ID 问题。",
            "修复 Codex 表格首行截断与排版细节：表格改用顶原点 FlippedDocumentView 布局并在常驻横向滚动条（.legacy）下为宽表格与超宽代码块补足滚动条高度，监听滚动条样式动态切换；表格列宽按扩展字素簇与中文避头尾标点保护英文／代码词元下限并自适应阅读列宽；行内 code 圆角胶囊改为固定等宽字体度量逐行片段绘制；统一多段 Markdown、Plan 与等宽详情框行高测量，同步清理 <external_codex_apps_selected_page_part_*> 伴侣页快照包装。",
            "完成全仓深度清理与前后端执行效率优化：轮询未变化时短路跳过会话行全量重建，移除远程 RPC 二次编解码自检环与 Markdown 桥接多余缓冲拷贝，收口全端共享时间格式化器与工具 JSON 有界记忆化，补齐确认弹窗与子智能体抽屉的输入法组字 Escape 误关保护；服务端消除 4 处静默吞非法参数类型的手写查询解析，收口重复 SQLite 辅助函数并移除 agenthub-ffi 直接 toml 依赖。",
            "降低服务端与桌面端 CPU、内存与数据库占用：Antigravity 合并单库扫描并引入 .db（含 -wal）与转录文件指纹缓存；Codex 只读查询启用 SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX 并复用单轮 home 与工作区根路径解析；Claude 活动快照增加并发单飞互斥；SQLite 存量库在迁移锁内幂等补齐查询与维护索引，例行维护清理超期终态旧作业（保留最近 200 条且不截断输出），并在会话显式删除或统一清理成功时同步移除对应流游标。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。自 v2.1.31 写入绑定记录身份密文后，二进制回退目标保持为 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.36": {
        "summary": [
            "根治思考块与工具循环中间说明异常展开，统一五大平台过程折叠体验，并完成全仓存量包袱深度瘦身"
        ],
        "fixes": [
            "修复思考块默认折叠失效的八类问题：含思考段的过程组不再因命令非零退出自动整组展开（闭合摘要保留失败计数，纯 AGENTS.md 失败同样保持闭合）；多步或含工具过程组内的思考段包裹紧凑二层披露行，单段纯思考组保持点开直读；独立思考行运行态默认闭合。",
            "补齐折叠状态存储的单调递增序号与全别名同步写回，向上翻页加载历史改变首条锚点后不再弹开已手动收起的过程组；单元格配置签名、行高缓存与复用池绑定会话作用域键，消除跨会话同 ID 过程组展开态串台；收紧搜索／时间线位置匹配，杜绝短位置键误命中过程组。",
            "修复 Antigravity 离线 SQLite .db 未预扫同轮后续规划步导致的中间回复展开及 Claude 无 turnId 顶层未聚合问题；Codex、Claude Code、Grok Build、Antigravity 与 DeepSeek Harness 工具循环内的已确认过渡说明统一归入当轮过程组默认折叠，每轮最终答复保持顶层独立展示。",
            "完成全仓深度减法：移除零引用依赖、重复契约测试、退役 API 错误分类与早于回退窗口的旧发版死分支；拆除 FFI 假请求套娃与字符串查询绕路，合并重复工作区侧栏控件、子智能体抽屉映射、确认遮罩与菜单锚点捕获视图（修正右对齐原生菜单坐标）；移除启动期创建遗留 ~/agenthub-workspace 目录副作用，并补齐 Finder 定位、Codex 桌面连接与本机 Hook 状态查询错误提示。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。MessageBlock 新增可选 phase 字段，新旧端双向交错兼容；沿用已有配置、凭据与会话数据，先升级 Linux 服务再升级 Mac App。自 v2.1.31 写入绑定记录身份密文后，二进制回退目标保持为 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.35": {
        "summary": [
            "根治 Antigravity 系统提示词与元数据占位泄漏，仅展示用户输入与纯净委派任务，并完成全仓存量包袱深度清理"
        ],
        "fixes": [
            "参考 Orca 在 Antigravity 摄取层统一剥离 <USER_REQUEST>、<ADDITIONAL_METADATA>、<USER_SETTINGS_CHANGE>、<SYSTEM_MESSAGE> 及截断占位；用户回合仅展示用户输入正文与附件（不生成额外「上下文」占位卡片，Codex 与 Claude Code 的「上下文」折叠保持不变），并跳过纯模型／设置变更空回合。",
            "修复 Antigravity 离线 SQLite .db 递归盲扫导致的系统提示词章节占位名（f19.f12）、展开工作流（f19.f3）、思考链（f20.f3）与内部堆栈（f24.f3.f3）混入对话及 Bark 摘要问题，改为精确 Protobuf 子字段解码；在线 Connect-RPC 优先读取 userInput.userResponse 原文并移除 32 页硬截断。",
            "修复未索引转录会话标题显示字面量 <USER_REQUEST>、history.jsonl 误过滤带参斜杠指令标题，以及子智能体漏读 subagentDescriptor.role／agent_name 与 /boost <original_task> 委派包装未提纯问题。",
            "清理零生产调用旧全量读取与过渡包装 API、合并 6 处重复有界 JSONL 行读取器与重复工作区归并／归档逻辑、拍平线程分页二次切片，并将 macOS 界面残余字符伪图标与 SwiftUI.Menu 统一替换为矢量图标与原生锚定菜单。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据与会话数据，先升级 Linux 服务再升级 Mac App；自 v2.1.31 写入绑定记录身份密文后，二进制回退目标保持为 v2.1.30。",
            "早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.34": {
        "summary": [
            "新增跨平台「工作区」总览与 Git Worktree 线程归并，打通 agy CLI 全功能及双端 Bark 推送，修复全平台运行态与子代理防漏并完成架构深度精简"
        ],
        "features": [
            "参考 Orca 新增左侧顶栏「工作区」跨平台总览页及 5 个代码 Agent 页内「按工作区分组／筛选」：并发聚合 Codex、Claude Code、Grok Build、Antigravity 与 DeepSeek Harness 会话，轻量解析 .git worktree 归并至主仓库，支持含子目录边界筛选、视觉顺序多选与跨平台批量归档／删除。",
            "打通 agy CLI（~/.gemini/antigravity-cli）离线 Bark 探针推送，本机 macOS（Stop Hook + 15s 轮询）与远端 Linux agenthub-webd（15s 只读轮询，新增开放 antigravity_notifications）同步覆盖完成、待回复、权限等待与终态失败通知，并内置升级历史防风暴基线。",
        ],
        "fixes": [
            "全面修复 agy CLI 运行态、子代理防漏与离线管理：根会话 presence 锁树级继承、5 类父链来源防漏与孤儿清理、完整解码 raw_summary 及 .db steps 挂起／失败态、流式解析尾随说明 JSON、补齐缺失 cwd／标题与零时间过滤、对象安全改名及 15 列纳秒 FTS5 归档同步。",
            "修复 Codex、Claude Code、Grok 与 DSH 运行态识别及主列表净化：Codex 主列表排除 exec、thread_spawn_edges 与附着子线程，保留新版 session_meta 的 cwd 并收敛无存活宿主的遗留回合；Claude 按 statusUpdatedAt 因果收敛陈旧 busy、识别用户中断并排除 agent-*／纯 sidechain 文件；修复 Grok macOS 进程识别与子会话过滤及 DSH 审批／提问等待态。",
            "深度清理跨层直透包装、退役 <=767pt 手机壳层死分支与重复序列化，补齐 Linux 远端 github_ci、codex_account_scope、hidden_cleanup_scan、antigravity_sessions、dsh_sessions 五项协议 2 能力声明。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据与会话数据，先升级 Linux 服务再升级 Mac App；自 v2.1.31 写入绑定记录身份密文后，二进制回退目标保持为 v2.1.30。",
            "存量开启 Antigravity 通知的实例首次升级至 v2.1.34 时自动记录 CLI 历史基线，仅推送升级后的新回合事件；早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.33": {
        "summary": [
            "修复 Antigravity 在线与离线运行态识别，补齐多级子智能体阅读、附件与拓扑级联清理，并完成存量架构精简"
        ],
        "features": [
            "Antigravity 新增多级子智能体支持（可缺省能力 antigravity_subagents）：展示内联子代理活动卡、详情顶栏状态汇总与右侧多级抽屉（支持 L0 -> L1 -> L2 下钻、实时状态回写、双向分页与子智能体图片附件读取）。",
            "全平台线程清理的「Antigravity 已归档与孤立子会话」改用单次批量预览，并纳入整条祖先链已不存在且自身无锁、非活跃的孤立子会话残余。",
        ],
        "fixes": [
            "修复 Antigravity 线程运行状态识别：覆盖 agy CLI 无索引 .pb 持锁会话、SQLite steps.status = 8（GENERATING）／9（WAITING）／7（ERROR）、Connect-RPC WAITING／错误终态及近期异步后台任务收敛，修正旧 RUNNING 转录行状态并补齐 Linux /proc 按需端点探测。",
            "修复工作区详情轮询周期冻结与侧栏状态不同步问题，补齐「等待处理」「待回复」「异常」徽章；Antigravity 级联删除改为叶节点优先拓扑逆序，并对未水合后代的在线 404 继续清理磁盘与索引残余。",
            "清理退役 WebUI／Tauri 遗留死分支、重复详情适配层、伪图标字符与静默吞错包装，Probe 配置或运行异常在控制台显式提示。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据与会话数据，先升级 Linux 服务再升级 Mac App；自 v2.1.31 写入绑定记录身份密文后，二进制回退目标保持为 v2.1.30。",
            "从 v2.1.27 或更早直接升级且尚未迁移偏好的用户，需要重新选择主题及侧栏折叠状态；早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.32": {
        "summary": [
            "统一纳管 agy CLI（~/.gemini/antigravity-cli）与 Antigravity.app 2.34.0 会话阅读、改名、归档与清理，并升级 url 修复安全公告"
        ],
        "features": [
            "Antigravity 工作区同时扫描桌面端（ANTIGRAVITY_HOME / ~/.gemini/antigravity）与 agy CLI（ANTIGRAVITY_CLI_HOME / ~/.gemini/antigravity-cli），按主存储文件归属隔离跨端幽灵摘要，统一支持阅读、检索、体积统计、改名、归档／恢复、永久删除及 Linux 远端已归档会话统一清理。",
        ],
        "fixes": [
            "兼容 Antigravity.app 2.34.0 的 daemon/hub_<httpPort>.json 端点发现，过滤过期 PID 文件并校验同用户属主与本机回环监听端口，恢复在线管理与 Bark 探针通知；agy CLI 触发共用 Stop Hook 时直接无操作快速返回。",
            "离线改名与归档同步修补 conversation_summaries.raw_summary 的 ConversationAnnotations Protobuf 字段、将 FTS5 archived 改为整型 1／0 绑定、同步 cache/conversation_metadata.json 并失效四类 proto 缓存，确保与 agy --resume 状态一致。",
            "识别 agy CLI 活跃根／子代理与 presence/<id>.lock 运行态并在离线改名、归档、恢复与删除前校验占用锁；永久删除纳入 conversation_parents 子代理表及 history.jsonl、conversation_metadata.json、last_conversations.json 原子清理，macOS 界面完整透传归档／删除禁用原因与读取诊断。",
            "升级 url 至 >= 2.5.9（修复 RUSTSEC-2026-0592），Linux systemd 单元与自定义路径生成器补齐 antigravity-cli 读写白名单及 settings.json 只读保护。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。沿用已有配置、凭据与会话数据，先升级 Linux 服务再升级 Mac App；自 v2.1.31 写入绑定记录身份密文后，二进制回退目标保持为 v2.1.30。",
            "从 v2.1.27 或更早直接升级且尚未迁移偏好的用户，需要重新选择主题及侧栏折叠状态；早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
    "2.1.31": {
        "summary": ["设置密钥、通知、桌面发送队列和附件索引开始写入绑定记录身份的密文。"],
        "fixes": [
            "App 和 Linux 服务启动时用现有密钥转换设置与通知。首次打开本机协作时，使用原钥匙串密钥转换发送队列和附件索引。",
            "数据库转换保留原时间戳、待发状态、租约和分段确认位置。附件索引经过验证后原子替换。",
        ],
        "migration": [
            "API 协议 2、数据库 schema 3。v2.1.28／29 与新版 App 或服务可交错升级，先升级 Linux 服务再升级 Mac App。",
            "开始写入新密文后，二进制回退目标为 v2.1.30。保留现有密钥；转换无法验证旧密文时会报告错误并保留原记录。",
            "从 v2.1.27 或更早直接升级且尚未迁移偏好的用户，需要重新选择主题及侧栏折叠状态。",
        ],
    },
    "2.1.30": {
        "summary": ["修复原生桌面关闭、附件粘贴和远程请求的生命周期问题，保留协议 2 与 schema 3。"],
        "fixes": [
            "关闭 App 时，已提交的请求会返回结果或提示结果未确认。剪贴板、焦点或接收区改变时，释放尚未交付的附件。",
            "协作选单改用原生锚定菜单，阅读器预编译 Markdown 规则。修复 inprogress 会话的活动状态判定、后台作业终态写入失败的诊断及更新失败时的备份位置提示。",
            "Bark 新事件使用单段摘要，旧队列保留已有分段确认位置。业务审计保留 90 天，Linux 安装器沿用现有 Provider 数据目录。",
        ],
        "migration": [
            "v2.1.30 可读取旧密文及按记录身份绑定的新密文，本版继续写旧格式。先升级 Linux 服务，再升级 Mac App。协议 2 支持与 v2.1.28／29 交错升级。",
            "从 v2.1.27 或更早版本直接升级且尚未迁移偏好的用户，需要重新选择主题及侧栏折叠状态。早于 schema 3 的数据库先经过 v2.0.10。",
        ],
    },
}


def highlights(version: str) -> list[str]:
    entry = VERSION_NOTES.get(version)
    if entry is None:
        raise SystemExit(f"version {version} is not registered in VERSION_NOTES")
    items = [*entry.get("features", []), *entry.get("fixes", [])]
    if not items:
        raise SystemExit(f"version {version} has no features or fixes in VERSION_NOTES")
    return items


def render(version: str, *, updater: bool = False) -> str:
    entry = VERSION_NOTES.get(version)
    if entry is None:
        raise SystemExit(f"version {version} is not registered in VERSION_NOTES")
    features = list(entry.get("features", []))
    fixes = list(entry.get("fixes", []))
    if not features and not fixes:
        raise SystemExit(f"version {version} has no features or fixes in VERSION_NOTES")
    if updater:
        return f"AgentHub {version}：" + "；".join(item.rstrip("。") for item in highlights(version)[:2])
    summary_items = [item.rstrip("。") for item in entry.get("summary", [*features, *fixes]) if item]
    sections: dict[str, list[str]] = {
        "版本概览": [
            f"AgentHub {version}：{'；'.join(summary_items)}；API 协议保持 2。"
        ],
    }
    if features:
        sections["功能调整"] = features
    if fixes:
        sections["问题修复"] = fixes
    sections.update(
        {
            "兼容性与迁移": [
                "API 协议保持 2；底层 Bundle ID（com.lich13.agenthub）和远端 agenthub-webd 服务名称保持不变，保留原生会话与业务数据，具体升级要求见下文。",
                "本机安装脚本在安装 /Applications/AgentHub.app 时会自动检测并平滑替换旧版 /Applications/AgentHub.app，不保留旧版副本。",
                *entry.get("migration", []),
            ],
            "支持平台与资产": [
                "macOS ARM64：AgentHub DMG／校验文件、updater 压缩包／签名及仅映射 darwin-aarch64 的 latest.json。",
                "Linux x86_64：服务包、SHA-256 校验文件与分离签名；共八项正式资产。",
            ],
            "升级提示": [
                "先升级远端服务，再原地覆盖安装本机 macOS App（AgentHub.app）；保留既有数据与用户配置。",
                "DSH 归档、恢复与清理前须退出目标机器正在运行的 DSH 进程。",
                "macOS 包没有 Developer ID 签名或 Apple 公证；Minisign 验证归档来源，不能替代系统代码签名。",
            ],
        }
    )
    lines = [f"# AgentHub {version}", ""]
    for heading, paragraphs in sections.items():
        lines.extend([f"## {heading}", ""])
        lines.extend(f"- {paragraph}" for paragraph in paragraphs)
        lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("version", help="version without the leading v")
    parser.add_argument("--updater", action="store_true", help="render a short updater note")
    args = parser.parse_args()
    print(render(args.version, updater=args.updater), end="")
    return 0


if __name__ == "__main__":
    sys.exit(main())
