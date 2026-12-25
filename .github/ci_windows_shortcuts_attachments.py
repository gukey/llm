"""Native Windows regression for attachment lifecycle and Ctrl+C/Ctrl+U semantics.

Run: python .github/ci_windows_shortcuts_attachments.py target/release/yak.exe

Covers:
  * idle Ctrl+C/Ctrl+U clear the draft and mark unsent attachments discarded
    (kept for the 24h cleanup window, never deleted immediately);
  * Alt+V fallback pastes clipboard text/image (for terminal hosts that
    intercept Ctrl+V);
  * multiple attachment tokens separated clearly, whole-token Backspace /
    Left / Delete editing;
  * during a running task: Ctrl+U clears only the draft, preserving the task
    and already-submitted pending supplements (including attached supplements);
  * during a running task: Ctrl+C interrupts the task but preserves the draft
    and its unsent attachment tokens, which stay editable and sendable;
  * send failure keeps the attachment file as `failed`; the prompt remains
    usable for editing and retrying;
  * restart GC keeps 365-day-old attachments referenced by a live thread,
    removes a deleted thread's attachment after the 7-day window, and protects
    legacy/orphan files from older versions.
"""

from __future__ import annotations

import ctypes
import hashlib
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
    print("Native Windows shortcuts/attachments test skipped on this platform")
    sys.exit(0)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github"))
import ci_windows_live_terminal as wt  # noqa: E402

hold_started = threading.Event()
hold_release = threading.Event()
requests: list[str] = []
fail_once = {"done": False}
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
                self.wfile.write(b"data: " + json.dumps(data).encode() + b"\n\n")
                self.wfile.flush()

            write(chunk)
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        with lock:
            requests.append(all_user_text(body))
        # Summary requests (if any) just return promptly.
        for message in body.get("messages", []):
            if message.get("role") == "system" and "context summarization assistant" in content_text(
                message.get("content")
            ):
                def summary(chunk):
                    time.sleep(0.02)
                    chunk({"content": "SUMMARY shortcuts\n"}, "stop")

                self._sse(summary)
                return
        prompt = last_user_prompt(body)
        if "失败附件触发" in prompt and not fail_once["done"]:
            fail_once["done"] = True
            payload = b'{"error":{"message":"mock deterministic failure"}}'
            self.send_response(400)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if prompt.startswith("hold-task"):
            def hold(chunk):
                chunk({"content": "hold 第一段\n"})
                hold_started.set()
                hold_release.wait(25)
                chunk({"content": "hold 结束\n"}, "stop")

            self._sse(hold)
            return

        def write(chunk):
            tag = None
            for token in prompt.split():
                if token.startswith("ok-"):
                    tag = token + "-DONE"
            if tag is None:
                tag = f"REQ{len(requests)}-DONE"
            time.sleep(0.01)
            for i in range(8):
                chunk({"content": f"回答行 {i} ABCDEF\n"})
            chunk({"content": f"{tag}\n"}, "stop")

        self._sse(write)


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


_kinput = ctypes.WinDLL("kernel32", use_last_error=True).WriteConsoleInputW
_kinput.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
]
_kinput.restype = wintypes.BOOL


def write_text(console, text: str):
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
        _kinput(
            console.input,
            ctypes.cast(records, ctypes.c_void_p),
            len(units),
            ctypes.byref(count),
        )
    )
    assert count.value == len(units)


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


def set_clipboard_text(text: str):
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


def registry_path(user: Path) -> Path:
    return user / "tmp" / "attachments" / "registry.json"


def load_registry(user: Path) -> dict:
    return json.loads(registry_path(user).read_text(encoding="utf-8"))


def save_registry(user: Path, reg: dict):
    registry_path(user).write_text(json.dumps(reg, indent=2), encoding="utf-8")


def attachment_files(user: Path) -> list[Path]:
    root = user / "tmp" / "attachments"
    if not root.exists():
        return []
    return sorted(
        p
        for p in root.rglob("*")
        if p.is_file() and p.name.startswith(("paste-", "clipboard-"))
    )


def entry_for_path(reg: dict, user: Path, path: Path) -> dict:
    root = user / "tmp" / "attachments"
    key = path.relative_to(root).as_posix()
    return reg["entries"][key], key


def spawn(binary: str, user: Path, work: Path):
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
    console = wt.Console(proc)
    wait_rows(console, proc, lambda r: find_rows(r) is not None, "startup prompt")
    return proc, console


