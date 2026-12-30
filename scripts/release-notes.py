#!/usr/bin/env python3
"""Render the current version's Chinese release notes for GitHub Releases and updater metadata.

Only the version being released is kept here; earlier notes stay on their GitHub Release.
"""

import argparse

# Replaced together with the workspace version.
VERSION = "2.1.48"
SUMMARY = [
    "修复 DSH 0.4.0 起会话无法读取；通知改为会话文件一有变动就读取；Bark 断线重试延长到 2 小时；长驻后台命令不再拖住每一轮的完成通知",
]
FEATURES = [
    "通知更快：监控每 2 秒检查会话文件，有变动才读取对应平台，不再等下一次轮询；发现事件与 Bark 发送分开进行，推送服务变慢或断线时照常发现新事件。所有平台默认每 5 分钟仍做一次完整核对，电脑唤醒后立即补查。合成负载实测，未装 Hook 时从会话写入到送出的中位时间由 9.4 秒降到 1.3 秒；会话持续写入时监控的 CPU 用量略有上升，空闲时下降。",
    "完成通知只等本轮启动的后台命令：最后一条用户消息之前就在运行的开发服务器等长驻命令不再使后面每一轮的完成通知延后。本轮启动的命令照旧等它结束，最多 4 小时。",
    "Bark 断线后最长重试 2 小时，间隔为 15 秒、1、2、5 分钟，之后每 10 分钟；等待会话文件写完不再占用重试次数。",
    "Codex 完成通知增加核对：Stop Hook 漏掉的完成会自动补上，同一回合只推送一次。",
]
FIXES = [
    "DSH：支持 0.4.0 起的新版归档索引，会话列表、详情、搜索、附件与通知恢复正常；索引认不出时会话照常显示，并提示归档状态可能不准确。隐藏旁支对话，识别回退后的会话，读取新版图片附件；已回答的提问不再一直显示待回复；改名前先核对索引与布局。",
    "Claude：Hook 触发时会话记录尚未写完，会在几秒内重读，不再等到下一次重试；Claude 更换主版本后通知不再停止。",
    "Grok：Stop Hook 立即返回，由独立进程等待回合真正结束后再通知，不再固定错过。",
    "Codex：Stop Hook 不再等待 Bark 发送，立即返回；未回答的提问在断网恢复后仍会推送。",
    "Pi：空闲时自己打开的扩展菜单不再触发「需要回复」。",
    "通知记录：同一条通知只保留一条历史；以 API 错误结束的回合不再反复重试闲置提醒。",
]
MIGRATION = [
    "API 协议 2、数据库 schema 3，无数据迁移。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。",
    "Hook 与扩展命令不变，不需要重新安装或重新批准。",
    "回退到旧版本时，已重试 3 次或首次发送超过 10 分钟的在途通知会记为失败，其余不受影响。",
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
