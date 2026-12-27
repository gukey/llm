#!/usr/bin/env python3
"""Regression harness for the maintained gukey/llm yak enhancements.

Usage: python .github/maintained_regression.py <path-to-yak-binary>

Checks the fork's own behavior without any network access:
  * source feature markers still exist (same guard as maintained_sync.py)
  * the binary seeds the bundled providers and export plugins into an
    isolated YAK_USER_PATH before extension discovery
  * the seeded marker records the SHA-256 of every bundled file
  * an existing user-maintained plugin directory is never overwritten
  * the RPC capabilities still advertise mid-task steering features
"""

from __future__ import annotations

import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8", errors="replace")

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github" / "tools"))
import maintained_sync  # noqa: E402


def fail(message: str) -> None:
    print(f"maintained regression failed: {message}", file=sys.stderr)
    raise SystemExit(1)


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    digest.update(path.read_bytes())
    return digest.hexdigest()


def seed_config(user: pathlib.Path) -> None:
    config = {
        "providers": {
            "mock": {
                "kind": "openai-compat",
                "base_url": "http://127.0.0.1:9",
                "api_key": "test-key",
                "models": ["m", "other"],
            }
        },
        "models": {
            "default": "mock/m",
            "thinking": "low",
            "options": {
                "mock/m": {"thinking_levels": '["low","high","custom"]'},
                "mock/other": {"thinking_levels": '["low"]'},
            },
        },
    }
    user.mkdir(parents=True, exist_ok=True)
    (user / "config.json").write_text(json.dumps(config), encoding="utf-8")


def run_rpc(binary: pathlib.Path, user: pathlib.Path, work: pathlib.Path, *flags: str) -> list[dict]:
    work.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env.pop("YAK_MODEL", None)
    env["YAK_USER_PATH"] = str(user)
    env["NO_COLOR"] = "1"
    # The providers/export plugins are Python scripts; make sure the current
    # interpreter's directory is discoverable on every platform.
    env["PATH"] = os.path.dirname(sys.executable) + os.pathsep + env.get("PATH", "")
    payload = (
        '{"id":"1","type":"get_capabilities"}\n'
        '{"id":"2","type":"get_state"}\n'
        '{"type":"quit"}\n'
    )
    proc = subprocess.run(
        [str(binary), "--rpc", *flags],
        input=payload,
        text=True,
        capture_output=True,
        cwd=str(work),
        env=env,
        timeout=120,
    )
    if proc.returncode != 0:
        fail(f"yak --rpc exited {proc.returncode}: {proc.stderr[-1000:]}")
    events = []
    for line in proc.stdout.splitlines():
        line = line.strip()
        if line.startswith("{"):
            events.append(json.loads(line))
    return events


def check_source_markers() -> None:
    if maintained_sync.main(["check-features", "--root", str(ROOT)]) != 0:
        fail("source feature marker check failed")


def check_seeded_plugins(binary: pathlib.Path, tmp: pathlib.Path) -> None:
    user = tmp / "user"
    work = tmp / "work"
    seed_config(user)
    events = run_rpc(binary, user, work)

    seeded = {
        "providers": ["chatgpt.py", "gemini.py", "main.py", "main.yak.json", "presets.json"],
        "export": ["main.py", "main.yak.json"],
    }
    for plugin, names in seeded.items():
        directory = user / "extensions" / plugin
        marker = directory / ".yak-bundled.json"
        if not marker.is_file():
            fail(f"missing bundled marker for {plugin}")
        recorded = json.loads(marker.read_text(encoding="utf-8"))["files"]
        for name in names:
            path = directory / name
            if not path.is_file():
                fail(f"bundled {plugin}/{name} was not seeded")
            if recorded.get(name) != sha256_file(path):
                fail(f"bundled marker hash mismatch for {plugin}/{name}")
            source = ROOT / "extensions" / plugin / name
            # A release built on another platform may embed CRLF while this
            # checkout uses LF (or the reverse); compare content normalized.
            if path.read_bytes().replace(b"\r\n", b"\n") != source.read_bytes().replace(
                b"\r\n", b"\n"
            ):
                fail(f"seeded {plugin}/{name} differs from the embedded source")
        if plugin == "providers":
            text = (directory / "main.py").read_text(encoding="utf-8")
            if '["login", "logout"]' not in text:
                fail("providers plugin no longer advertises /login and /logout")
        if plugin == "export":
            text = (directory / "main.py").read_text(encoding="utf-8")
            if "export" not in text:
                fail("export plugin does not advertise /export")

    capabilities = None
    for event in events:
        if event.get("type") == "response" and event.get("command") == "get_capabilities":
            capabilities = event.get("data") or {}
    if capabilities is None:
        fail("RPC get_capabilities response was not produced")
    session = next((event for event in events if event.get("type") == "session"), {})
    if capabilities.get("protocol") != 4 or session.get("protocol") != 4:
        fail("RPC handshake and capabilities must both advertise protocol 4")
    if session.get("features") != capabilities.get("features"):
        fail("RPC handshake and capabilities disagree on available features")
    if "steer_unprocessed" not in capabilities.get("events", []):
        fail("RPC steer_unprocessed event is no longer advertised")
    for feature in ("mid-task-steering", "event-task-ids", "message-history"):
        if feature not in capabilities.get("features", []):
            fail(f"RPC capability {feature} disappeared")
    for command in ("steer", "follow_up"):
        if command not in capabilities.get("commands", []):
            fail(f"RPC command {command} disappeared")