def one_shot(binary: str, user: Path, work: Path, prompt: str):
    env = {**os.environ, "YAK_USER_PATH": str(user), "TERM": "xterm-256color"}
    env.pop("NO_COLOR", None)
    res = subprocess.run(
        [binary, "--approval", "allow", prompt],
        cwd=work,
        env=env,
        capture_output=True,
        text=True,
        timeout=40,
    )
    assert res.returncode == 0, (res.returncode, res.stdout[-400:], res.stderr[-400:])
    return res


def main(binary: str) -> int:
    binary = str(Path(binary).resolve())
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(
            prefix="yak-shortcuts-", ignore_cleanup_errors=True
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
                        "models": {"default": "mock/m"},
                    }
                ),
                encoding="utf-8",
            )
            long_a = "".join(f"草稿附件A第{i}行 中文内容 ABCDEF\n" for i in range(120))
            long_b = "".join(f"草稿附件B第{i}行 中文内容 ABCDEF\n" for i in range(120))
            long_c = "".join(f"草稿附件C第{i}行 中文内容 ABCDEF\n" for i in range(120))
            long_d = "".join(f"草稿附件D第{i}行 中文内容 ABCDEF\n" for i in range(120))

            proc, console = spawn(binary, user, work)
            try:
                # 1) Idle Ctrl+U and Ctrl+C mark unsent attachments discarded
                #    (24h cleanup state), leaving the files on disk for now.
                set_clipboard_text(long_a)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "idle paste token A",
                )
                files_a = [p for p in attachment_files(user) if p not in []]
                reg = load_registry(user)
                entry_a, key_a = entry_for_path(reg, user, files_a[-1])
                assert entry_a["state"] == "draft"
                assert entry_a["sha256"] == hashlib.sha256(long_a.encode()).hexdigest()
                write_text(console, "\x15")  # Ctrl+U clears whole draft
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and r[find_rows(r)[1]].strip() == ">",
                    "idle ctrl+u cleared draft",
                )
                reg = load_registry(user)
                assert reg["entries"][key_a]["state"] == "discarded"
                assert files_a[-1].exists(), "discard must not delete the file immediately"

                set_clipboard_text(long_b)
                write_text(console, "\x16")
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "idle paste token B",
                )
                file_b = sorted(
                    [p for p in attachment_files(user) if p != files_a[-1]],
                    key=lambda p: p.stat().st_mtime_ns,
                )[-1]
                reg = load_registry(user)
                entry_b, key_b = entry_for_path(reg, user, file_b)
                assert entry_b["state"] == "draft"
                write_text(console, "\x03")  # idle Ctrl+C cancels the input
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and r[find_rows(r)[1]].strip() == ">",
                    "idle ctrl+c cleared draft",
                )
                reg = load_registry(user)
                assert reg["entries"][key_b]["state"] == "discarded"
                assert file_b.exists()

                # Prompt still accepts normal input after idle cancel.
                write_text(console, "ok-idle-after-cancel\r")
                wait_rows(
                    console, proc,
                    lambda r: any("ok-idle-after-cancel-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "task after idle cancel",
                )

                # 2) Alt+V fallback pastes clipboard text just like Ctrl+V.
                set_clipboard_text(long_c)
                console.write("\x1bv")  # ESC + v = Alt+V
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "alt+v fallback token",
                )
                write_text(console, "\x15")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and r[find_rows(r)[1]].strip() == ">",
                    "alt+v token cleared",
                )

                # 3) Multiple attachments are separated and delete whole.
                set_clipboard_text(long_a)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and r[find_rows(r)[1]].count("文本附件：") == 1,
                    "first of two tokens",
                )
                set_clipboard_text(long_b)
                write_text(console, "\x16")
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and r[find_rows(r)[1]].count("文本附件：") == 2,
                    "two separated tokens",
                )
                foot = find_rows(rows)
                assert "] [" in rows[foot[1]], rows[foot[1]]
                write_text(console, "\x7f")  # backspace deletes second token whole
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and r[find_rows(r)[1]].count("文本附件：") == 1,
                    "backspace whole token",
                )
                foot = find_rows(rows)
                info = console.info()
                assert info.cursor.y - info.window.top == foot[1], "caret stays on input row"
                write_text(console, "\x01")  # Ctrl+A: start of line
                write_text(console, "\x1b[3~")  # Delete: remove whole remaining token
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and r[find_rows(r)[1]].strip() == ">",
                    "delete whole remaining token",
                )
                foot = find_rows(rows)
                info = console.info()
                assert info.cursor.y - info.window.top == foot[1]
                assert info.cursor.x == 2, f"caret after token delete: {info.cursor.x}"

                # 4) During a running task: Ctrl+U clears only the draft and
                #    keeps pending supplements; Ctrl+C keeps the draft.
                hold_started.clear()
                hold_release.clear()
                write_text(console, "hold-task-u ok-hold-u\r")
                assert hold_started.wait(15), "hold-task-u did not start"
                time.sleep(0.15)
                set_clipboard_text(long_a)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "pending supplement token",
                )
                file_pending = sorted(
                    attachment_files(user), key=lambda p: p.stat().st_mtime_ns
                )[-1]
                write_text(console, " 已提交附件补充\r")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "pending" in r[find_rows(r)[1]],
                    "attached supplement queued",
                )
                # Now type an unsent draft with a new attachment pasted via the
                # Alt+V fallback in the live composer, then Ctrl+U.
                write_text(console, "草稿不应发送")
                console.write("\x1bv")  # live Alt+V fallback
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "草稿不应发送" in r[find_rows(r)[1]]
                    and r[find_rows(r)[1]].count("文本附件：") == 1,
                    "draft token during task",
                )
                file_draft = sorted(
                    attachment_files(user), key=lambda p: p.stat().st_mtime_ns
                )[-1]
                assert file_draft != file_pending
                write_text(console, "\x15")  # Ctrl+U while task runs
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "草稿不应发送" not in r[find_rows(r)[1]]
                    and "文本附件：" not in r[find_rows(r)[1]]
                    and "pending" in r[find_rows(r)[1]],
                    "ctrl+u cleared draft, kept pending",
                )
                reg = load_registry(user)
                assert reg["entries"][entry_for_path(reg, user, file_draft)[1]]["state"] == "discarded"
                assert file_draft.exists()
                hold_release.set()
                deadline = time.monotonic() + 20
                got_supplement = False
                while time.monotonic() < deadline:
                    rows = console.screen()
                    foot = find_rows(rows)
                    with lock:
                        recent = requests[-3:]
                    if any("已提交附件补充" in text and "文本附件" in text for text in recent):
                        got_supplement = True
                    if got_supplement and foot is not None and "Ready" in rows[foot[0]]:
                        break
                    time.sleep(0.05)
                assert got_supplement, ("pending attachment supplement lost", requests[-3:])
                with lock:
                    assert not any("草稿不应发送" in text for text in requests[-3:])
                assert file_pending.exists()
                reg = load_registry(user)
                assert reg["entries"][entry_for_path(reg, user, file_pending)[1]]["state"] in (
                    "sent",
                    "sending",
                    "failed",
                )

                # Ctrl+C while running: interrupts task but preserves the draft
                # and its attachment token; draft stays editable and sendable.
                hold_started.clear()
                hold_release.clear()
                write_text(console, "hold-task-c\r")
                assert hold_started.wait(15), "hold-task-c did not start"
                time.sleep(0.15)
                write_text(console, "保留草稿中文")
                set_clipboard_text(long_d)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "保留草稿中文" in r[find_rows(r)[1]]
                    and "文本附件：" in r[find_rows(r)[1]],
                    "draft before ctrl+c",
                )
                file_draft_c = sorted(
                    attachment_files(user), key=lambda p: p.stat().st_mtime_ns
                )[-1]
                write_text(console, "\x03")
                wait_rows(
                    console, proc,
                    lambda r: any(x.strip() == "interrupted" for x in r)
                    and find_rows(r) is not None,
                    "ctrl+c interrupted task",
                )
                time.sleep(0.25)
                rows = console.screen()
                foot = find_rows(rows)
                assert foot is not None
                assert "保留草稿中文" in rows[foot[1]], rows[-6:]
                assert "文本附件：" in rows[foot[1]], rows[-6:]
                assert file_draft_c.exists(), "Ctrl+C must not delete attachment files"
                before = len(requests)
                write_text(console, " 续写发送 ok-resume-draft\r")
                wait_rows(
                    console, proc,
                    lambda r: any("ok-resume-draft-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "preserved draft sent after interrupt",
                )
                with lock:
                    resumed = requests[before:]
                assert any("保留草稿中文" in t and "文本附件" in t for t in resumed), resumed
                assert any("续写发送" in t for t in resumed), resumed

                # 5) Send failure keeps the file as `failed`; editing/retry works.
                set_clipboard_text(long_b)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "failure paste token",
                )
                file_failed = sorted(
                    attachment_files(user), key=lambda p: p.stat().st_mtime_ns
                )[-1]
                write_text(console, " 失败附件触发\r")
                wait_rows(
                    console, proc,
                    lambda r: any("mock deterministic failure" in x for x in r)
                    and find_rows(r) is not None
                    and "Error" in r[find_rows(r)[0]],
                    "failure surfaced",
                )
                reg = load_registry(user)
                assert reg["entries"][entry_for_path(reg, user, file_failed)[1]]["state"] == "failed"
                assert file_failed.exists()
                write_text(console, " 失败后继续编辑 ok-after-fail\r")
                wait_rows(
                    console, proc,
                    lambda r: any("ok-after-fail-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "edit after failure",
                )
                set_clipboard_text(long_c)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "retry paste token",
                )
                write_text(console, " 重试 ok-retry\r")
                wait_rows(
                    console, proc,
                    lambda r: any("ok-retry-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "retry success",
                )

                # 6) Second conversation for deleted-session lifecycle.
                write_text(console, "/clear\r")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "Ready" in r[find_rows(r)[0]],
                    "after /clear",
                )
                set_clipboard_text(long_a)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "second thread token",
                )
                file_deleted_session = sorted(
                    attachment_files(user), key=lambda p: p.stat().st_mtime_ns
                )[-1]
                write_text(console, " 第二会话 ok-second\r")
                wait_rows(
                    console, proc,
                    lambda r: any("ok-second-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "second thread sent",
                )
                write_text(console, "/exit\r")
                assert proc.wait(timeout=15) == 0
            finally:
                hold_release.set()
                if proc.poll() is None:
                    proc.kill()
                if console:
                    try:
                        console.close()
                    except Exception:
                        pass

            # 7) Restart GC lifecycle checks.
            threads = sorted((user / "threads").glob("*.jsonl"), key=lambda p: p.stat().st_mtime)
            assert len(threads) >= 2, threads
            first_thread, second_thread = threads[0], threads[-1]
            reg = load_registry(user)
            # Pick sent attachment of first thread and the second thread file.
            sent_keys = [
                key
                for key, entry in reg["entries"].items()
                if entry["state"] == "sent" and first_thread.stem in entry.get("threads", [])
            ]
            assert sent_keys, "no sent attachment recorded for first thread"
            sent_path = user / "tmp" / "attachments" / sent_keys[0]
            # Backdate the valid session's attachment registry timestamps and
            # file mtime by 365 days: it must still survive startup GC.
            old = time.time() - 365 * 24 * 3600
            os.utime(sent_path, (old, old))
            for key in sent_keys:
                reg["entries"][key]["created_ms"] = int(old * 1000)
                reg["entries"][key]["updated_ms"] = int(old * 1000)
            # Simulate an old-version legacy orphan file with no registry entry.
            legacy_dir = user / "tmp" / "attachments" / "session-old"
            legacy_dir.mkdir(parents=True, exist_ok=True)
            legacy = legacy_dir / "paste-00000000000000000000000001.txt"
            legacy.write_text("legacy old attachment", encoding="utf-8")
            os.utime(legacy, (old, old))
            save_registry(user, reg)
            # First restarted process runs GC: referenced attachment stays,
            # legacy file is protected; second thread's attachment still sent.
            one_shot(binary, user, work, "ok-gc-1")
            assert sent_path.exists(), "365-day valid session attachment was deleted"
            assert legacy.exists(), "legacy attachment without registry was deleted"
            reg = load_registry(user)
            assert reg["entries"][sent_keys[0]]["state"] == "sent"
            assert reg["entries"][legacy.relative_to(user / "tmp" / "attachments").as_posix()][
                "state"
            ] == "legacy"

            # Delete the second thread: its sent attachment enters the 7-day
            # deleted-session window (first GC records orphan_since, then an
            # 8-day-old observation deletes it).
            second_sent = [
                key
                for key, entry in reg["entries"].items()
                if entry["state"] == "sent" and second_thread.stem in entry.get("threads", [])
            ]
            assert second_sent, "no sent attachment for second thread"
            second_path = user / "tmp" / "attachments" / second_sent[0]
            second_thread.unlink()
            one_shot(binary, user, work, "ok-gc-2")
            assert second_path.exists(), "deleted session attachment removed before 7d wait"
            reg = load_registry(user)
            assert reg["entries"][second_sent[0]].get("orphan_since_ms") is not None
            reg["entries"][second_sent[0]]["orphan_since_ms"] = int(
                (time.time() - 8 * 24 * 3600) * 1000
            )
            save_registry(user, reg)
            one_shot(binary, user, work, "ok-gc-3")
            assert not second_path.exists(), "deleted session attachment not cleaned after 7d"
            assert sent_path.exists()
            assert legacy.exists(), "legacy protected attachment deleted on later sweep"
            print("Native Windows shortcuts/attachments regression passed", flush=True)
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    raise SystemExit(main(str(Path(sys.argv[1]).resolve())))
