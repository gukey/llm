"""Windows native console combinations for auto-compaction, multi-Agent,
cancel recovery and frequent semantic-status changes.

Run: python .github/ci_windows_compact_console.py target/release/yak.exe

This is a Windows-only companion to ci_windows_conhost_stability.py. It uses a
real hidden conhost (via ci_windows_live_terminal.Console), a local mock
OpenAI-compatible SSE server, and exercises combinations that unit tests cannot
observe: inline footer with Compacting + user draft, multi-Agent lanes during
window resizing, all seven status labels, repeated compactions, cancellation
and post-cancel recovery.
"""
from __future__ import annotations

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
    print("Native Windows compact console test skipped on this platform")
    sys.exit(0)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github"))
import ci_windows_conhost_stability as base  # noqa: E402

wt = base.wt
LOCK = threading.Lock()
compact_round = 0
state_round = 0
multi_main_round = 0
summary_calls = 0
multi_active = 0
multi_max_active = 0
multi_overlap = threading.Event()


def content_text(content):
    if isinstance(content, list):
        return " ".join(
            part.get("text", "") for part in content if isinstance(part, dict)
        )
    return content or ""


def last_user_prompt(body):
    for message in reversed(body.get("messages", [])):
        if message.get("role") == "user":
            return content_text(message.get("content"))
    return ""


def is_summary_request(body):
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
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        try:
            write(lambda delta, stop=None: self.wfile.write(
                b"data: " + json.dumps(
                    {"choices": [{"index": 0, "delta": delta, "finish_reason": stop}]},
                    ensure_ascii=False,
                ).encode("utf-8") + b"\n\n"
            ) or self.wfile.flush())
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def do_POST(self):
        global compact_round, state_round, multi_main_round, summary_calls
        global multi_active, multi_max_active
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        prompt = last_user_prompt(body)
        if is_summary_request(body):
            with LOCK:
                summary_calls += 1
                serial = summary_calls
            def summary_write(chunk):
                time.sleep(1.1)
                chunk({"content": f"SUMMARY compact-console {serial}\n"})
                chunk({}, "stop")
            self._sse(summary_write)
            return
        if "error probe" in prompt:
            payload = b'{"error":{"message":"mock deterministic client error"}}'
            self.send_response(400)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if prompt.startswith("CHILD-"):
            with LOCK:
                multi_active += 1
                multi_max_active = max(multi_max_active, multi_active)
                if multi_active >= 2:
                    multi_overlap.set()
            try:
                has_tool_result = any(
                    m.get("role") == "tool" for m in body.get("messages", [])
                )
                side = "A" if "CHILD-A" in prompt else "B"
                def child_write(chunk):
                    time.sleep(0.25)
                    if has_tool_result:
                        chunk({"content": f"{side}-DONE\n"})
                        chunk({}, "stop")
                    else:
                        cmd = (
                            f"1..20 | ForEach-Object {{ Write-Output 'child-{side} 并行输出 中文行 ' + $_; "
                            "Start-Sleep -Milliseconds 25 }"
                        )
                        chunk({"tool_calls": [{
                            "index": 0, "id": f"child-{side}-bash", "type": "function",
                            "function": {"name": "bash", "arguments": json.dumps({"command": cmd})},
                        }]})
                        chunk({}, "tool_calls")
                self._sse(child_write)
            finally:
                with LOCK:
                    multi_active -= 1
            return
        if "compact stream probe" in prompt:
            with LOCK:
                compact_round += 1
                r = compact_round
            def compact_write(chunk):
                if r <= 8:
                    cmd = (
                        f"1..60 | ForEach-Object {{ Write-Output 'compact-round-{r} 自动压缩期间持续输出唯一行 {r}-' + $_ }}"
                    )
                    chunk({"content": f"round {r}\n"})
                    chunk({"tool_calls": [{
                        "index": 0, "id": f"compact-{r}", "type": "function",
                        "function": {"name": "bash", "arguments": json.dumps({"command": cmd})},
                    }]})
                    chunk({}, "tool_calls")
                else:
                    for part in ("COMPACT-", "OK\n"):
                        chunk({"content": part})
                        time.sleep(0.05)
                    chunk({}, "stop")
            self._sse(compact_write)
            return
        if "multi console probe" in prompt:
            with LOCK:
                multi_main_round += 1
                r = multi_main_round
            def multi_write(chunk):
                if r == 1:
                    tasks = [
                        {"id": "a", "name": "并行A", "task": "CHILD-A slow console output"},
                        {"id": "b", "name": "并行B", "task": "CHILD-B slow console output"},
                    ]
                    chunk({"tool_calls": [{
                        "index": 0, "id": "multi-1", "type": "function",
                        "function": {"name": "subagents", "arguments": json.dumps({
                            "max_concurrency": 2, "tasks": tasks,
                        })},
                    }]})
                    chunk({}, "tool_calls")
                else:
                    for part in ("MULTI-", "OK\n"):
                        chunk({"content": part})
                        time.sleep(0.05)
                    chunk({}, "stop")
            self._sse(multi_write)
            return
        if "states probe" in prompt:
            with LOCK:
                state_round += 1
                r = state_round
            def state_write(chunk):
                if r == 1:
                    for i in range(8):
                        chunk({"reasoning_content": f"思考中状态保持 {i}\n"})
                        time.sleep(0.03)
                    for i in range(8):
                        chunk({"content": f"运行输出状态保持 {i}\n"})
                        time.sleep(0.03)
                    chunk({"tool_calls": [{
                        "index": 0, "id": "state-tool", "type": "function",
                        "function": {"name": "bash", "arguments": json.dumps({
                            "command": "Start-Sleep -Milliseconds 900; Write-Output state-tool-ok",
                        })},
                    }]})
                    chunk({}, "tool_calls")
                else:
                    # A silent provider wait lets the Waiting footer settle.
                    time.sleep(1.0)
                    for part in ("STATES-", "OK\n"):
                        chunk({"content": part})
                        time.sleep(0.04)
                    chunk({}, "stop")
            self._sse(state_write)
            return
        if "cancel probe" in prompt:
            def cancel_write(chunk):
                for i in range(80):
                    chunk({"content": f"取消探测持续输出 {i}\n"})
                    time.sleep(0.05)
                chunk({}, "stop")
            self._sse(cancel_write)
            return
        def default_write(chunk):
            time.sleep(0.3)
            chunk({"content": "AFTER-CANCEL-OK\n"})
            chunk({}, "stop")
        self._sse(default_write)


