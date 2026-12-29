#!/usr/bin/env python3
"""Render the current version's Chinese release notes for GitHub Releases and updater metadata.

Only the version being released is kept here; earlier notes stay on their GitHub Release.
"""

import argparse

# Replaced together with the workspace version.
VERSION = "2.1.47"
SUMMARY = [
    "回合结束但后台命令还在跑时，完成通知等命令结束后再推；修复多平台漏推、误推与 Antigravity 误删无关会话；降低服务端与本机监控的 CPU 和磁盘写入；精简代码与界面",
]
FEATURES = [
    "完成通知等待后台命令：Claude Code、Codex、Grok Build、Antigravity（桌面端与 `agy` CLI）与 DSH 的回合结束而会话仍有后台命令在跑时，先不推送「完成」。命令全部结束且 15 秒内没有新回合时补推一次；开始新回合或发出新消息则由新回合推送；自回合结束起最多等 4 小时。失败、需要回复与需要授权照常推送。Pi 与 Grok Bot 没有后台命令的原生记录，不适用。",
    "右键、省略号与工作区筛选菜单改用系统原生菜单；清理面板的指标卡改为一行摘要；Probe 与 GitHub CI 每行只留一个状态标记，零值不显示。",
    "补齐 `⌘W`、`⌘,`、`Shift+F10` 与「关于」，按钮和会话列表有悬停反馈，切换机器与首次载入有加载状态，页面标题、边距与圆角统一，工作区分组方式切页后保留。",
    "服务端与本机监控更省：Codex 状态库未变时不再重复写临时数据，空闲时扫描时间每 5 分钟才落盘一次；查找 Antigravity 进程不再派生 `ps`；`gh` 登录信息未变时不再每分钟派生 `gh`；Claude、Grok、Grok Bot、Pi、DSH 的追加读取、清理与附件读取不再重复解析。",
    "长输出排版、大量会话分组、附件缩略图与远程响应解码不再占用主线程或重复计算。",
]
FIXES = [
    "Antigravity：工具输出里提到的会话不再被当成子智能体，删除父会话时不会连带删除无关会话；会话互相引用时不再崩溃；离线历史读取失败会明确报错；请求审阅或提问不再算作完成。",
    "Claude：并行工具的结果不再被当成分支回退，历史中不再缺少工具记录；已回答的提问与授权不再重试推送。",
    "Codex：回复正文含「等待用户选择」等字样不再被判为需要回复；被终止的线程不再重复推送异常；日志被 Codex 清理后不再漏掉期间的错误；会话文件正在追加时 Stop Hook 不再失败；归档未生效时不再显示成功。",
    "DSH：新版事件不再使整个会话停止通知；删除时一并移除 `resume-pins`，并先删子会话。",
    "通知：一条读取失败不再中断同一轮的其他通知。",
    "搜索超过 200 个会话时提示结果不完整，过期结果不可选取；Pi 空会话清理遇到已不存在的文件算作完成；SSH 监听遇到暂时错误不再退出。",
    "界面：平台读取失败不再自动切换会话或清掉多选；列表与引用中的表格、代码块和编号正常显示；长时间线不再空白；保存或 Bark 测试失败不再显示成功；展开收起后保留键盘焦点；残留的英文标签与原生 ID 改为可读名称。",
]
MIGRATION = [
    "API 协议 2、数据库 schema 3，无数据迁移。沿用已有配置、凭据、通知游标与会话数据，先升级 Linux 服务再升级 Mac App。",
    "长期运行开发服务器的会话，完成通知最多晚 4 小时。回退到 v2.1.46 或更早版本时，仍在等待后台命令的完成通知不再送出，也不会误推。",
    "移除已无调用方的 `agenthub-webd notify-completion` 命令；Codex 继续使用 `hooks.json` 的 Stop Hook。",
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
