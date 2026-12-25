"""Native Windows long-session / IME-input / supplemental-append stress test.

Run: python .github/ci_windows_long_session.py target/release/yak.exe

Drives a real hidden conhost through:
  * 50 Chinese/mixed rounds with rapid input checks and IME `VK_PROCESSKEY`
    records injected while each task runs (old builds hung on those until a
    key or ctrl+c unblocked `ReadConsoleW`);
  * 105 total rounds against a small context window with real read-tool
    output, verifying at least 3 applied compactions and that input never
    locks after output/compaction boundaries;
  * mid-task supplements typed while a response is streaming (delivered at the
    next safe boundary without ctrl+c) and interrupt-then-resume input;
  * immediate next-message submission right after a task returns to Ready.

This uses simulated Unicode input records (including VK_PROCESSKEY); it is not
a real Windows IME keystroke acceptance run.
"""

from __future__ import annotations

import ctypes
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

if os.name != "nt":
    print("Native Windows long-session test skipped on this platform")
    sys.exit(0)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github"))
import ci_windows_live_terminal as wt  # noqa: E402

requests: list[dict] = []
summary_calls = 0
hold_started = threading.Event()
hold_release = threading.Event()
lock = threading.Lock()


def content_text(content) -> str:
    if isinstance(content, list):
        return " ".join(
            part.get("text", "") for part in content if isinstance(part, dict)
        )
    return content or ""


def last_user_prompt(body) -> str:
    for message in reversed(body.get("messages", [])):
        if message.get("role") == "user":
            return content_text(message.get("content"))
    return ""


def all_user_text(body) -> str:
    return "\n".join(
        content_text(m.get("content"))
        for m in body.get("messages", [])
        if m.get("role") == "user"
    )


def is_summary(body) -> bool:
    for message in body.get("messages", []):
        if message.get("role") == "system" and "context summarization assistant" in content_text(
            message.get("content")
        ):
            return True
    return False


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *args):
        pass

    def _sse(self, write):
        try:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def chunk(delta, stop=None):
                data = {
                    "choices": [{"index": 0, "delta": delta, "finish_reason": stop}]
                }
                self.wfile.write(
                    b"data: " + json.dumps(data).encode() + b"\n\n"
                )
                self.wfile.flush()

            write(chunk)
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def do_POST(self):
        global summary_calls
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        prompt = last_user_prompt(body)
        with lock:
            requests.append(body)
        if is_summary(body):
            with lock:
                summary_calls += 1
                serial = summary_calls

            def write(chunk):
                time.sleep(0.02)
                chunk({"content": f"SUMMARY compact-session {serial}\n"}, "stop")

            self._sse(write)
            return

        def write(chunk):
            if "interrupt-long" in prompt:
                for i in range(400):
                    chunk({"content": f"长任务持续流式输出 {i}\n"})
                    time.sleep(0.05)
                return
            if "hold-stream" in prompt and "期间追加" not in all_user_text(body):
                chunk({"content": "hold-stream 第一段\n"})
                hold_started.set()
                hold_release.wait(25)
                chunk({"content": "hold-stream 结束\n"}, "stop")
                return
            if prompt.startswith("工具轮") and not any(
                m.get("role") == "tool" for m in body.get("messages", [])
            ):
                chunk(
                    {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": "big-read",
                                "type": "function",
                                "function": {
                                    "name": "read",
                                    "arguments": json.dumps(
                                        {"path": "big.txt", "offset": 1, "limit": 120}
                                    ),
                                },
                            }
                        ]
                    }
                )
                chunk({}, "tool_calls")
                return
            tag = "OK"
            for part in prompt.split():
                if part.startswith("hi-") or part.startswith("post-"):
                    tag = part + "-OK"
            if tag == "OK":
                # Round marker based on the request sequence so the console
                # can wait for this exact answer.
                tag = f"REQ{len(requests)}-OK"
            time.sleep(0.01)
            for i in range(32):
                chunk({"content": f"第{i}行中文历史输出内容 ABCDEF 记录\n"})
            chunk({"content": f"{tag}\n"}, "stop")

        self._sse(write)


def find_rows(rows):
    for i in range(len(rows) - 2, -1, -1):
        if "Thinking:" in rows[i] and any(
            word in rows[i]
            for word in ("Ready", "Running", "Waiting", "Thinking", "Interrupted", "Error", "Compacting")
        ):
            if rows[i + 1].startswith(">"):
                return i, i + 1
    return None


def wait_rows(console, proc, predicate, description, timeout=20):
    deadline = time.monotonic() + timeout
    rows = []
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"yak exited {proc.returncode} before {description}")
        rows = console.screen()
        if predicate(rows):
            return rows
        time.sleep(0.035)
    raise AssertionError((description, rows[-10:]))


