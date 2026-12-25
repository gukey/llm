"""Native Windows console regression for input hangs, CJK repaint and pastes.

Run: python .github/ci_windows_input_paste.py target/release/yak.exe

Covers the maintained fixes for:
  * rapid Chinese typing at the idle prompt: every committed character
    repaints immediately, the caret stays on the input row and lands on the
    right cell (no wait for the 100 ms poll timeout, no vertical jump);
  * an IME `VK_PROCESSKEY` record arriving during a running task: it is
    consumed as a non-character event, so the watcher thread never blocks in
    ReadConsoleW and task completion returns to the idle prompt without more
    input (the old build froze until a key or ctrl+c);
  * typing while the viewport is scrolled up in a long conversation: the
    live prompt/composer comes back into view and a supplement is delivered;
  * long pasted text (bracketed paste, raw-key bulk burst, or clipboard
    Ctrl+V) becomes an atomic `[文本附件：paste-*.txt | N字符 | L行]` token backed by
    a private session tmp/attachments .txt file, deletes whole, submits only a
    short file reference asking the model to `read` it, and works in the live composer
    during a running task;
  * clipboard image Ctrl+V in the live composer becomes an image token whose
    expanded path is auto-attached to the supplement request (skipped with a
    notice if the runner exposes no clipboard).
"""

from __future__ import annotations

import base64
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
    print("Native Windows input/paste test skipped on this platform")
    sys.exit(0)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github"))
import ci_windows_live_terminal as wt  # noqa: E402

PNG_1X1 = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
)

requests: list[tuple[str, bool]] = []
first_line = threading.Event()
release = threading.Event()
hold_next = {"value": False}


def content_of(message, *, prompt: bool = False):
    content = message.get("content") or ""
    has_image = False
    if isinstance(content, list):
        parts = []
        for part in content:
            if isinstance(part, dict):
                if part.get("type") in ("image_url", "image"):
                    has_image = True
                if prompt:
                    parts.append(part.get("text", ""))
        content = " ".join(parts)
    return content, has_image


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        prompt = ""
        has_image = False
        for message in reversed(body.get("messages", [])):
            if message.get("role") == "user":
                prompt, has_image = content_of(message, prompt=True)
                break
        combined_image = has_image or any(
            content_of(m)[1] for m in body.get("messages", []) if m.get("role") == "user"
        )
        idx = len(requests)
        requests.append((prompt, combined_image))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def chunk(delta, stop=None):
            data = {"choices": [{"index": 0, "delta": delta, "finish_reason": stop}]}
            self.wfile.write(b"data: " + json.dumps(data).encode() + b"\n\n")
            self.wfile.flush()

        try:
            if hold_next["value"] and idx == hold_at["idx"]:
                hold_next["value"] = False
                chunk({"content": "holding\n"})
                first_line.set()
                release.wait(20)
                chunk({}, "stop")
            else:
                chunk({"content": "ok\n"}, "stop")
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass


hold_at = {"idx": -1}

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
user32.OpenClipboard.argtypes = [wintypes.HWND]
user32.OpenClipboard.restype = wintypes.BOOL
user32.EmptyClipboard.restype = wintypes.BOOL
user32.CloseClipboard.restype = wintypes.BOOL
user32.SetClipboardData.argtypes = [wintypes.UINT, wintypes.HANDLE]
user32.SetClipboardData.restype = wintypes.HANDLE
kernel32.GlobalAlloc.argtypes = [wintypes.UINT, ctypes.c_size_t]
kernel32.GlobalAlloc.restype = wintypes.HANDLE
kernel32.GlobalLock.argtypes = [wintypes.HANDLE]
kernel32.GlobalLock.restype = ctypes.c_void_p
kernel32.GlobalUnlock.argtypes = [wintypes.HANDLE]


def set_clipboard_text(text: str) -> None:
    data = (text + "\0").encode("utf-16-le")
    for _ in range(20):
        if user32.OpenClipboard(None):
            break
        time.sleep(0.03)
    else:
        raise RuntimeError("clipboard busy")
    try:
        user32.EmptyClipboard()
        handle = kernel32.GlobalAlloc(0x0002, len(data))
        ptr = kernel32.GlobalLock(handle)
        ctypes.memmove(ptr, data, len(data))
        kernel32.GlobalUnlock(handle)
        if not user32.SetClipboardData(13, handle):
            raise RuntimeError("SetClipboardData failed")
    finally:
        user32.CloseClipboard()


def set_clipboard_image(png_path: Path) -> None:
    script = (
        "Add-Type -AssemblyName System.Windows.Forms; "
        "Add-Type -AssemblyName System.Drawing; "
        f"$img=[System.Drawing.Image]::FromFile('{png_path}'); "
        "[System.Windows.Forms.Clipboard]::SetImage($img)"
    )
    result = subprocess.run(
        ["powershell", "-NoProfile", "-STA", "-Command", script],
        capture_output=True,
        text=True,
        timeout=25,
    )
    if result.returncode != 0:
        raise RuntimeError(result.stderr.strip() or "SetImage failed")


