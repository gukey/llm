"""Native Windows conhost stability regression for the inline live footer.

Run with: python .github/ci_windows_conhost_stability.py target/release/yak.exe

This suite is Windows-only and deliberately uses a hidden traditional
console (CreateProcess(CREATE_NEW_CONSOLE), not a pipe) so the real conhost
VT/erase/resize paths are exercised. It covers three P0 failure modes from
the maintained 0.7.0-6 branch:

* tool action/output chrome overwriting the live status row and composer
  (a bare eprintln bypassed the footer's single-writer path);
* a very large multi-line Chinese draft at the idle prompt causing one full
  VT erase + repaint per key, burying conhost under a redraw backlog;
* streaming output while the console window geometry keeps changing, which
  must not race the footer with relative cursor/erase sequences or lose
  streamed output.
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
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

if os.name != "nt":
    print("Native Windows conhost stability test skipped on this platform")
    sys.exit(0)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github"))
import ci_windows_live_terminal as wt  # noqa: E402

STREAM_LINES = 1200
IDLE_LINES = 80
requests = []
tool_task_seen = threading.Event()
stream_done = threading.Event()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        requests.append(body)
        prompt = ""
        for message in reversed(body.get("messages", [])):
            if message.get("role") == "user":
                content = message.get("content") or ""
                if isinstance(content, list):
                    content = " ".join(
                        part.get("text", "") for part in content if isinstance(part, dict)
                    )
                prompt = content
                break
        has_tool_result = any(m.get("role") == "tool" for m in body.get("messages", []))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def chunk(delta, stop=None):
            data = {"choices": [{"index": 0, "delta": delta, "finish_reason": stop}]}
            self.wfile.write(b"data: " + json.dumps(data).encode() + b"\n\n")
            self.wfile.flush()

        try:
            if "tool footer probe" in prompt:
                if has_tool_result:
                    chunk({"content": "after tool footer probe\n"}, "stop")
                else:
                    chunk({"content": "before tool footer probe\n"})
                    # Leave time for a draft to arrive in the live composer
                    # (the crash screenshot was taken with one already typed).
                    time.sleep(0.8)
                    chunk({
                        "tool_calls": [{
                            "index": 0, "id": "footer-probe", "type": "function",
                            "function": {"name": "bash", "arguments": json.dumps({
                                "command": (
                                    "Get-ChildItem C:\\Users\\Administrator -Force | "
                                    "Select-Object Mode,Name; Get-ChildItem C:\\ -Force | "
                                    "Select-Object Mode,Name,Length; "
                                    "Start-Sleep -Milliseconds 1500; "
                                    "Write-Output 'tool output 中文'"
                                )
                            })},
                        }]
                    })
                    chunk({}, "tool_calls")
                    tool_task_seen.set()
            elif "resize stream probe" in prompt:
                for i in range(STREAM_LINES):
                    chunk({"content": f"缩放流式输出 第{i}行 中文宽度字符\n"})
                chunk({}, "stop")
                stream_done.set()
            else:
                chunk({"content": "ok\n"}, "stop")
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass


def footer(rows):
    words = (
        "Ready",
        "Thinking",
        "Running",
        "Waiting",
        "Compacting",
        "Interrupted",
        "Error",
    )
    for i in range(len(rows) - 2, -1, -1):
        if "Thinking:" in rows[i] and any(word in rows[i] for word in words):
            if rows[i + 1].startswith(">"):
                return i, i + 1
    return None


def status_count(rows):
    return sum(
        1 for row in rows
        if "Thinking:" in row and any(
            f"\u25cf {word}" in row
            for word in (
                "Ready",
                "Thinking",
                "Running",
                "Waiting",
                "Compacting",
                "Interrupted",
                "Error",
            )
        )
    )


def wait_rows(console, proc, predicate, description, timeout=20):
    deadline = time.monotonic() + timeout
    rows = []
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"yak exited {proc.returncode} before {description}")
        rows = console.screen()
        if predicate(rows):
            return rows
        time.sleep(0.05)
    raise AssertionError((description, timeout, rows[-12:]))


def resize_for(console, duration, stop):
    """Rapid relative window resizes, kept around the live cursor."""
    end = time.monotonic() + duration
    i = 0
    while time.monotonic() < end and not stop.is_set():
        i += 1
        info = console.info()
        height = 9 if i % 2 else 26
        width = 58 if i % 3 else 108
        top = max(0, info.cursor.y - height + 1)
        rect = wt.Rect(
            info.window.left,
            top,
            min(info.size.x - 1, info.window.left + width - 1),
            min(info.size.y - 1, top + height - 1),
        )
        wt.kernel.SetConsoleWindowInfo(console.output, True, ctypes.byref(rect))
        time.sleep(0.004)


def main(binary: str) -> int:
    binary = str(Path(binary).resolve())
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(
            prefix="yak-conhost-stability-", ignore_cleanup_errors=True
        ) as tmp:
            root = Path(tmp)
            user, work = root / "user", root / "work"
            user.mkdir()
            work.mkdir()
            (user / "config.json").write_text(
                json.dumps({
                    "providers": {
                        "mock": {
                            "kind": "openai-compat",
                            "api_key": "test",
                            "base_url": f"http://127.0.0.1:{server.server_port}/v1",
                            "models": ["m"],
                        }
                    },
                    "models": {"default": "mock/m"},
                }),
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
                    console, proc,
                    lambda r: any("mock/m" in x for x in r) and footer(r) is not None,
                    "startup footer",
                )

                # 1) A tool action line must go through the live writer: the
                #    status row and composer stay intact while the tool runs.
                console.write("tool footer probe\r")
                # Type the draft while the model is still preparing the call,
                # exactly like the crash screenshot: the old writer left the
                # tail of this composer row glued to the wrapped action line.
                draft_probe = (
                    "小技巧、轻量、快速、单文件运行的前提下，使其具备可靠的长任务执行、"
                    "上下文管理、成本控制及复杂任务协同能力。"
                )
                console.write(draft_probe)
                assert tool_task_seen.wait(15), "tool probe request never arrived"
                wait_rows(
                    console, proc,
                    lambda r: any("$ run Get-ChildItem C:\\Users\\Administrator" in x for x in r),
                    "tool action line with the live footer",
                )
                # The probe command sleeps 1.5s; read the footer while the
                # tool is still running, not after a later redraw repaired it.
                time.sleep(0.35)
                rows = console.screen()
                foot = footer(rows)
                assert foot is not None and "Running" in rows[foot[0]], rows
                assert rows[foot[1]].startswith(">"), rows
                assert draft_probe in rows[foot[1]], rows
                assert status_count(rows) == 1, rows
                action = next(i for i, row in enumerate(rows) if row.startswith("$ run Get-ChildItem"))
                # The wrapped continuation row must not contain the old
                # composer tail (baseline merges "...协同能力。▏" into it).
                assert action + 1 < len(rows), rows
                assert rows[action + 1].startswith("  "), rows
                assert "成本控制及复杂任务协同能力" not in rows[action + 1], rows
                wait_rows(
                    console, proc,
                    lambda r: any("after tool footer probe" in x for x in r)
                    and footer(r) is not None and "Ready" in r[footer(r)[0]],
                    "tool probe completion",
                )
                console.write("\x15")  # Ctrl+U clears the probe draft at idle
                wait_rows(
                    console, proc,
                    lambda r: footer(r) is not None
                    and "Ready" in r[footer(r)[0]]
                    and "小技巧、轻量、快速" not in r[footer(r)[1]],
                    "probe draft cleared",
                )

                # 2) Stream Chinese output while the console window is resized.
                #    Fixed geometry must settle and flush all 1200 lines in
                #    order; the process and console must stay responsive.
                console.write("resize stream probe\r")
                stop = threading.Event()
                resizer = threading.Thread(
                    target=resize_for, args=(console, 20.0, stop), daemon=True
                )
                resizer.start()
                assert stream_done.wait(15), "resize stream request never finished"
                rows = wait_rows(
                    console, proc,
                    lambda r: any(f"第{STREAM_LINES - 1}行" in x for x in r)
                    and footer(r) is not None
                    and "Ready" in r[footer(r)[0]],
                    "resize stream completion",
                    timeout=40,
                )
                stop.set()
                resizer.join(timeout=2)
                assert proc.poll() is None, "yak exited during resize stream"
                assert status_count(rows) == 1, rows

                # 3) A large multi-line Chinese draft must not issue one full
                #    erase/repaint per key. After Ctrl+C clears it, the idle
                #    prompt must be responsive again within a few seconds.
                draft = "\n".join(
                    f"{i:02d} 中文长命令自动换行与光标坐标计算 宽字符宽字符宽字符"
                    for i in range(IDLE_LINES)
                )
                for i in range(0, len(draft), 64):
                    console.write(draft[i:i + 64])
                console.write("\x03")
                rows = wait_rows(
                    console, proc,
                    lambda r: footer(r) is not None
                    and "Ready" in r[footer(r)[0]]
                    and "中文长命令自动换行与光标坐标计算" not in r[footer(r)[1]],
                    "long draft cleared after Ctrl+C",
                    timeout=15,
                )
                assert proc.poll() is None, "yak exited after large paste"
                console.write("/exit\r")
                code = proc.wait(timeout=15)
                assert code == 0, f"yak exit code {code}"
                print("Native conhost stability passed", flush=True)
            finally:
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
    raise SystemExit(main(sys.argv[1]))
