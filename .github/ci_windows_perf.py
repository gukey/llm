"""Exercise /perf in a real Windows conhost. Optional screenshots require Pillow."""
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from ci_windows_live_terminal import Console, Coord, Rect, kernel, wincheck

WIDTHS = (60, 80, 100, 120, 160)
release = threading.Event()
arrived = threading.Event()
requests = []


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert request["model"] == "deepseek-flash", request["model"]
        requests.append(request.get("reasoning_effort"))
        replied_to_tools = request["messages"][-1]["role"] == "tool"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def send(delta, stop=None, usage=None):
            packet = {"choices": [{"index": 0, "delta": delta, "finish_reason": stop}]}
            if usage:
                packet["usage"] = usage
            self.wfile.write(b"data: " + json.dumps(packet).encode() + b"\n\n")
            self.wfile.flush()

        arrived.set()
        assert release.wait(20)
        time.sleep(0.18)
        send({"reasoning_content": "Checking the local fixtures."})
        time.sleep(0.08)
        usage = {"prompt_tokens": 321, "completion_tokens": 17}
        if replied_to_tools:
            send({"content": "Native performance verification complete."}, "stop", usage)
        else:
            calls = [
                {"index": index, "id": f"read-{index}", "type": "function",
                 "function": {"name": "read", "arguments": json.dumps({"path": name})}}
                for index, name in enumerate(("first.txt", "second.txt"))
            ]
            send({"tool_calls": calls}, "tool_calls", usage)
        self.wfile.write(b"data: [DONE]\n\n")


def resize(console, width):
    kernel.SetConsoleScreenBufferSize.argtypes = (wintypes.HANDLE, Coord)
    info = console.info()
    if width > info.size.x:
        wincheck(kernel.SetConsoleScreenBufferSize(console.output, Coord(width, info.size.y)))
    top = max(0, info.cursor.y - 15)
    window = Rect(0, top, width - 1, min(info.size.y - 1, top + 34))
    wincheck(kernel.SetConsoleWindowInfo(console.output, True, ctypes.byref(window)))
    if width != console.info().size.x:
        wincheck(kernel.SetConsoleScreenBufferSize(console.output, Coord(width, info.size.y)))
    actual = console.info().window
    assert actual.right - actual.left + 1 == width


def compact_font(console):
    class Font(ctypes.Structure):
        _fields_ = [
            ("cbSize", wintypes.ULONG), ("index", wintypes.DWORD), ("cell", Coord),
            ("family", wintypes.UINT), ("weight", wintypes.UINT), ("face", wintypes.WCHAR * 32),
        ]

    argtypes = (wintypes.HANDLE, wintypes.BOOL, ctypes.POINTER(Font))
    kernel.GetCurrentConsoleFontEx.argtypes = argtypes
    kernel.SetCurrentConsoleFontEx.argtypes = argtypes
    font = Font()
    font.cbSize = ctypes.sizeof(font)
    wincheck(kernel.GetCurrentConsoleFontEx(console.output, False, ctypes.byref(font)))
    font.face = "Consolas"
    font.cell = Coord(5, 10)
    wincheck(kernel.SetCurrentConsoleFontEx(console.output, False, ctypes.byref(font)))


def screenshot(path, console):
    from PIL import Image, ImageGrab

    user = ctypes.WinDLL("user32", use_last_error=True)
    gdi = ctypes.WinDLL("gdi32", use_last_error=True)
    handle = wintypes.HANDLE
    kernel.GetConsoleWindow.restype = wintypes.HWND
    hwnd = kernel.GetConsoleWindow()
    user.ShowWindow.argtypes = (wintypes.HWND, ctypes.c_int)
    user.SetWindowPos.argtypes = (wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
                                 ctypes.c_int, ctypes.c_int, wintypes.UINT)
    kernel.GetConsoleFontSize.argtypes = (wintypes.HANDLE, wintypes.DWORD)
    kernel.GetConsoleFontSize.restype = Coord
    user.GetWindowRect.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.RECT))
    user.GetWindowDC.argtypes = (wintypes.HWND,)
    user.GetWindowDC.restype = handle
    user.ReleaseDC.argtypes = (wintypes.HWND, handle)
    user.PrintWindow.argtypes = (wintypes.HWND, handle, wintypes.UINT)
    gdi.CreateCompatibleDC.argtypes = (handle,)
    gdi.CreateCompatibleDC.restype = handle
    gdi.CreateCompatibleBitmap.argtypes = (handle, ctypes.c_int, ctypes.c_int)
    gdi.CreateCompatibleBitmap.restype = handle
    gdi.SelectObject.argtypes = (handle, handle)
    gdi.SelectObject.restype = handle
    gdi.DeleteObject.argtypes = (handle,)
    gdi.DeleteDC.argtypes = (handle,)
    gdi.GetDIBits.argtypes = (handle, handle, wintypes.UINT, wintypes.UINT,
                             ctypes.c_void_p, ctypes.c_void_p, wintypes.UINT)

    class Header(ctypes.Structure):
        _fields_ = [
            ("size", wintypes.DWORD), ("width", wintypes.LONG), ("height", wintypes.LONG),
            ("planes", wintypes.WORD), ("bits", wintypes.WORD), ("compression", wintypes.DWORD),
            ("bytes", wintypes.DWORD), ("x", wintypes.LONG), ("y", wintypes.LONG),
            ("colors", wintypes.DWORD), ("important", wintypes.DWORD),
        ]

    assert hwnd, "native console window unavailable"
    info = console.info()
    cols = info.window.right - info.window.left + 1
    rows = info.window.bottom - info.window.top + 1
    size = kernel.GetConsoleFontSize(console.output, 0)
    user.ShowWindow(hwnd, 4)
    user.SetWindowPos(hwnd, None, 0, 0, cols * max(8, size.x) + 34,
                      rows * max(15, size.y) + 45, 0x0014)
    time.sleep(0.25)
    box = wintypes.RECT()
    wincheck(user.GetWindowRect(hwnd, ctypes.byref(box)))
    w, h = box.right - box.left, box.bottom - box.top
    dc = user.GetWindowDC(hwnd)
    memory = gdi.CreateCompatibleDC(dc)
    bitmap = gdi.CreateCompatibleBitmap(dc, w, h)
    old = gdi.SelectObject(memory, bitmap)
    try:
        ok = user.PrintWindow(hwnd, memory, 2)
        pixels = ctypes.create_string_buffer(w * h * 4)
        header = Header(ctypes.sizeof(Header), w, -h, 1, 32, 0, 0, 0, 0, 0, 0)
        gdi.SelectObject(memory, old)
        if ok and gdi.GetDIBits(dc, bitmap, 0, h, pixels, ctypes.byref(header), 0):
            image = Image.frombytes("RGB", (w, h), pixels.raw, "raw", "BGRX")
            if any(lo != hi for lo, hi in image.getextrema()):
                image.save(path)
                return
        image = ImageGrab.grab((box.left, box.top, box.right, box.bottom))
        assert any(lo != hi for lo, hi in image.getextrema()), "blank console capture"
        image.save(path)
    finally:
        gdi.DeleteObject(bitmap)
        gdi.DeleteDC(memory)
        user.ReleaseDC(hwnd, dc)
        user.ShowWindow(hwnd, 0)


