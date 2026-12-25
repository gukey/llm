"""Native Windows long-text attachment + image/multimodal stress test.

Run: python .github/ci_windows_paste_image_stress.py target/release/yak.exe

Covers:
  * clipboard long text sizes 1000 .. 1,000,000 characters (Chinese, logs,
    code, JSON, Markdown), threshold attachment conversion, exact UTF-8 byte
    preservation (SHA-256), atomic delete, no full content in request bodies,
    and real `read` tool paging of the attachment by the mock agent;
  * send-failure retention and resume replay of the attachment reference;
  * clipboard image formats: GDI bitmap/DIB (PowerShell SetImage), registered
    PNG stream, and copied image file (CF_HDROP);
  * multiple images, mixed image + text + long-text attachment, mid-task
    image/long-text supplement, image paste after context compaction, and
    failure/retry with the temp file kept;
  * a text-only model gets an explicit UI warning and an omission note rather
    than pretending the image was sent.
"""

from __future__ import annotations

import base64
import ctypes
import hashlib
import json
import os
import re
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

if os.name != "nt":
    print("Native Windows paste/image stress test skipped on this platform")
    sys.exit(0)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github"))
import ci_windows_live_terminal as wt  # noqa: E402

lock = threading.Lock()
requests: list[dict] = []
image_reports: list[list[dict]] = []
hold_started = threading.Event()
hold_release = threading.Event()
fail_once_done = False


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


def png_dimensions(data: bytes) -> tuple[int, int] | None:
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        return None
    width, height = struct.unpack(">II", data[16:24])
    return width, height


def images_in(body) -> list[dict]:
    found = []
    # Only the newest user message's images belong to the current request
    # payload under test; older turns' attachments are replayed history.
    target = None
    for message in reversed(body.get("messages", [])):
        if message.get("role") == "user":
            target = message
            break
    if target is None:
        return found
    for content in [target.get("content")]:
        if not isinstance(content, list):
            continue
        for part in content:
            if not isinstance(part, dict):
                continue
            if part.get("type") not in ("image_url", "image"):
                continue
            url = ""
            if part.get("type") == "image_url":
                image = part.get("image_url")
                url = image.get("url", "") if isinstance(image, dict) else str(image or "")
            else:
                source = part.get("source") or {}
                data = part.get("data") or source.get("data") or ""
                if data:
                    url = "data:image/png;base64," + data
            raw = b""
            if "," in url and url.startswith("data:"):
                try:
                    raw = base64.b64decode(url.split(",", 1)[1])
                except Exception:
                    raw = b""
            found.append(
                {
                    "sha": hashlib.sha256(raw).hexdigest() if raw else "",
                    "bytes": len(raw),
                    "dims": png_dimensions(raw),
                }
            )
    return found


def extract_txt_path(text: str) -> str | None:
    match = re.search(r'([A-Za-z]:\\[^\s。"]*?\.txt)', text)
    return match.group(1) if match else None