def find_rows(rows):
    for i in range(len(rows) - 2, -1, -1):
        if "Thinking:" in rows[i] and any(
            word in rows[i]
            for word in ("Ready", "Running", "Waiting", "Thinking", "Interrupted", "Error")
        ):
            if rows[i + 1].startswith(">"):
                return i, i + 1
    return None


def wait_rows(console, proc, predicate, description, timeout=15):
    deadline = time.monotonic() + timeout
    rows = []
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"yak exited {proc.returncode} before {description}")
        rows = console.screen()
        if predicate(rows):
            return rows
        time.sleep(0.04)
    raise AssertionError((description, rows[-10:]))


def inject_process_key(console):
    count = wintypes.DWORD()
    for down in (1, 0):
        record = wt.Input()
        record.typ = 1
        record.event.key = wt.Key(down, 1, 0xE5, 0, "\0", 0)
        wt.kernel.WriteConsoleInputW(
            console.input, ctypes.byref(record), 1, ctypes.byref(count)
        )


def append_requests_until(predicate, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline and not predicate():
        time.sleep(0.05)
    return predicate()


def main(binary: str) -> int:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(
            prefix="yak-input-paste-", ignore_cleanup_errors=True
        ) as tmp:
            root = Path(tmp)
            user, work = root / "user", root / "work"
            user.mkdir()
            work.mkdir()
            png_path = root / "one.png"
            png_path.write_bytes(PNG_1X1)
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
                        "models": {"default": "mock/m"},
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
                # First task enters the post-task prompt path.
                console.write("first task\r")
                wait_rows(
                    console, proc,
                    lambda r: any("ok" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "first task completion",
                )
                time.sleep(0.15)

                # 1) Rapid Chinese typing: all chars visible immediately,
                #    caret on the input row at the right cell.
                text = "后续输入汉字测试"
                for ch in text:
                    console.write(ch)
                    time.sleep(0.025)
                time.sleep(0.05)  # well before the old 100 ms poll timeout
                rows = console.screen()
                foot = find_rows(rows)
                assert foot is not None and text in rows[foot[1]], rows
                info = console.info()
                assert info.cursor.y - info.window.top == foot[1], (info.cursor.y, foot)
                assert info.cursor.x == 2 + 2 * len(text), info.cursor.x
                console.write("\x03")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]]
                    and text not in r[find_rows(r)[1]],
                    "rapid CJK draft cleared",
                )

                # 2) IME process key during a running task must not freeze the
                #    watcher; after the response the REPL returns to Ready with
                #    no further key input.
                hold_next["value"] = True
                hold_at["idx"] = len(requests)
                release.clear()
                first_line.clear()
                console.write("hold task\r")
                assert first_line.wait(15), "hold task request never arrived"
                time.sleep(0.3)
                inject_process_key(console)
                time.sleep(0.2)
                release.set()
                deadline = time.monotonic() + 4
                rows = console.screen()
                ready = False
                while time.monotonic() < deadline:
                    rows = console.screen()
                    foot = find_rows(rows)
                    if foot is not None and "Ready" in rows[foot[0]]:
                        ready = True
                        break
                    time.sleep(0.05)
                assert ready, ("REPL stuck after IME process key during task", rows[-8:])

                # 3) Scroll the viewport up during a long running answer, then
                #    type a supplement: the live footer must come back into view
                #    and the supplement must be delivered.
                hold_next["value"] = True
                hold_at["idx"] = len(requests)
                release.clear()
                first_line.clear()
                console.write("scroll hold task\r")
                assert first_line.wait(15), "scroll hold request never arrived"
                time.sleep(0.2)
                info = console.info()
                height = info.window.bottom - info.window.top + 1
                top = max(0, info.window.top - 8)
                rect = wt.Rect(info.window.left, top, info.window.right, top + height - 1)
                wt.wincheck(
                    wt.kernel.SetConsoleWindowInfo(console.output, True, ctypes.byref(rect))
                )
                time.sleep(0.15)
                before = len(requests)
                console.write("滚动追加")
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "滚动追加" in r[find_rows(r)[1]],
                    "composer visible after typing while scrolled up",
                )
                console.write("\r")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "pending" in r[find_rows(r)[1]],
                    "scroll supplement queued",
                )
                release.set()
                assert append_requests_until(lambda: len(requests) > before)
                assert any("滚动追加" in p for p, _ in requests[before:]), requests[before:]
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "scroll supplement task done",
                )

                # 4) Long bracketed paste at idle -> file-backed atomic token.
                long_text = "".join(f"第{i}行粘贴的长文本内容 ABCDEF\n" for i in range(120))
                console.write("\x1b[200~" + long_text + "\x1b[201~")
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "文本附件：" in r[find_rows(r)[1]]
                    and "paste-" in r[find_rows(r)[1]]
                    and ".txt |" in r[find_rows(r)[1]],
                    "long bracketed paste token",
                )
                saved = list((user / "tmp").rglob("paste-*.txt"))
                assert len(saved) == 1, saved
                assert saved[0].read_text(encoding="utf-8") == long_text
                assert saved[0].parent.parent.name == "attachments", saved
                info_before = console.info()
                console.write("\x7f")
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "文本附件：" not in r[find_rows(r)[1]]
                    and r[find_rows(r)[1]].strip() == ">",
                    "paste token deleted whole by one backspace",
                )
                assert info_before is not None

                # 5) Raw-key bulk paste burst (legacy conhost paste) -> one
                #    text-file token, embedded CRs never submit partial tasks.
                before = len(requests)
                raw_text = "".join(f"raw paste line {i} 中文文本 ABCDEFGH\r" for i in range(60))
                console.write(raw_text)
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "文本附件：" in r[find_rows(r)[1]]
                    and "paste-" in r[find_rows(r)[1]],
                    "raw bulk paste token",
                )
                time.sleep(0.4)
                assert len(requests) == before, "raw paste CRs submitted"
                console.write("\x03")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]]
                    and r[find_rows(r)[1]].strip() == ">",
                    "raw paste draft cleared",
                )

                # 6) Clipboard Ctrl+V text at idle (skip if no clipboard) and
                #    during a running task, then image paste during a task.
                clipboard_ok = True
                try:
                    clipboard_text = "".join(
                        f"剪贴板长文本第{i}行 clipboard payload\n" for i in range(80)
                    )
                    set_clipboard_text(clipboard_text)
                except Exception as exc:
                    clipboard_ok = False
                    print(f"clipboard text setup skipped: {exc}", flush=True)
                if clipboard_ok:
                    console.write("\x16")
                    wait_rows(
                        console, proc,
                        lambda r: find_rows(r) is not None
                        and "文本附件：" in r[find_rows(r)[1]]
                        and ".txt |" in r[find_rows(r)[1]],
                        "idle clipboard text token",
                    )
                    before = len(requests)
                    console.write(" 请读取\r")
                    assert append_requests_until(lambda: len(requests) > before)
                    submitted = requests[before][0]
                    assert len(submitted) < 800, len(submitted)
                    assert "文本附件" in submitted and ".txt" in submitted
                    assert "read" in submitted
                    wait_rows(
                        console, proc,
                        lambda r: find_rows(r) is not None
                        and "Ready" in r[find_rows(r)[0]],
                        "clipboard paste task done",
                    )

                    # live composer Ctrl+V text during a running task
                    hold_next["value"] = True
                    hold_at["idx"] = len(requests)
                    release.clear()
                    first_line.clear()
                    console.write("live paste task\r")
                    assert first_line.wait(15)
                    time.sleep(0.25)
                    set_clipboard_text("任务进行中粘贴的长文本\n" * 100)
                    console.write("\x16")
                    wait_rows(
                        console, proc,
                        lambda r: find_rows(r) is not None
                        and "文本附件：" in r[find_rows(r)[1]],
                        "live composer clipboard token",
                    )
                    before = len(requests)
                    console.write("\r")
                    wait_rows(
                        console, proc,
                        lambda r: find_rows(r) is not None
                        and "pending" in r[find_rows(r)[1]],
                        "live clipboard supplement queued",
                    )
                    release.set()
                    assert append_requests_until(lambda: len(requests) > before)
                    assert any(
                        "文本附件" in p and len(p) < 800 for p, _ in requests[before:]
                    ), requests[before:]
                    wait_rows(
                        console, proc,
                        lambda r: find_rows(r) is not None
                        and "Ready" in r[find_rows(r)[0]],
                        "live clipboard task done",
                    )

                    # live composer clipboard image during a running task
                    try:
                        set_clipboard_image(png_path)
                    except Exception as exc:
                        print(f"clipboard image setup skipped: {exc}", flush=True)
                    else:
                        hold_next["value"] = True
                        hold_at["idx"] = len(requests)
                        release.clear()
                        first_line.clear()
                        console.write("live image task\r")
                        assert first_line.wait(15)
                        time.sleep(0.25)
                        console.write("\x16")
                        wait_rows(
                            console, proc,
                            lambda r: find_rows(r) is not None
                            and "图片：" in r[find_rows(r)[1]],
                            "live composer image token",
                        )
                        before = len(requests)
                        console.write("\r")
                        wait_rows(
                            console, proc,
                            lambda r: find_rows(r) is not None
                            and "pending" in r[find_rows(r)[1]],
                            "live image supplement queued",
                        )
                        release.set()
                        assert append_requests_until(lambda: len(requests) > before)
                        assert any(
                            image and len(p) < 500 for p, image in requests[before:]
                        ), requests[before:]
                        wait_rows(
                            console, proc,
                            lambda r: find_rows(r) is not None
                            and "Ready" in r[find_rows(r)[0]],
                            "live image task done",
                        )

                console.write("/exit\r")
                code = proc.wait(timeout=15)
                assert code == 0, f"yak exit code {code}"
                print("Native Windows input/paste regression passed", flush=True)
            finally:
                release.set()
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
