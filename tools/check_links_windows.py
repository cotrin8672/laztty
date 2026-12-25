# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise web links in both personal terminal profiles against a loopback-only page."""

import argparse
import ctypes
import os
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from win32_harness import (
    ROOT,
    activate,
    capture,
    close,
    executable,
    find_window,
    user,
    visible_client,
    wait_until,
    wezterm_start,
)


def child(directory, base):
    wait_until((directory / "draw").exists, 15, "maximized test window")
    cols = os.get_terminal_size().columns
    # Plain URL starts in the last four columns and wraps onto the fourth row.
    print(
        "\x1b[2J\x1b[H\x1b[48;2;37;111;158m    \x1b[0m"
        "\x1b[2;1H日本語 label"
        f"\x1b[3;{cols - 3}H{base}/plain\x1b[7;1H",
        end="",
        flush=True,
    )
    wait_until((directory / "reveal").exists, 30, "pointer parked on ordinary text")
    print(f"\x1b[2;1H\x1b]8;;{base}/label\x1b\\日本語 label\x1b]8;;\x1b\\"
          "\x1b[7;1H", end="", flush=True)
    wait_until((directory / "tui").exists, 80, "mouse reporting test")
    setup = directory / "mouse.vim"
    setup.write_text(
        "set mouse=a nonumber noshowmode laststatus=0\n"
        f"call setline(1, ['terminal link test', '{base}/label'])\n"
        "nnoremap <LeftMouse> <Cmd>call writefile([string(getmousepos().line), string(getmousepos().column)], 'clicked')<CR>\n"
        "autocmd VimEnter * call writefile(['ready'], 'enabled')\n"
        "autocmd VimEnter * call writefile([v:servername], 'server')\n"
    )
    subprocess.run(
        [executable("nvim"), "--clean", "-i", "NONE", "-n", "-S", setup],
        cwd=directory,
        check=True,
    )


def pointer_is_hand():
    class CursorInfo(ctypes.Structure):
        _fields_ = [("size", wintypes.DWORD), ("flags", wintypes.DWORD),
                    ("cursor", wintypes.HANDLE), ("point", wintypes.POINT)]

    info = CursorInfo(ctypes.sizeof(CursorInfo))
    user.LoadCursorW.restype = wintypes.HANDLE
    if not user.GetCursorInfo(ctypes.byref(info)):
        raise ctypes.WinError()
    return info.flags & 1 and info.cursor == user.LoadCursorW(None, 32649)  # IDC_HAND