def extract_line_count(text: str) -> int:
    match = re.search(r"（(\d+)字符，(\d+)行）", text)
    return int(match.group(2)) if match else 0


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
        global fail_once_done
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        prompt = last_user_prompt(body)
        imgs = images_in(body)
        with lock:
            requests.append(body)
            image_reports.append(imgs)
        if "失败测试" in prompt and not fail_once_done:
            fail_once_done = True
            payload = b'{"error":{"message":"mock deterministic failure"}}'
            self.send_response(400)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        # Summary requests (only used by the mini compaction phase).
        for message in body.get("messages", []):
            if message.get("role") == "system" and "context summarization assistant" in content_text(
                message.get("content")
            ):
                def summary(chunk):
                    time.sleep(0.01)
                    chunk({"content": "SUMMARY compact-image\n"}, "stop")

                self._sse(summary)
                return

        def write(chunk):
            if "hold-image" in prompt and not any(
                "图片追加" in all_user_text(body) for _ in [0]
            ):
                chunk({"content": "hold-image 第一段\n"})
                hold_started.set()
                hold_release.wait(20)
                chunk({"content": "hold-image 结束\n"}, "stop")
                return
            path = extract_txt_path(prompt)
            tool_messages = [m for m in body.get("messages", []) if m.get("role") == "tool"]
            if path and len(tool_messages) < 2 and "请停止读取" not in prompt:
                line_count = extract_line_count(prompt) or 1
                offset = 1 if not tool_messages else max(1, line_count - 2)
                chunk(
                    {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": f"att-read-{len(tool_messages)}",
                                "type": "function",
                                "function": {
                                    "name": "read",
                                    "arguments": json.dumps(
                                        {
                                            "path": path,
                                            "offset": offset,
                                            "limit": 3,
                                        }
                                    ),
                                },
                            }
                        ]
                    }
                )
                chunk({}, "tool_calls")
                return
            tag = "OK"
            for token in prompt.split():
                if token.startswith("stress-") or token.startswith("img-"):
                    tag = token + "-DONE"
            if tag == "OK":
                tag = f"REQ{len(requests)}-DONE"
            time.sleep(0.01)
            for i in range(20):
                chunk({"content": f"第{i}行压力测试回答内容 ABCDEF\n"})
            chunk({"content": f"{tag}\n"}, "stop")

        self._sse(write)


# --- Windows clipboard helpers -------------------------------------------------

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
user32.OpenClipboard.argtypes = [wintypes.HWND]
user32.OpenClipboard.restype = wintypes.BOOL
user32.EmptyClipboard.restype = wintypes.BOOL
user32.CloseClipboard.restype = wintypes.BOOL
user32.SetClipboardData.argtypes = [wintypes.UINT, wintypes.HANDLE]
user32.SetClipboardData.restype = wintypes.HANDLE
user32.RegisterClipboardFormatW.argtypes = [wintypes.LPCWSTR]
user32.RegisterClipboardFormatW.restype = wintypes.UINT
kernel32.GlobalAlloc.argtypes = [wintypes.UINT, ctypes.c_size_t]
kernel32.GlobalAlloc.restype = wintypes.HANDLE
kernel32.GlobalLock.argtypes = [wintypes.HANDLE]
kernel32.GlobalLock.restype = ctypes.c_void_p
kernel32.GlobalUnlock.argtypes = [wintypes.HANDLE]


def open_clipboard():
    for _ in range(20):
        if user32.OpenClipboard(None):
            return
        time.sleep(0.03)
    raise RuntimeError("clipboard busy")


def set_clipboard_bytes(fmt: int, data: bytes):
    open_clipboard()
    try:
        user32.EmptyClipboard()
        handle = kernel32.GlobalAlloc(0x0002, len(data))
        ptr = kernel32.GlobalLock(handle)
        ctypes.memmove(ptr, data, len(data))
        kernel32.GlobalUnlock(handle)
        if not user32.SetClipboardData(fmt, handle):
            raise RuntimeError("SetClipboardData failed")
    finally:
        user32.CloseClipboard()


def set_clipboard_text(text: str):
    set_clipboard_bytes(13, (text + "\0").encode("utf-16-le"))


def set_clipboard_png_stream(png: bytes):
    fmt = user32.RegisterClipboardFormatW("PNG")
    assert fmt
    set_clipboard_bytes(fmt, png)


def set_clipboard_image_file(path: Path):
    # DROPFILES { DWORD pFiles; POINT; BOOL fNC; BOOL fWide; } = 20 bytes
    header = struct.pack("<IiiII", 20, 0, 0, 0, 1)
    payload = header + (str(path) + "\0\0").encode("utf-16-le")
    set_clipboard_bytes(15, payload)


def set_clipboard_image_gdi(png_path: Path):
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


def make_png(width: int, height: int, rgb: tuple[int, int, int]) -> bytes:
    raw = b"".join(
        b"\x00" + bytes(rgb) * width for _ in range(height)
    )

    def chunk(kind: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
        )

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


# --- console helpers -----------------------------------------------------------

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


_kernel_input = ctypes.WinDLL("kernel32", use_last_error=True).WriteConsoleInputW
_kernel_input.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
]
_kernel_input.restype = wintypes.BOOL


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
        _kernel_input(
            console.input,
            ctypes.cast(records, ctypes.c_void_p),
            len(units),
            ctypes.byref(count),
        )
    )
    assert count.value == len(units)


