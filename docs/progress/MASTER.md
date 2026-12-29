# AgentHub 当前状态（维护者）

本文只留现况、最近一版和待验收项目；更早版本的实现、验证与发布记录见 Git 历史和 [GitHub Releases](https://github.com/lich13/agenthub/releases)。

## 现况

- 当前源码版本 **2.1.46**，API 协议 2，数据库 schema 3。
- 两台 Linux 主机的主服务与账号实例均为 `agenthub-webd 2.1.46`，状态 `active`，健康检查 `ok`；Mac App 为 2.1.46。
- 两台主机的服务账号已装好可用的 Hook：一台为 Claude Code，另一台为 Grok Build。两台的 Pi、Antigravity、DSH 通知开关为关闭。

## 最近一版：v2.1.46

[提交 ee17d14](https://github.com/lich13/agenthub/commit/ee17d143288628a2202afdf98573c196a2da47a7) · [Release](https://github.com/lich13/agenthub/releases/tag/v2.1.46) · [Release CI](https://github.com/lich13/agenthub/actions/runs/49034059327)

- Claude Code、Grok Build、Antigravity 的 Hook 与 Pi 扩展均可对本机或 Linux 服务安装，新增 `claude.hooksStatus`／`claude.hooks` 与能力 `provider_hooks`。
- Claude、Grok 受管 Hook 改为单行 shell 命令并自动迁移，修复 Grok Hook 从未生效。
- Claude 新增只观察的 `PermissionRequest`：计划待批准与提问即时推送「需回复」。
- 已有效安装 Hook 的平台改为 Hook 即时推送加对账扫描。
- 验证：README 开发清单全部通过，标签 CI 一次通过，两台主机部署后无警告日志；其中一台安装 Hook 后，首个 Claude 回合结束即由 Hook 推送完成通知，且只送一次。
- 未覆盖：真实 Grok、Pi、Antigravity Hook 在 Linux 的触发与 Bark 实收。Hook 在对账前失效且对账间隔内开启新回合时，旧回合通知可能漏掉；Pi 回复在 Hook 重读约 2 秒后仍未落盘、且下次扫描前出现新提问时仍可能漏报。
- 已知限制：普通账号运行的服务仍声明 App 内「远程服务更新」「清理备份」能力，这两项会以作业失败结束，此类主机使用命令行部署。

## 待用户验收

以下只有自动化或合成数据证据，真实界面、业务与手机实收由用户确认：

- **Hook 与通知**：远程 Hook 行的安装／移除；Grok 完成、Claude 计划审批与提问的即时 Bark；Codex 同回合多个独立问题分别提醒；回答问题、处理审批或恢复执行后旧提醒不再重试。
- **Bark 设置**：「密钥待保存」提示，以及先保存再测试；测试推送的手机实收。
- **Pi**：列表与阅读、改名与删除的阻挡原因、「Pi 空残余会话」清理、扩展安装、四类通知。两台 Linux 主机未安装 pi，服务端 Pi 路径没有真机端到端验证。
- **Antigravity 与 DSH**：多实例与 `agy` CLI 会话的运行状态、多级子智能体；DSH 退出后的归档、恢复与清理。
- **Grok Bot**：新文字、附件与待处理交互的提醒，长期未回复的交互不重复提醒。
- **GitHub CI**：切换仓库与 Bot 筛选后只提醒新完成；Mac 通知的授权、实收与点击。
- **清理与删除**：用专门测试会话核对确认范围、残留提示和预览后新增的子会话被保留；Claude 匹配后台作业时先走原生清理。
- **Codex 账号隔离**：解除后 `codex resume` 出现此前隐藏的会话，远程机器重复一次；开启自动解除后新会话应为 0。
- **远程连接**：阅读途中断网恢复后机器、页面与位置保持；远程不可达时启动 App 立即出现界面；账号实例的 App 连接。
- **阅读手感**：超大会话向上滚动与时间线跳转、`1000×680` 窄窗的 Probe、附件缩略图失败与重试。