def run(kind, binary, directory, server, routes):
    cls = "LazttyWindow" if kind == "laztty" else "WezLinkCompare"
    host = (
        [binary]
        if kind == "laztty"
        else wezterm_start(cls)
    )
    prefix = "/" + uuid.uuid4().hex
    base = f"http://127.0.0.1:{server.server_port}{prefix}"
    proc = subprocess.Popen(
        [
            *host,
            "--",
            sys.executable,
            Path(__file__).resolve(),
            "--child",
            directory,
            base,
        ]
    )
    hwnd = None
    origin = wintypes.POINT()
    user.GetCursorPos(ctypes.byref(origin))
    previous = user.GetForegroundWindow()
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, cls)
        activate(hwnd)
        wait_until(lambda: user.IsZoomed(hwnd), 5, "profile startup maximized")
        time.sleep(0.5)
        (directory / "draw").touch()

        def ruler():
            img = capture(hwnd).convert("RGB")
            ys = [y for y in range(60) if img.getpixel((1, y)) == (37, 111, 158)]
            if ys:
                width = next(
                    x
                    for x in range(1, 150)
                    if img.getpixel((x, ys[0])) != (37, 111, 158)
                )
                return width // 4, len(ys), ys[0]

        cw, ch, top = wait_until(ruler, 10, "four-cell marker")
        left, y0, _, _ = visible_client(hwnd)

        def point(col, row):
            return left + col * cw + cw // 2, y0 + top + row * ch + ch // 2

        def move(col, row):
            x, y = point(col, row)
            assert user.GetForegroundWindow() == hwnd
            assert (
                user.GetAncestor(user.WindowFromPoint(wintypes.POINT(x, y)), 2) == hwnd
            )
            user.SetCursorPos(x, y)
            time.sleep(0.14)

        def click(col, row):
            move(col, row)
            assert not user.GetAsyncKeyState(1) & 0x8000
            user.mouse_event(2, 0, 0, 0, 0)
            user.mouse_event(4, 0, 0, 0, 0)

        # Compare the whole label crop. A terminal cursor and the OS pointer
        # are outside this area or excluded from the desktop capture.
        move(2, 1)
        crop = (0, top + ch, 10 * cw, top + 2 * ch)
        before = capture(hwnd).crop(crop).tobytes()
        (directory / "reveal").touch()
        if kind == "laztty":
            # A new frame turns identical glyphs into a link beneath a stationary pointer.
            wait_until(lambda: capture(hwnd).crop(crop).tobytes() != before, 8,
                       "OSC 8 hover without another mouse move")
            wait_until(pointer_is_hand, 2, "native hand cursor on the link")
        else:
            move(10, 6)
            move(2, 1)
        # Prevent both terminals' copy-on-release from modifying the desktop clipboard.
        wait_until(lambda: user.OpenClipboard(None), 2, "protect clipboard")
        try:
            assert not user.GetAsyncKeyState(1) & 0x8000
            user.mouse_event(2, 0, 0, 0, 0)
            try:
                move(6, 1)

                def selected():
                    region = (
                        capture(hwnd)
                        .convert("RGB")
                        .crop((3 * cw, top + ch + 2, 6 * cw, top + 2 * ch - 2))
                    )
                    return any(
                        rgb == (60, 64, 72) and n > cw
                        for n, rgb in region.getcolors(region.width * region.height)
                    )

                wait_until(selected, 2, "selection over the linked label")
            finally:
                user.mouse_event(4, 0, 0, 0, 0)
            time.sleep(0.3)
            assert not any(p.startswith(prefix) for p in routes), "drag opened a link"
        finally:
            user.CloseClipboard()
        for col, row, suffix in [(2, 1, "label"), (3, 3, "plain")]:
            # Avoid classifying the next gesture as a double click.
            time.sleep(user.GetDoubleClickTime() / 1000 + 0.05)
            click(col, row)
            path = prefix + "/" + suffix
            wait_until(
                lambda path=path: path in routes, 12, f"{kind} browser request {suffix}"
            )
            wait_until(
                lambda path=path: path + "/shown" in routes,
                12,
                "browser rendered local test page",
            )
            wait_until(
                lambda path=path: path + "/closed" in routes, 5, "local test tab closed"
            )
            activate(hwnd)
        (directory / "tui").touch()
        wait_until((directory / "enabled").exists, 4, "mouse mode")
        time.sleep(0.25)
        count = routes.count(prefix + "/label")
        click(2, 1)
        wait_until((directory / "clicked").exists, 5, "Neovim mouse mapping on a URL")
        assert (directory / "clicked").read_text().splitlines() == ["2", "3"]
        if kind == "laztty":
            # A reporting TUI owns the ordinary click. Holding Shift at the same
            # pixel should reveal the link, and only the modified click opens it.
            user.keybd_event(0x10, 0, 0, 0)
            try:
                wait_until(pointer_is_hand, 5, "Shift reveals a link in mouse-reporting Neovim")
                time.sleep(user.GetDoubleClickTime() / 1000 + 0.05)
                click(2, 1)
            finally:
                user.keybd_event(0x10, 0, 2, 0)
            wait_until(lambda: routes.count(prefix + "/label") == count + 1, 12,
                       "Shift-click opens the URL in a reporting TUI")
            count += 1
        subprocess.run(
            [
                executable("nvim"),
                "--headless",
                "--server",
                (directory / "server").read_text().strip(),
                "--remote-send",
                "<Esc>:qa!<CR>",
            ],
            check=True,
            capture_output=True,
            timeout=5,
        )
        assert proc.wait(5) == 0
        assert routes.count(prefix + "/label") == count, "TUI click opened a browser"
        print(
            kind,
            "OSC 8 label and wrapped URL reached browser; Neovim received click at line 2 column 3",
            flush=True,
        )
    finally:
        close(proc, hwnd)
        user.SetCursorPos(origin.x, origin.y)
        if previous and user.IsWindow(previous):
            user.SetForegroundWindow(previous)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=ROOT / "target/windows-x64/daily/laztty.exe"
    )
    parser.add_argument(
        "--hosts",
        nargs="+",
        choices=["wezterm", "laztty"],
        default=["wezterm", "laztty"],
    )
    parser.add_argument("--child", nargs=2)
    args = parser.parse_args()
    if args.child:
        child(Path(args.child[0]), args.child[1])
        sys.exit(0)
    user.SetProcessDPIAware()
    routes = []

    class Page(BaseHTTPRequestHandler):
        def do_GET(self):
            routes.append(self.path)
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(
                b"<title>laztty local link check</title><script>"
                b"onpagehide=()=>navigator.sendBeacon(location.pathname+'/closed');"
                b"fetch(location.pathname+'/shown').then(()=>window.close())</script>"
            )

        def do_POST(self):
            routes.append(self.path)
            self.send_response(204)
            self.end_headers()

        def log_message(self, *args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for host in args.hosts:
                with tempfile.TemporaryDirectory(prefix="laztty-links-") as tmp:
                    run(host, args.binary.resolve(), Path(tmp), server, routes)
        finally:
            server.shutdown()
