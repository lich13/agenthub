#!/usr/bin/env python3
"""Render the current version's Chinese release notes for GitHub Releases and updater metadata.

Only the version being released is kept here; earlier notes stay on their GitHub Release.
"""

import argparse

# Replaced together with the workspace version.
VERSION = "2.1.46"
SUMMARY = [
    "Linux 服务端也可安装 Claude Code、Grok Build、Antigravity 的 Hook，通知改以 Hook 即时推送为主、轮询降为对账；修复 Grok Hook 从未生效",
]
FEATURES = [
    "Probe「Hooks 与宿主接入」中 Claude Code、Grok Build、Antigravity 的 Hook 与 Pi 扩展均可对本机或远程 Linux 服务安装／移除（需确认）；新增读命令 `claude.hooksStatus`、写命令 `claude.hooks` 与能力 `provider_hooks`。服务账号须与运行代理的账号相同，否则拒绝并说明原因；Hook 被 `disableAllHooks` 停用、目录无法写入或条目归属无法核实时显示原因。",
    "Claude Code 新增只观察的 `PermissionRequest` Hook：计划完成等待批准（`ExitPlanMode`）与 `AskUserQuestion` 提问即时推送「需回复」，与权限通知、轮询共用一次认领；其他工具的授权仍在约 6 秒无操作后推送。",
    "通知以 Hook 为主：已有效安装 Hook 的 Claude、Grok、Pi 改为 Hook 即时推送加对账扫描（间隔 `max(poll_seconds, 300)` 秒；首轮、配置变化、读取错误或证据未齐时照常扫描），对账发现 Hook 漏报时该平台在本进程内回到每轮扫描。Grok、Pi、Antigravity 的 Hook 只读取并投递触发它的会话；Pi 扩展在 Linux 服务端也会唤醒推送。DSH、Grok Bot、Antigravity 与 Codex 的轮询不变。",
]
FIXES = [
    "修复 Grok Hook 从未生效：Grok 不读 `args` 字段，Claude 与 Grok 的受管 Hook 改为单行 shell 命令，旧格式在安装或服务启动修复时自动迁移；Antigravity 已停用的分组修复时保持停用，格式不符或归属无法核实的条目原样保留并报告冲突。",
    "Claude Hook 被移除或停用后，对账扫描不再重推 Hook 已送出的通知；同一计划或提问的权限通知与 `PermissionRequest` 只推送一次。",
]
MIGRATION = [
    "API 协议 2、数据库 schema 3，无数据迁移。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App；连接未升级的服务时 Hook 行显示升级提示。",
    "Linux 服务单元不再把 `~/.claude/settings.json` 设为只读，并新增 `~/.gemini/config` 可写路径（其中 `config.json`、`mcp_config.json` 仍只读）；目录在服务启动时不存在的话，由服务账号建立后重启服务才能安装。",
    "早于 schema 3 的数据库先经过 v2.0.10。",
]


def render(version: str, *, updater: bool = False) -> str:
    if version != VERSION:
        raise SystemExit(f"release notes describe {VERSION}, not {version}")
    items = [*FEATURES, *FIXES]
    if not items or not SUMMARY:
        raise SystemExit(f"version {version} has no summary, features or fixes")
    if updater:
        return f"AgentHub {version}：" + "；".join(item.rstrip("。") for item in items[:2])
    summary = "；".join(item.rstrip("。") for item in SUMMARY)
    sections = {
        "版本概览": [f"AgentHub {version}：{summary}；API 协议保持 2。"],
        "功能调整": FEATURES,
        "问题修复": FIXES,
        "兼容性与迁移": [
            "API 协议保持 2；底层 Bundle ID（com.lich13.agenthub）和远端 agenthub-webd 服务名称保持不变，保留原生会话与业务数据，具体升级要求见下文。",
            "本机安装脚本在安装 /Applications/AgentHub.app 时会自动检测并平滑替换旧版 /Applications/AgentHub.app，不保留旧版副本。",
            *MIGRATION,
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
    lines = [f"# AgentHub {version}", ""]
    for heading, paragraphs in sections.items():
        if paragraphs:
            lines.extend([f"## {heading}", "", *(f"- {paragraph}" for paragraph in paragraphs), ""])
    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version", help="version without the leading v")
    parser.add_argument("--updater", action="store_true", help="render a short updater note")
    args = parser.parse_args()
    print(render(args.version, updater=args.updater), end="")


if __name__ == "__main__":
    main()