class Key16(ctypes.Structure):
    _fields_ = [
        ("down", wintypes.BOOL),
        ("repeat", wintypes.WORD),
        ("vk", wintypes.WORD),
        ("scan", wintypes.WORD),
        ("char", wintypes.WORD),
        ("state", wintypes.DWORD),
    ]


class Event16(ctypes.Union):
    _fields_ = [("key", Key16), ("raw", ctypes.c_byte * 16)]


class Input16(ctypes.Structure):
    _fields_ = [("typ", wintypes.WORD), ("event", Event16)]


_input_kernel = ctypes.WinDLL("kernel32", use_last_error=True)
_write_console_input = _input_kernel.WriteConsoleInputW
_write_console_input.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
]
_write_console_input.restype = wintypes.BOOL


def write_text(console, text: str):
    """Write UTF-16 code units, including surrogate pairs for Emoji."""
    raw = text.encode("utf-16-le")
    units = [raw[i] | (raw[i + 1] << 8) for i in range(0, len(raw), 2)]
    keys = {"\r": 13, "\t": 9, "\x1b": 27, "\x03": 67}
    records = (Input16 * len(units))()
    for i, unit in enumerate(units):
        ch = chr(unit)
        vk = ord(ch.upper()) if ch.isascii() and ch.isalpha() else keys.get(ch, 0)
        records[i].typ = 1
        records[i].event.key = Key16(1, 1, vk, 0, unit, 0)
    count = wintypes.DWORD()
    wt.wincheck(
        _write_console_input(
            console.input,
            ctypes.cast(records, ctypes.c_void_p),
            len(units),
            ctypes.byref(count),
        )
    )
    assert count.value == len(units)


def inject_process_key(console):
    count = wintypes.DWORD()
    for down in (1, 0):
        record = wt.Input()
        record.typ = 1
        record.event.key = wt.Key(down, 1, 0xE5, 0, "\0", 0)
        wt.kernel.WriteConsoleInputW(
            console.input, ctypes.byref(record), 1, ctypes.byref(count)
        )


