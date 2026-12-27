#!/usr/bin/env python3
"""Maintenance helpers for the maintained gukey/llm yak fork.

Subcommands:
  check-features   verify the fork's own enhancements still exist in source
  bump             update the upstream baseline and the Chinese sync log
  notes            render PR / release notes from the baseline and feature list
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parents[2]
BASELINE = ROOT / ".github" / "upstream-baseline.json"
MAINT_DOC = ROOT / "docs" / "维护手册.md"

# Source markers that must survive every upstream merge. Keep each marker
# small and tied to real behavior so a conflict resolution cannot silently
# drop one of the fork's features.
REQUIRED_FEATURES = [
    (
        "内置 providers/export 插件自动释放",
        "src/agent/ext/bundled.rs",
        ["ensure_bundled_plugins", "providers", "export", "include_bytes!"],
    ),
    (
        "内置插件在会话启动前释放",
        "src/commands/session.rs",
        ["ensure_bundled_plugins"],
    ),
    (
        "内置插件在 /reload 前释放",
        "src/agent/repl.rs",
        ["ensure_bundled_plugins", '"/thinking"', '"/th"', "thinking_picker"],
    ),
    (
        "任务运行期间实时追加指令（steer）",
        "src/agent/mod.rs",
        ["enum SteerResult", "fn append_steering", "SteerPoint::Drain"],
    ),
    (
        "RPC 实时追加指令与独立后续任务",
        "src/commands/rpc.rs",
        ['"steer"', '"follow_up"', '"steer_unprocessed"', '"steer-delivery-state"'],
    ),
    (
        "/next 与任务队列控制",
        "src/term/lineedit.rs",
        ["/next", 'strip_prefix("/next ")', "Usage: /next"],
    ),
    (
        "思考强度选择器与配置持久化",
        "src/commands/models.rs",
        ["pub fn thinking_picker"],
    ),
    (
        "思考强度写入 config.json",
        "src/core/config.rs",
        ["try_set_default_thinking"],
    ),
    (
        "底部极简状态栏与七种语义状态",
        "src/term/lineedit.rs",
        [
            "pub enum TaskPhase",
            "Ready",
            "Thinking",
            "Running",
            "Waiting",
            "Compacting",
            "Interrupted",
            "Error",
        ],
    ),
    (
        "状态颜色集中在 theme.rs",
        "src/theme.rs",
        ["fn status_color"],
    ),
    (
        "状态栏渲染接线",
        "src/term/render.rs",
        ["set_task_status", "TaskPhase::Running"],
    ),
    (
        "Windows 原生控制台交互增强",
        "src/platform/windows.rs",
        ["ConsoleInputRecord", "ReadConsoleInputW", "ENABLE_VIRTUAL_TERMINAL_PROCESSING"],
    ),
    (
        "上游 providers 插件仍声明 /login 与 /logout",
        "extensions/providers/main.py",
        ['["login", "logout"]'],
    ),
    (
        "上游 providers 插件仍声明 codex/gemini 提供商",
        "extensions/providers/main.yak.json",
        ['"providers"', "codex", "gemini"],
    ),
    (
        "上游 export 插件仍注册 /export 命令",
        "extensions/export/main.py",
        ['"commands": ["export"]'],
    ),
    (
        "内联自然连续布局（内容驱动输入区域位置）",
        "src/term/live.rs",
        [
            "fn write_content",
            "fn draw_locked",
            "fn erase_sequence",
            "viewport_scrolled_away",
            "ensure_cursor_footer_visible",
        ],
    ),
    (
        "内联布局与空闲输入区域缩放处理",
        "src/term/lineedit.rs",
        ["footer_lines", "resize_if_needed", "LiveFooter"],
    ),
    (
        "对话级思考强度持久化",
        "src/agent/thread_prefs.rs",
        ["pub fn thinking_pref", "pub fn set_thinking", "pub fn set_preference", "thread-prefs.json"],
    ),
    (
        "轮次记录思考强度并可重建",
        "src/agent/session/persistence.rs",
        ['"thinking"', "pub thinking", "identity.thinking"],
    ),
    (
        "恢复会话还原该对话思考强度",
        "src/agent/session/mod.rs",
        ["thread_prefs::thinking", "persist_thread_thinking", "configured_default_thinking"],
    ),
    (
        "启动时按对话/全局默认解析思考强度",
        "src/commands/session.rs",
        ["conv_thinking", "thread_prefs::thinking"],
    ),
    (
        "全局思考默认在无 agent 段时也能读取",
        "src/agent/settings.rs",
        ["default_thinking", "models"],
    ),
    (
        "用户可见版本号包含上游基线+增强修订号",
        "src/version.rs",
        ["ENHANCEMENT_REVISION", "fn full_version", "CARGO_PKG_VERSION"],
    ),
    (
        "--version 与启动横幅输出增强版本号",
        "src/main.rs",
        ["version::full_version()"],
    ),
]

OWN_FEATURES = [
    "任务执行期间实时追加指令（Enter 补充当前任务；RPC `steer` 去重、`task_id` 关联及出队/排队交付状态）",
    "`/next` 独立后续任务与任务队列控制",
    "`/thinking`、`/th` + Tab 补全与交互式思考强度选择器",
    "模型思考强度动态调整并持久化到 `config.json`",
    "底部极简状态栏：Ready/Thinking/Running/Waiting/Compacting/Interrupted/Error 七种语义颜色",
    "终端滚动、渲染、输入栏与 Windows 原生控制台体验优化",
    "内联自然连续对话布局：状态栏与输入栏紧跟内容末尾，空白留在下方，内容满屏后自然滚动，缩放重算，手动上滚不被后台输出拉回",
    "对话级思考强度持久化：同一对话按模型归属恢复（轮次选项 + 模型绑定的 thread-prefs.json），新对话/清除后按目录 pin、全局默认和模型默认解析",
    "版本号清晰可辨：`yak --version` 与启动横幅输出 `<上游版本>-<增强修订号>`（如 `0.7.0-6`），与发布标签一致",
    "二进制内置并默认启用 `providers` 插件（恢复 `/login`、`/logout` 与服务商预设）",
    "二进制内置并默认启用 `export` 插件（恢复 `/export` 会话导出）",
]

RESTORED_COMMANDS = [
    "`/login`：恢复服务商登录向导与预设（基于上游 0.7 `providers` 插件，不自带回旧认证代码）",
    "`/logout`：随 `providers` 插件恢复服务商移除",
    "`/export [--html] [PATH]`：随 `export` 插件恢复会话导出",
    "`/th` + Tab：继续补全为 `/thinking`，保留 `/thinking <level>` 参数形式",
]

FEATURE_CHECKS = REQUIRED_FEATURES


def load_baseline(root: Path = ROOT) -> dict:
    return json.loads((root / ".github" / "upstream-baseline.json").read_text(encoding="utf-8"))


def cmd_check_features(args: argparse.Namespace) -> int:
    root = Path(args.root).resolve()
    missing: list[str] = []
    for label, rel, needles in REQUIRED_FEATURES:
        path = root / rel
        if not path.is_file():
            missing.append(f"{label}: missing file {rel}")
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        for needle in needles:
            if needle not in text:
                missing.append(f"{label}: {rel} no longer contains {needle!r}")
    if missing:
        print("自有增强功能检查失败：", file=sys.stderr)
        for item in missing:
            print(f"  - {item}", file=sys.stderr)
        return 1
    print(f"自有增强功能检查通过：{len(REQUIRED_FEATURES)} 组标记全部存在")
    return 0


def update_sync_log(doc: str, row: str) -> str:
    start = "<!-- sync-log:start -->"
    end = "<!-- sync-log:end -->"
    if start not in doc or end not in doc:
        raise SystemExit("docs/维护手册.md is missing sync-log markers")
    head, rest = doc.split(start, 1)
    body, tail = rest.split(end, 1)
    lines = body.strip("\n").splitlines()
    if len(lines) < 2:
        raise SystemExit("docs/维护手册.md sync-log table is incomplete")
    # insert newest row right after the table header separator
    lines.insert(2, row)
    return head + start + "\n" + "\n".join(lines) + "\n" + end + tail


def cmd_bump(args: argparse.Namespace) -> int:
    root = Path(args.root).resolve()
    baseline_path = root / ".github" / "upstream-baseline.json"
    data = json.loads(baseline_path.read_text(encoding="utf-8"))
    old_tag = data.get("upstream_tag", "")
    if args.tag:
        data["upstream_tag"] = args.tag
    if args.commit:
        data["upstream_commit"] = args.commit
    data["enhancement_revision"] = args.revision
    if args.date:
        data["last_sync"] = args.date
    baseline_path.write_text(
        json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    # Keep the fork-owned user-facing version in lockstep with the baseline.
    version_path = root / "src" / "version.rs"
    if version_path.is_file():
        version_src = version_path.read_text(encoding="utf-8")
        version_src = re.sub(
            r'pub const ENHANCEMENT_REVISION: &str = "[0-9]+";',
            f'pub const ENHANCEMENT_REVISION: &str = "{args.revision}";',
            version_src,
            count=1,
        )
        version_path.write_text(version_src, encoding="utf-8", newline="\n")

    doc_path = root / "docs" / "维护手册.md"
    if doc_path.is_file():
        doc = doc_path.read_text(encoding="utf-8")
        row = (
            f"| {data.get('last_sync', '')} | {data['upstream_tag']} | "
            f"`{data['upstream_commit'][:12]}` | 上游基线同步（{old_tag or '初始'} → "
            f"{data['upstream_tag']}），增强版修订号重置为 {data['enhancement_revision']} |"
        )
        doc = update_sync_log(doc, row)
        doc = re.sub(
            r"- 当前对应上游版本：.*",
            f"- 当前对应上游版本：{data['upstream_tag']}（提交 `{data['upstream_commit']}`）",
            doc,
            count=1,
        )
        doc = re.sub(
            r"- 当前增强版修订号：.*",
            f"- 当前增强版修订号：{data['enhancement_revision']}（程序版本 `{data['upstream_tag'].lstrip('v')}-{data['enhancement_revision']}`，标签 `llm-yak-{data['upstream_tag']}-{data['enhancement_revision']}`）",
            doc,
            count=1,
        )
        doc_path.write_text(doc, encoding="utf-8")

    print(
        f"baseline: {data['upstream_tag']} @ {data['upstream_commit'][:12]}, "
        f"revision {data['enhancement_revision']}"
    )
    return 0


def notes_body(upstream_log: str, tag: str, version: str | None) -> str:
    baseline = load_baseline()
    revision = baseline.get("enhancement_revision", 1)
    parts = [
        f"# Yak 自维护增强版 {tag}",
        "",
        f"- 上游基线：`{baseline['upstream_tag']}`（`{baseline['upstream_commit']}`）",
        f"- 增强版修订号：`{revision}`",
        "- 构建目标：`x86_64-pc-windows-msvc`（Windows x64）",
        "",
        "## 上游更新",
        "",
    ]
    log = upstream_log.strip()
    if log:
        parts.append("```")
        parts.append(log)
        parts.append("```")
    else:
        parts.append(
            f"本次保持上游基线 `{baseline['upstream_tag']}`，无新增上游提交；"
            "包含自有增强功能维护与回归验证。"
        )
    parts += ["", "## 自有增强功能（完整保留）", ""]
    parts += [f"- {item}" for item in OWN_FEATURES]
    parts += ["", "## 已恢复的常用命令", ""]
    parts += [f"- {item}" for item in RESTORED_COMMANDS]
    parts += [
        "",
        "## 发布文件",
        "",
        "- `yak.exe`：Windows x64 可执行文件",
        "- `yak.exe.sha256`：SHA-256 校验文件",
        "",
        "## 使用与更新",
        "",
        "```powershell",
        "powershell -ExecutionPolicy Bypass -File install-llm-yak.ps1",
        "```",
        "",
        "该脚本默认从 `gukey/llm` 的增强版发行获取更新，不会用上游官方版本覆盖增强版。",
        "",
    ]
    if version:
        parts += [f"对应版本：`llm-yak-v{version}`", ""]
    return "\n".join(parts)


def cmd_notes(args: argparse.Namespace) -> int:
    upstream_log = ""
    if args.upstream_log and Path(args.upstream_log).is_file():
        upstream_log = Path(args.upstream_log).read_text(encoding="utf-8")
    body = notes_body(upstream_log, args.tag, args.version)
    if args.out:
        Path(args.out).write_text(body, encoding="utf-8")
        print(f"wrote {args.out}")
    else:
        print(body)
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_check = sub.add_parser("check-features")
    p_check.add_argument("--root", default=str(ROOT))
    p_check.set_defaults(func=cmd_check_features)

    p_bump = sub.add_parser("bump")
    p_bump.add_argument("--root", default=str(ROOT))
    p_bump.add_argument("--tag")
    p_bump.add_argument("--commit")
    p_bump.add_argument("--revision", type=int, default=1)
    p_bump.add_argument("--date", default="")
    p_bump.set_defaults(func=cmd_bump)

    p_notes = sub.add_parser("notes")
    p_notes.add_argument("--upstream-log", default="")
    p_notes.add_argument("--tag", required=True)
    p_notes.add_argument("--version", default="")
    p_notes.add_argument("--out", default="")
    p_notes.set_defaults(func=cmd_notes)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