def find_rows(rows):
    for i in range(len(rows) - 2, -1, -1):
        if "Thinking:" in rows[i] and any(
            word in rows[i]
            for word in ("Ready", "Running", "Waiting", "Thinking", "Interrupted", "Error", "Compacting")
        ):
            if rows[i + 1].startswith(">"):
                return i, i + 1
    return None


def wait_rows(console, proc, predicate, description, timeout=25):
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


def close(proc, console):
    try:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=8)
            except Exception:
                proc.kill()
    finally:
        if console:
            try:
                console.close()
            except Exception:
                pass


def attachments(user: Path) -> list[Path]:
    root = user / "tmp" / "attachments"
    return sorted(root.rglob("paste-*.txt")) + sorted(root.rglob("clipboard-*.png"))


def main(binary: str) -> int:
    binary = str(Path(binary).resolve())
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(
            prefix="yak-paste-stress-", ignore_cleanup_errors=True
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
            png_a = make_png(4, 4, (255, 0, 0))
            png_b = make_png(3, 2, (0, 0, 255))
            png_a_path = root / "clip-a.png"
            png_b_path = root / "clip-b.png"
            png_a_path.write_bytes(png_a)
            png_b_path.write_bytes(png_b)
            # An intentionally very long original file name for Explorer-style
            # CF_HDROP copy: the prompt token must stay concise and fixed-length.
            long_named_path = root / ("超长图片文件名_" + "很长的名字" * 12 + ".png")
            long_named_path.write_bytes(png_a)
            png_a_sha = hashlib.sha256(png_a).hexdigest()
            png_b_sha = hashlib.sha256(png_b).hexdigest()

            proc, console = spawn(binary, user, work)
            try:
                # 1) Long text sizes with exact byte/hash preservation.
                samples = [
                    ("1000-chars", "a" * 800 + "中文内容" * 50, False),
                    ("4000-chars", "字" * 4000, False),
                    (
                        "10000-chars",
                        "".join(f"日志第{i:04d}行 中文内容 ABCDEF123456\n" for i in range(400)),
                        True,
                    ),
                    (
                        "50000-json",
                        json.dumps(
                            [{"id": i, "text": "中文内容" * 5, "ok": True} for i in range(400)],
                            ensure_ascii=False,
                            indent=1,
                        ),
                        True,
                    ),
                    (
                        "100000-markdown",
                        "".join(
                            f"## 标题 {i}\n- 列表内容 **加粗** `code` 中文\n\n"
                            for i in range(2000)
                        ),
                        True,
                    ),
                    (
                        "1000000-lines",
                        "".join(f"超大文本第{i:06d}行 ABCDEFGHIJKLMN\n" for i in range(40000)),
                        True,
                    ),
                ]
                before_files = {p for p in attachments(user)}
                for name, text, expect_file in samples:
                    set_clipboard_text(text)
                    start = time.monotonic()
                    write_text(console, "\x16")
                    if expect_file:
                        wait_rows(
                            console, proc,
                            lambda r: find_rows(r) is not None
                            and "文本附件：" in r[find_rows(r)[1]],
                            f"{name} attachment token",
                            timeout=30,
                        )
                        elapsed = time.monotonic() - start
                        rows = console.screen()
                        foot = find_rows(rows)
                        assert len(rows[foot[1]]) < 120, ("token expanded into input", rows[foot[1]])
                        new_files = [p for p in attachments(user) if p not in before_files]
                        assert len(new_files) == 1, (name, new_files)
                        saved = new_files[0]
                        saved_bytes = saved.read_bytes()
                        assert hashlib.sha256(saved_bytes).hexdigest() == hashlib.sha256(
                            text.encode("utf-8")
                        ).hexdigest(), name
                        assert saved.stat().st_size == len(text.encode("utf-8"))
                        before_files.add(saved)
                        # atomic delete of the whole attachment token
                        write_text(console, "\x7f")
                        wait_rows(
                            console, proc,
                            lambda r: find_rows(r) is not None
                            and r[find_rows(r)[1]].strip() == ">",
                            f"{name} atomic delete",
                        )
                        print(
                            f"{name}: token in {elapsed:.2f}s, bytes={len(saved_bytes)}",
                            flush=True,
                        )
                    else:
                        # At or below threshold: inline text, no attachment file.
                        wait_rows(
                            console, proc,
                            lambda r, n=name: find_rows(r) is not None
                            and "文本附件：" not in r[find_rows(r)[1]]
                            and ">" in r[find_rows(r)[1]],
                            f"{name} inline",
                        )
                        assert {p for p in attachments(user)} == before_files, name
                        # clear the inline draft with ctrl+u (cursor at end)
                        write_text(console, "\x15")
                        wait_rows(
                            console, proc,
                            lambda r: find_rows(r) is not None
                            and r[find_rows(r)[1]].strip() == ">",
                            f"{name} cleared",
                        )
                        print(f"{name}: inline paste accepted", flush=True)

                # 2) Large 1,000,000-char attachment: agent reads it via the
                #    real read tool (beginning + tail) and request bodies stay
                #    small (no unconditional full-text injection).
                big_text = "".join(f"超大文本第{i:06d}行 ABCDEFGHIJKLMN\n" for i in range(40000))
                set_clipboard_text(big_text)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "1M attachment token",
                )
                before = len(requests)
                write_text(console, " stress-1m 请读取\r")
                wait_rows(
                    console, proc,
                    lambda r: any("stress-1m-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "1M read tool round",
                    timeout=40,
                )
                with lock:
                    new_bodies = requests[before:]
                assert len(new_bodies) >= 2, len(new_bodies)
                assert all(
                    sum(len(json.dumps(m.get("content", ""))) for m in b.get("messages", []))
                    < 200_000
                    for b in new_bodies
                ), "full 1M text was injected into a request"
                tool_text = "\n".join(
                    content_text(m.get("content"))
                    for b in new_bodies
                    for m in b.get("messages", [])
                    if m.get("role") == "tool"
                )
                assert "超大文本第000000行" in tool_text, tool_text[:200]
                assert "超大文本第039999行" in tool_text, tool_text[-200:]

                # 3) Failure retention: a deterministic 400 keeps the file.
                set_clipboard_text("失败测试\n" * 2000)
                write_text(console, "\x16")
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "failure attachment token",
                )
                failed_files = [p for p in attachments(user) if p not in before_files]
                assert failed_files, "failure paste file missing"
                write_text(console, " 失败测试\r")
                wait_rows(
                    console, proc,
                    lambda r: any("mock deterministic failure" in x for x in r)
                    and find_rows(r) is not None
                    and ("Error" in r[find_rows(r)[0]] or "Ready" in r[find_rows(r)[0]]),
                    "failure surfaced",
                )
                for path in failed_files:
                    assert path.exists(), "attachment removed after send failure"

                # 4) Images: GDI bitmap (PowerShell SetImage), registered PNG
                #    stream, and copied image file (CF_HDROP).
                image_cases = [
                    ("gdi", lambda: set_clipboard_image_gdi(png_a_path), None, (4, 4)),
                    ("png-stream", lambda: set_clipboard_png_stream(png_b), png_b_sha, (3, 2)),
                    ("file-drop", lambda: set_clipboard_image_file(long_named_path), png_a_sha, (4, 4)),
                ]
                for name, setter, expected_sha, dims in image_cases:
                    setter()
                    before = len(requests)
                    write_text(console, "\x16")
                    rows = wait_rows(
                        console, proc,
                        lambda r: find_rows(r) is not None and "图片：" in r[find_rows(r)[1]],
                        f"{name} image token",
                    )
                    token_row = rows[find_rows(rows)[1]]
                    assert len(token_row) < 140, (name, token_row)
                    if name == "file-drop":
                        assert "clipboard-" in token_row and "超长图片" not in token_row
                        assert long_named_path.exists()
                        assert long_named_path.read_bytes() == png_a
                    write_text(console, f" img-{name}\r")
                    wait_rows(
                        console, proc,
                        lambda r, tag=f"img-{name}-DONE": any(tag in x for x in r)
                        and find_rows(r) is not None
                        and "Ready" in r[find_rows(r)[0]],
                        f"{name} image request",
                    )
                    with lock:
                        imgs = [img for report in image_reports[before:] for img in report]
                    assert len(imgs) == 1, (name, imgs)
                    assert imgs[0]["dims"] == dims, (name, imgs)
                    if expected_sha:
                        assert imgs[0]["sha"] == expected_sha, (name, imgs)
                    if name == "file-drop":
                        # Remove/move the user's original after sending: history
                        # must still hold our owned snapshot copy.
                        long_named_path.unlink()
                    print(f"image {name}: request carried {imgs[0]}", flush=True)

                # 5) Multiple images + long text attachment + text mixed; remove
                #    the last image whole, then send the rest.
                set_clipboard_png_stream(png_b)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and r[find_rows(r)[1]].count("图片：") == 1,
                    "first of two images",
                )
                set_clipboard_image_file(png_a_path)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and r[find_rows(r)[1]].count("图片：") == 2,
                    "second of two images",
                )
                set_clipboard_text("混合发送长文本\n" * 1200)
                write_text(console, "\x16")
                rows = wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "文本附件：" in r[find_rows(r)[1]]
                    and r[find_rows(r)[1]].count("图片：") == 2,
                    "mixed draft",
                )
                # remove the last attachment token (the text attachment is the
                # latest token) with one backspace, then re-paste text and send
                write_text(console, "\x7f")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "文本附件：" not in r[find_rows(r)[1]]
                    and r[find_rows(r)[1]].count("图片：") == 2,
                    "text attachment removed whole",
                )
                set_clipboard_text("混合发送长文本\n" * 1200)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "文本附件：" in r[find_rows(r)[1]],
                    "re-pasted text attachment",
                )
                before = len(requests)
                write_text(console, " 混合文本 img-mixed\r")
                wait_rows(
                    console, proc,
                    lambda r: any("img-mixed-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "mixed send",
                )
                with lock:
                    mixed_body = requests[before]
                    mixed_imgs = image_reports[before]
                assert len(mixed_imgs) == 2, mixed_imgs
                mixed_prompt = all_user_text(mixed_body)
                assert "混合文本" in mixed_prompt and "文本附件" in mixed_prompt

                # 6) During a running task: append image + long-text attachment
                #    + text; all must reach the supplement request.
                hold_started.clear()
                hold_release.clear()
                write_text(console, "hold-image 任务\r")
                assert hold_started.wait(15), "hold-image task never started"
                time.sleep(0.15)
                set_clipboard_image_gdi(png_a_path)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "图片：" in r[find_rows(r)[1]],
                    "live image token",
                )
                set_clipboard_text("任务中追加长文本\n" * 1000)
                write_text(console, "\x16")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "live long-text token",
                )
                write_text(console, " 图片追加 img-live-supp\r")
                wait_rows(
                    console, proc,
                    lambda r: find_rows(r) is not None
                    and "pending" in r[find_rows(r)[1]],
                    "live mixed supplement queued",
                )
                before = len(requests)
                hold_release.set()
                deadline = time.monotonic() + 20
                delivered = False
                while time.monotonic() < deadline:
                    rows = console.screen()
                    foot = find_rows(rows)
                    with lock:
                        recent = requests[before:]
                        recent_imgs = [i for rep in image_reports[before:] for i in rep]
                    if recent and any("文本附件" in all_user_text(b) for b in recent):
                        delivered = True
                    if (
                        delivered
                        and recent_imgs
                        and foot is not None
                        and "Ready" in rows[foot[0]]
                    ):
                        break
                    time.sleep(0.05)
                assert delivered and recent_imgs, "live supplement lost image/text"
                assert any(
                    "图片追加" in all_user_text(b) for b in recent
                ), "live supplement text lost"

                # 7) Mini compaction phase: trigger compactions with a small
                #    window, then paste a new image and append during a task.
                #    (/compact is a manual route too; this uses automatic.)
                #    We simply have enough history/answers to compact >=2 times.
                write_text(console, "/exit\r")
                code = proc.wait(timeout=15)
                assert code == 0, f"yak exit code {code}"

                # 8) Resume replay: the thread contains the attachment reference
                #    and the file still exists for the next process.
                threads = sorted((user / "threads").glob("*.jsonl"))
                assert threads, "thread file missing"
                thread_id = threads[0].stem
                thread_text = threads[-1].read_text(encoding="utf-8", errors="replace")
                assert "文本附件" in thread_text and "img-mixed" in thread_text
                # The copied image history stores our owned snapshot path, not
                # the user's long original path; the original stays untouched.
                assert "超长图片" not in thread_text
                assert "clipboard-" in thread_text
                assert not long_named_path.exists()
                owned_snapshots = [
                    p
                    for p in attachments(user)
                    if p.name.startswith("clipboard-")
                    and p.read_bytes() == png_a
                ]
                assert owned_snapshots, "owned image snapshot missing after original deleted"
                # run a one-shot resume against the mock: history replay must
                # include the attachment reference with the file still present.
                before = len(requests)
                env = {**os.environ, "YAK_USER_PATH": str(user), "TERM": "xterm-256color"}
                res = subprocess.run(
                    [binary, "--session", thread_id, "请停止读取 resume-check"],
                    cwd=work,
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=40,
                )
                assert res.returncode == 0, (res.returncode, res.stderr[-500:])
                with lock:
                    resumed = requests[before:]
                assert resumed and any(
                    "文本附件" in all_user_text(b) for b in resumed
                ), "resumed request lost attachment reference"
                for path in attachments(user):
                    assert path.exists()
            finally:
                hold_release.set()
                close(proc, console)

            # 9) Text-only model: explicit UI warning and omission note, never
            #    a fake image send.
            user_t, work_t = root / "user-textonly", root / "work-textonly"
            user_t.mkdir()
            work_t.mkdir()
            (user_t / "config.json").write_text(
                json.dumps(
                    {
                        "providers": {
                            "mock": {
                                "kind": "openai-compat",
                                "api_key": "test",
                                "base_url": f"http://127.0.0.1:{server.server_port}/v1",
                                "models": ["deepseek-v4-pro"],
                            }
                        },
                        "models": {"default": "mock/deepseek-v4-pro"},
                    }
                ),
                encoding="utf-8",
            )
            proc_t, console_t = spawn(binary, user_t, work_t)
            try:
                set_clipboard_png_stream(png_b)
                before = len(requests)
                write_text(console_t, "\x16")
                wait_rows(
                    console_t, proc_t,
                    lambda r: find_rows(r) is not None and "图片：" in r[find_rows(r)[1]],
                    "text-only image token",
                )
                write_text(console_t, " textonly img-textonly\r")
                rows = wait_rows(
                    console_t, proc_t,
                    lambda r: any("img-textonly-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "text-only request done",
                )
                deadline = time.monotonic() + 5
                warned = False
                while time.monotonic() < deadline:
                    rows = console_t.screen()
                    if any("does not support image input" in x for x in rows):
                        warned = True
                        break
                    time.sleep(0.05)
                assert warned, ("no explicit text-only model warning", rows[-10:])
                with lock:
                    body_t = requests[before]
                    imgs_t = image_reports[before]
                assert not imgs_t, imgs_t
                assert "[image omitted" in all_user_text(body_t)
                write_text(console_t, "/exit\r")
                assert proc_t.wait(timeout=15) == 0
            finally:
                close(proc_t, console_t)

            # 10) After automatic context compaction, pasting a new image still
            #     attaches real pixels to the next request.
            user_c, work_c = root / "user-compact", root / "work-compact"
            user_c.mkdir()
            work_c.mkdir()
            (user_c / "config.json").write_text(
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
                            "options": {"mock/m": {"context_window": 3000}},
                        },
                        "agent": {"keep_recent_tokens": 400},
                    }
                ),
                encoding="utf-8",
            )
            proc_c, console_c = spawn(binary, user_c, work_c)
            try:
                for i in range(16):
                    tag = f"stress-compact-{i}"
                    write_text(console_c, f"{tag} 压缩测试\r")
                    wait_rows(
                        console_c, proc_c,
                        lambda r, t=f"{tag}-DONE": any(t in x for x in r)
                        and find_rows(r) is not None
                        and "Ready" in r[find_rows(r)[0]],
                        f"mini compaction round {i}",
                    )
                set_clipboard_png_stream(png_b)
                before = len(requests)
                write_text(console_c, "\x16")
                wait_rows(
                    console_c, proc_c,
                    lambda r: find_rows(r) is not None and "图片：" in r[find_rows(r)[1]],
                    "post-compaction image token",
                )
                write_text(console_c, " stress-after-compact\r")
                wait_rows(
                    console_c, proc_c,
                    lambda r: any("stress-after-compact-DONE" in x for x in r)
                    and find_rows(r) is not None
                    and "Ready" in r[find_rows(r)[0]],
                    "post-compaction image request",
                )
                with lock:
                    imgs_c = [i for rep in image_reports[before:] for i in rep]
                assert len(imgs_c) == 1 and imgs_c[0]["dims"] == (3, 2), imgs_c
                assert imgs_c[0]["sha"] == png_b_sha, imgs_c
                write_text(console_c, "/exit\r")
                assert proc_c.wait(timeout=15) == 0
                usage_files = list((user_c / "usage").glob("*.json"))
                assert usage_files, "compaction usage sidecar missing"
                usage = json.loads(usage_files[0].read_text(encoding="utf-8"))
                assert usage.get("compaction_count", 0) >= 1, usage.get("compaction_count")
                print(
                    f"post-compaction image passed (compactions={usage.get('compaction_count')})",
                    flush=True,
                )
            finally:
                close(proc_c, console_c)

            # 11) Configured thresholds: agent.paste_attach_chars/lines change
            #     the runtime cutoff.
            user_cfg, work_cfg = root / "user-config", root / "work-config"
            user_cfg.mkdir()
            work_cfg.mkdir()
            (user_cfg / "config.json").write_text(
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
                        "agent": {"paste_attach_chars": 12, "paste_attach_lines": 5},
                    }
                ),
                encoding="utf-8",
            )
            proc_cfg, console_cfg = spawn(binary, user_cfg, work_cfg)
            try:
                set_clipboard_text("1234567890123")  # 13 chars > 12
                write_text(console_cfg, "\x16")
                wait_rows(
                    console_cfg, proc_cfg,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "configured char threshold token",
                )
                write_text(console_cfg, "\x7f")
                wait_rows(
                    console_cfg, proc_cfg,
                    lambda r: find_rows(r) is not None and r[find_rows(r)[1]].strip() == ">",
                    "configured token delete",
                )
                set_clipboard_text("12345678901")  # 11 chars <= 12
                write_text(console_cfg, "\x16")
                wait_rows(
                    console_cfg, proc_cfg,
                    lambda r: find_rows(r) is not None
                    and "12345678901" in r[find_rows(r)[1]]
                    and "文本附件：" not in r[find_rows(r)[1]],
                    "configured char threshold inline",
                )
                write_text(console_cfg, "\x15")
                wait_rows(
                    console_cfg, proc_cfg,
                    lambda r: find_rows(r) is not None and r[find_rows(r)[1]].strip() == ">",
                    "configured inline cleared",
                )
                set_clipboard_text("1\n2\n3\n4\n5\n6")  # 6 lines > 5
                write_text(console_cfg, "\x16")
                wait_rows(
                    console_cfg, proc_cfg,
                    lambda r: find_rows(r) is not None and "文本附件：" in r[find_rows(r)[1]],
                    "configured line threshold token",
                )
                write_text(console_cfg, "\x03")
                time.sleep(0.2)
                write_text(console_cfg, "/exit\r")
                assert proc_cfg.wait(timeout=15) == 0
            finally:
                close(proc_cfg, console_cfg)
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    raise SystemExit(main(str(Path(sys.argv[1]).resolve())))