def main(binary: str) -> int:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(
            prefix="yak-long-session-", ignore_cleanup_errors=True
        ) as tmp:
            root = Path(tmp)
            user, work = root / "user", root / "work"
            user.mkdir()
            work.mkdir()
            # A large readable file for the real `read` tool history rounds.
            (work / "big.txt").write_text(
                "".join(f"big line {i} 中文工具输出 ABCDEF\n" for i in range(600)),
                encoding="utf-8",
            )
            (user / "config.json").write_text(
                json.dumps(
                    {
                        "providers": {
                            "mock": {
                                "kind": "openai-compat",
                                "api_key": "test",
                                "base_url": f"http://127.0.0.1:{server.server_port}/v1",
                                "models": ["m"],
                            }
                        },
                        "models": {
                            "default": "mock/m",
                            "options": {"mock/m": {"context_window": 9000}},
                        },
                        "agent": {"keep_recent_tokens": 1500},
                    }
                ),
                encoding="utf-8",
            )
            env = {**os.environ, "YAK_USER_PATH": str(user), "TERM": "xterm-256color"}
            env.pop("NO_COLOR", None)
            startup = subprocess.STARTUPINFO()
            startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
            startup.wShowWindow = 0
            proc = subprocess.Popen(
                [binary, "--approval", "allow"],
                cwd=work,
                env=env,
                creationflags=subprocess.CREATE_NEW_CONSOLE,
                startupinfo=startup,
            )
            console = None
            try:
                console = wt.Console(proc)
                wait_rows(
                    console, proc, lambda r: find_rows(r) is not None, "startup prompt"
                )

                # Phase 1: 50 Chinese/mixed rounds with process-key injection
                # and immediate-repaint / cursor-row checks.
                mixed = [
                    "中文输入第一轮",
                    "中英混合 input 123 全角ＡＢＣ",
                    "Emoji 😀 测试🚀",
                    "多行\n第二行中文",
                ]
                for i in range(50):
                    body = f"{mixed[i % len(mixed)]} hi-{i}"
                    write_text(console, body)
                    time.sleep(0.06)
                    rows = console.screen()
                    foot = find_rows(rows)
                    assert foot is not None, ("no footer while typing", i, rows[-6:])
                    # A newline-containing body renders over continuation rows;
                    # the first line still carries the prompt marker.
                    assert rows[foot[1]].startswith(">"), (i, rows[foot[1]])
                    if "\n" not in body:
                        info = console.info()
                        assert info.cursor.y - info.window.top == foot[1], (
                            "caret jumped rows",
                            i,
                            info.cursor.y,
                            foot,
                        )
                    write_text(console, "\r")
                    time.sleep(0.03)
                    # IME composition key records while the watcher owns stdin.
                    inject_process_key(console)
                    wait_rows(
                        console, proc,
                        lambda r, tag=f"hi-{i}-OK": any(tag in x for x in r)
                        and find_rows(r) is not None
                        and "Ready" in r[find_rows(r)[0]],
                        f"Chinese round {i}",
                    )

                # Phase 2: tool-output rounds + 55 more immediate rounds to
                # exceed 100 turns and force multiple real compactions.
                for i in range(2):
                    tag = f"REQ{len(requests) + 2}-OK"
                    prompt = f"工具轮-{i} hi-tool{i}"
                    write_text(console, prompt + "\r")
                    wait_rows(
                        console, proc,
                        lambda r, p=prompt: find_rows(r) is not None
                        and "Ready" in r[find_rows(r)[0]]
                        and any("第31行中文历史输出内容" in x for x in r),
                        f"tool round {i}",
                    )
                    assert len(requests) >= 2
                for i in range(55):
                    tag = f"post-{i}"
                    write_text(console, f"连续会话第{i}轮 {tag}\r")
                    wait_rows(
                        console, proc,
                        lambda r, t=f"{tag}-OK": any(t in x for x in r)
                        and find_rows(r) is not None
                        and "Ready" in r[find_rows(r)[0]],
                        f"long session round {i}",
                    )

                # Phase 3: supplements typed while a response is streaming,
                # delivered at the next safe boundary without ctrl+c.
                hold_started.clear()
                hold_release.clear()
                write_text(console, "hold-stream 任务\r")
                assert hold_started.wait(15), "hold-stream request did not start"
                time.sleep(0.15)
                write_text(console, "期间追加 第一条补充\r")
                time.sleep(0.2)
                write_text(console, "期间追加 第二条补充\r")
                time.sleep(0.25)
                release_index = len(requests)
                hold_release.set()
                post_text = all_user_text(requests[-1]) if requests else ""
                deadline = time.monotonic() + 20
                delivered = False
                while time.monotonic() < deadline:
                    rows = console.screen()
                    foot = find_rows(rows)
                    with lock:
                        recent = [all_user_text(b) for b in requests[release_index:]]
                    if any("期间追加" in text for text in recent):
                        delivered = True
                    if (
                        delivered
                        and foot is not None
                        and "Ready" in rows[foot[0]]
                    ):
                        break
                    time.sleep(0.05)
                assert delivered, ("supplements were not delivered", recent[-3:] if recent else [])
                joined = "\n".join(recent)
                assert "第一条补充" in joined and "第二条补充" in joined, joined[-400:]
                assert post_text is not None

                # Phase 4: interrupt a long streaming task, then continue input
                # without losing the prompt.
                before = len(requests)
                write_text(console, "interrupt-long 长任务\r")
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    rows = console.screen()
                    if any("长任务持续流式输出" in x for x in rows):
                        break
                    time.sleep(0.05)
                write_text(console, "\x03")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and any(x.strip() == "interrupted" for x in r)
                    and not any("长任务持续流式输出 20" in x for x in r),
                    "interrupted task settles",
                    timeout=10,
                )
                # The live task footer shows Interrupted at the interrupt
                # request; wait for the task to finish and the idle prompt to
                # be the input surface before typing the continuation.
                time.sleep(0.25)
                write_text(console, "中断后继续输入 post-interrupt\r")
                wait_rows(
                    console, proc,
                    lambda r: any("post-interrupt-OK" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "post-interrupt input",
                )
                assert len(requests) > before

                write_text(console, "/exit\r")
                code = proc.wait(timeout=15)
                assert code == 0, f"yak exit code {code}"

                # Applied compaction count is recorded in the usage sidecar.
                usage_files = list((user / "usage").glob("*.json"))
                assert usage_files, "usage sidecar missing"
                usage = json.loads(usage_files[0].read_text(encoding="utf-8"))
                compactions = usage.get("compaction_count", 0)
                assert summary_calls >= 3, f"summary calls {summary_calls}"
                assert compactions >= 3, f"applied compactions {compactions} (summaries {summary_calls})"
                assert len(requests) >= 105, len(requests)
                print(
                    f"Native Windows long-session stress passed: requests={len(requests)} "
                    f"summaries={summary_calls} compactions={compactions}",
                    flush=True,
                )
            finally:
                hold_release.set()
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=10)
                    except Exception:
                        proc.kill()
                if console:
                    try:
                        console.close()
                    except Exception:
                        pass
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    raise SystemExit(main(str(Path(sys.argv[1]).resolve())))