def check_user_plugin_preserved(binary: pathlib.Path, tmp: pathlib.Path) -> None:
    user = tmp / "user-owned"
    work = tmp / "work-owned"
    seed_config(user)
    plugin = user / "extensions" / "providers"
    plugin.mkdir(parents=True, exist_ok=True)
    custom = b"# user maintained providers plugin\n"
    (plugin / "main.py").write_bytes(custom)
    (plugin / "notes.txt").write_text("keep me", encoding="utf-8")
    run_rpc(binary, user, work)
    if (plugin / "main.py").read_bytes() != custom:
        fail("user-maintained providers/main.py was overwritten")
    if (plugin / "notes.txt").read_text(encoding="utf-8") != "keep me":
        fail("user-maintained providers/notes.txt was overwritten")
    if (plugin / "chatgpt.py").exists():
        fail("bundled files were mixed into a user-maintained providers directory")


def check_thinking_precedence(binary: pathlib.Path, tmp: pathlib.Path) -> None:
    user, work, other = (tmp / name for name in ("pin-user", "pin-work", "other-work"))
    seed_config(user)
    pins = user / "extensions" / "model_pin" / "pins.json"
    pins.parent.mkdir(parents=True)
    pins.write_text(json.dumps({
        str(work): {"model": "mock/m", "thinking": "custom"},
        str(other): "mock/other",
        str(other / "default"): {"model": "mock/other", "thinking": None},
    }), encoding="utf-8")
    threads = user / "threads"
    threads.mkdir()
    thread = "01m99k00000000000000000000"
    turn = {"id": "t1", "ts": "2026-12-27T10:00:00+00:00", "mode": "agent",
            "model": "mock/m", "cwd": str(work), "messages": [], "options": [["thinking", "low"]]}
    (threads / f"{thread}.jsonl").write_text(json.dumps(turn) + "\n", encoding="utf-8")
    (threads / "thread-prefs.json").write_text(json.dumps({thread: {"thinking": "high"}}),
                                              encoding="utf-8")
    for cwd, flags, expected in (
        (work, [], ("mock/m", "custom")),
        (work, ["--session", thread], ("mock/m", "high")),
        (work, ["--session", thread, "--thinking", "off"], ("mock/m", None)),
        (work, ["--session", thread, "-m", "mock/other"], ("mock/other", "low")),
        (other, [], ("mock/other", "low")),
        (other / "default", [], ("mock/other", None)),
    ):
        events = run_rpc(binary, user, cwd, *flags)
        state = next((event.get("data", {}) for event in events if event.get("id") == "2"), {})
        received = (state.get("model"), state.get("thinking"))
        if received != expected:
            fail(f"thinking precedence in {cwd.name} with {flags}: {received!r}, expected {expected!r}")


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    binary = pathlib.Path(sys.argv[1]).resolve()
    if not binary.is_file():
        fail(f"binary not found: {binary}")
    check_source_markers()
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="yak-maintained-regression-"))
    try:
        check_seeded_plugins(binary, tmp)
        check_user_plugin_preserved(binary, tmp)
        check_thinking_precedence(binary, tmp)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("maintained regression passed: bundled plugins, RPC V4, thinking precedence and markers OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