def run(binary, output):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(prefix="yak-perf-console-") as tmp:
            user, work = Path(tmp) / "user", Path(tmp) / "work"
            user.mkdir()
            work.mkdir()
            for name in ("first.txt", "second.txt"):
                (work / name).write_text("test input", encoding="utf-8")
            (user / "config.json").write_text(json.dumps({
                "providers": {"mock": {"kind": "openai-compat", "api_key": "test",
                    "base_url": f"http://127.0.0.1:{server.server_port}",
                    "models": ["base-model", "deepseek-flash"]}},
                "models": {"default": "mock/base-model", "options": {"mock/deepseek-flash": {
                    "thinking_levels": '["low","high"]', "thinking_style": "deepseek"}}},
                "agent": {"router": {"scope": "full", "pool": [
                    {"model": "mock/deepseek-flash", "tier": "strong"}
                ]}},
            }), encoding="utf-8")
            env = {**os.environ, "YAK_USER_PATH": str(user), "TERM": "xterm-256color"}
            for name in ("NO_COLOR", "YAK_PERF", "YAK_PERF_BRIEF"):
                env.pop(name, None)
            startup = subprocess.STARTUPINFO()
            startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
            startup.wShowWindow = 0
            proc = subprocess.Popen([binary], cwd=work, env=env, startupinfo=startup,
                                    creationflags=subprocess.CREATE_NEW_CONSOLE)
            console = None

            def capture(name):
                if output:
                    screenshot(output / (name + ".png"), console)

            def check(a, b):
                def visible(rows):
                    screen = "\n".join(rows)
                    return a in screen and b in screen
                return console.check(visible, (a, b))

            try:
                console = Console(proc)
                compact_font(console)
                resize(console, 100)
                console.check(lambda rows: "Ready" in "\n".join(rows), "idle prompt")
                console.write("Implement the change by reading two fixtures\r")
                assert arrived.wait(12)
                console.write("/perf cur\t\r")
                check("Task Performance", "Running")
                assert len(requests) == 1, "query did not steer"
                capture("current")
                release.set()
                check("Task completed", "工具 2")
                capture("brief")
                for width in WIDTHS:
                    resize(console, width)
                    console.write("/perf\r")
                    time.sleep(0.15)
                    check("Task Performance", "Completed")
                    capture(f"overview-{width}")
                resize(console, 100)
                for command, title, detail in [
                    ("tools", "Tool Performance", "read"),
                    ("models", "Model & Routing Performance", "从模型池选中"),
                    ("timeline", "Task Timeline", "模型请求"),
                ]:
                    console.write(f"/perf {command}\r")
                    time.sleep(0.15)
                    check(title, detail)
                    capture(command)
                console.write("/perf export\r")
                console.check(lambda rows: any("yak-perf-" in row for row in rows), "JSON export")
                data = json.loads(next(work.glob("yak-perf-*.json")).read_text(encoding="utf-8"))
                assert data["wall_us"] == sum(data["wall"]), data["wall"]
                assert data["tool_stats"]["calls"] == 2
                assert data["requests"]["calls"] == 2
                assert requests == ["high", "high"], requests
                assert data["models"][0][0]["effort"] == "high"
                assert data["models"][0][0]["model_reason"] == "model pool"
                console.write("/exit\r")
                proc.wait(timeout=8)
            finally:
                release.set()
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=8)
                if console:
                    console.close()
    finally:
        server.shutdown()
    print("Native performance views and live query passed", flush=True)


if __name__ == "__main__":
    output = Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else None
    if output:
        output.mkdir(parents=True, exist_ok=True)
    run(str(Path(sys.argv[1]).resolve()), output)