def observe_rows(console, proc, predicate, timeout, seen, *, draft=None):
    deadline = time.monotonic() + timeout
    rows = []
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"yak exited {proc.returncode} while waiting")
        rows = console.screen()
        foot = base.footer(rows)
        if foot is not None:
            status_row = rows[foot[0]]
            for word in ("Ready", "Thinking", "Running", "Waiting", "Compacting", "Interrupted", "Error"):
                if f"● {word}" in status_row or (
                    word in status_row and "Thinking:" in status_row
                ):
                    seen.add(word)
            if draft is not None and "Compacting" in status_row and not draft["sent"]:
                console.write(draft["text"])
                draft["sent"] = True
                draft["observed_at"] = time.monotonic()
        if predicate(rows):
            return rows
        time.sleep(0.03)
    raise AssertionError(("timeout waiting for native console state", timeout, rows[-12:]))


def main(binary: str) -> int:
    binary = str(Path(binary).resolve())
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(
            prefix="yak-compact-console-", ignore_cleanup_errors=True
        ) as tmp:
            root = Path(tmp)
            user, work = root / "user", root / "work"
            user.mkdir()
            work.mkdir()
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
                            "options": {"mock/m": {"context_window": 7000}},
                        },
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
            seen: set[str] = set()
            try:
                console = wt.Console(proc)
                rows = observe_rows(
                    console,
                    proc,
                    lambda r: any("mock/m" in x for x in r) and base.footer(r) is not None,
                    20,
                    seen,
                )
                assert "Ready" in seen

                # 1) Thinking -> Running -> Waiting -> final, then repeated
                #    compactions with continuous tool output and a draft typed
                #    while the footer says Compacting.
                console.write("states probe\r")
                rows = observe_rows(
                    console,
                    proc,
                    lambda r: any("STATES-OK" in x for x in r)
                    and base.footer(r) is not None
                    and "Ready" in r[base.footer(r)[0]],
                    30,
                    seen,
                )
                assert base.status_count(rows) == 1, rows
                console.write("compact stream probe\r")
                draft = {"text": "压缩中追加输入 保留草稿", "sent": False, "observed_at": 0.0}
                rows = observe_rows(
                    console,
                    proc,
                    lambda r: any("COMPACT-OK" in x for x in r)
                    and base.footer(r) is not None
                    and "Ready" in r[base.footer(r)[0]],
                    120,
                    seen,
                    draft=draft,
                )
                assert "Compacting" in seen, f"Compacting never observed: {seen}"
                assert draft["sent"], "Compacting footer was never visible long enough to type"
                assert any(draft["text"] in x for x in rows), (
                    "draft typed during compaction was lost",
                    rows[-12:],
                )
                assert base.status_count(rows) == 1, rows
                assert summary_calls >= 2, f"expected repeated compactions, got {summary_calls}"
                console.write("\x15")
                rows = observe_rows(
                    console,
                    proc,
                    lambda r: base.footer(r) is not None
                    and "Ready" in r[base.footer(r)[0]]
                    and not any(draft["text"] in x for x in r),
                    15,
                    seen,
                )
                assert proc.poll() is None, "yak died during repeated compaction"

                # 2) Real multi-Agent concurrency (two child requests overlap)
                #    while the console window is resized continuously.
                console.write("multi console probe\r")
                assert multi_overlap.wait(20), "child Agent requests did not overlap"
                stop = threading.Event()
                resizer = threading.Thread(
                    target=base.resize_for, args=(console, 3.0, stop), daemon=True
                )
                resizer.start()
                rows = observe_rows(
                    console,
                    proc,
                    lambda r: any("MULTI-OK" in x for x in r)
                    and base.footer(r) is not None
                    and "Ready" in r[base.footer(r)[0]],
                    40,
                    seen,
                )
                stop.set()
                resizer.join(timeout=2)
                assert proc.poll() is None, "yak died during multi-Agent resize"
                assert multi_max_active >= 2, multi_max_active
                assert base.status_count(rows) == 1, rows

                # 3) Task cancellation: Running -> Ctrl+C -> recovery.
                console.write("cancel probe\r")
                observe_rows(
                    console,
                    proc,
                    lambda r: base.footer(r) is not None
                    and "Running" in r[base.footer(r)[0]],
                    15,
                    seen,
                )
                time.sleep(0.4)
                console.write("\x03")
                observe_rows(
                    console,
                    proc,
                    lambda r: base.footer(r) is not None
                    and "Interrupted" in r[base.footer(r)[0]],
                    15,
                    seen,
                )
                assert "Interrupted" in seen, f"Interrupted never observed: {seen}"
                # The status flips when cancellation is accepted; give the
                # task teardown/repl input handoff a moment before typing the
                # next prompt (matching the existing native terminal suite).
                time.sleep(1.0)
                # The interrupted phase is the honest resting label for that
                # cancelled task; the next prompt recovers to normal phases
                # and finishes Ready without stale footer rows.
                console.write("recovery probe\r")
                rows = observe_rows(
                    console,
                    proc,
                    lambda r: any("AFTER-CANCEL-OK" in x for x in r)
                    and base.footer(r) is not None
                    and "Ready" in r[base.footer(r)[0]],
                    20,
                    seen,
                )
                assert base.status_count(rows) == 1, rows

                # 4) A real provider error shows Error and recovers.
                console.write("error probe\r")
                observe_rows(
                    console,
                    proc,
                    lambda r: base.footer(r) is not None
                    and "Error" in r[base.footer(r)[0]],
                    15,
                    seen,
                )
                time.sleep(0.8)
                console.write("recovery probe two\r")
                rows = observe_rows(
                    console,
                    proc,
                    lambda r: any("AFTER-CANCEL-OK" in x for x in r)
                    and base.footer(r) is not None
                    and "Ready" in r[base.footer(r)[0]],
                    20,
                    seen,
                )
                assert base.status_count(rows) == 1, rows
                assert {
                    "Ready",
                    "Thinking",
                    "Running",
                    "Waiting",
                    "Compacting",
                    "Interrupted",
                    "Error",
                } <= seen, f"not all seven states observed: {seen}"
                assert proc.poll() is None, "yak died before controlled exit"
                console.write("/exit\r")
                code = proc.wait(timeout=15)
                assert code == 0, f"yak exit code {code}"
                print(
                    "Native compact console combinations passed:",
                    f"states={sorted(seen)}",
                    f"summaries={summary_calls}",
                    f"max_parallel_children={multi_max_active}",
                    flush=True,
                )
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
    sys.exit(main(sys.argv[1]))
