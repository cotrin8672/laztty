"""Populate the split panes through the bundle's real ConPTY and Orzma connection."""

import base64
import ctypes as ct
import json
import os
from pathlib import Path
import re
import socket
import struct
import sys
import time
import traceback
from ctypes import wintypes as wt

from .window import api, check, kernel32

ESC = "\x1b"
ST = ESC + "\\"
COLS, ROWS = 100, 30
MARKER_ROW = 3
VIEW_COL, VIEW_COLS, VIEW_ROWS = 3, 24, ROWS - 7
GRID = (37, 192, 233)
COLORS = {
    "cell_bg": (44, 219, 154),
    "glyph": (243, 214, 131),
    "kitty": (161, 94, 242),
    "webview": (247, 7, 183),
    "stationary_sibling": (177, 117, 54),
}
PAGE = Path(__file__).resolve().parents[2] / "tests" / "fixtures" / "distribution-desktop" / "scroll.html"


def cup(row, col):
    return f"{ESC}[{row + 1};{col + 1}H"


def mark(row, col, color, columns):
    red, green, blue = color
    return cup(row, col) + f"{ESC}[48;2;{red};{green};{blue}m" + " " * columns + f"{ESC}[0m"


def image(cell_height, *, width=15, row=MARKER_ROW, col=8):
    height = cell_height + 4
    pixels = bytes(COLORS["kitty"]) * width * height
    encoded = base64.b64encode(pixels).decode("ascii")
    chunks = [encoded[start:start + 4096] for start in range(0, len(encoded), 4096)]
    first, *rest = chunks
    start = f"{ESC}_Ga=T,i=70,t=d,C=1,q=2,f=24,s={width},v={height},m={int(bool(rest))};{first}{ST}"
    continuation = "".join(f"{ESC}_Gm={int(index < len(rest) - 1)};{part}{ST}"
                           for index, part in enumerate(rest))
    return cup(row, col) + start + continuation


class Console:
    def __init__(self):
        stdout = api(kernel32, "GetStdHandle", wt.HANDLE, wt.DWORD)
        get_mode = api(kernel32, "GetConsoleMode", wt.BOOL, wt.HANDLE, ct.POINTER(wt.DWORD))
        set_mode = api(kernel32, "SetConsoleMode", wt.BOOL, wt.HANDLE, wt.DWORD)
        self.write = api(kernel32, "WriteConsoleW", wt.BOOL, wt.HANDLE, wt.LPCWSTR, wt.DWORD,
                         ct.POINTER(wt.DWORD), ct.c_void_p)
        self.stdout = stdout(-11)
        mode = wt.DWORD()
        check(get_mode(self.stdout, ct.byref(mode)))
        check(set_mode(self.stdout, mode.value | 5))  # ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING

    def send(self, text):
        written = wt.DWORD()
        units = len(text.encode("utf-16-le")) // 2
        check(self.write(self.stdout, text, units, ct.byref(written), None))
        if written.value != units:
            raise RuntimeError(f"ConPTY wrote {written.value} of {units} UTF-16 units")


def connect_control():
    # Windows CPython lacks AF_UNIX connect address conversion. Use Winsock on its socket.
    encoded = os.fsencode(os.environ["ORZMA_SOCK"])
    if len(encoded) >= 108:
        raise RuntimeError("ORZMA_SOCK exceeds the Windows AF_UNIX path limit")
    address = struct.pack("H108s", 1, encoded)
    winsock = ct.WinDLL("ws2_32")
    connect = api(winsock, "connect", ct.c_int, ct.c_size_t, ct.c_char_p, ct.c_int)
    wire = socket.socket(1, socket.SOCK_STREAM)
    if connect(wire.fileno(), address, len(address)):
        error = winsock.WSAGetLastError()
        wire.close()
        raise OSError(error, "Connect to the pane's Orzma socket")
    wire.settimeout(10)
    return wire


def mount(console, control, *, cols=VIEW_COLS, rows=VIEW_ROWS):
    def send(message):
        control.sendall(json.dumps(message).encode("utf-8") + b"\n")

    send({"op": "hello", "token": os.environ["ORZMA_TOKEN"]})
    send({"op": "register", "kind": "dir", "root": str(PAGE.parent), "entry": PAGE.name, "interactive": True})
    with control.makefile("rb") as source:
        for line in source:
            reply = json.loads(line)
            if "ok" in reply:
                break
        else:
            raise RuntimeError("The Orzma socket closed before registering the page")
    if not reply["ok"] or not re.fullmatch(r"[0-9a-f]{32}", reply.get("instance", "")):
        raise RuntimeError(f"The Orzma registration failed: {reply}")
    console.send(cup(MARKER_ROW, VIEW_COL)
                 + f"{ESC}_Omount;n={reply['instance']},r={rows},c={cols}{ST}")


def claim_pane(case):
    for pane in (case / "left", case / "right"):
        try:
            (pane / "claimed").touch(exist_ok=False)
        except FileExistsError:
            continue
        return pane
    raise RuntimeError("The fixture launched more than two ConPTY children")


def mark_ready(pane):
    state = {"pid": os.getpid(), "parent_pid": os.getppid()}
    ready = pane / "ready.tmp"
    ready.write_text(json.dumps(state), encoding="utf-8")
    ready.rename(pane / "ready")


def child(case, *, history_lines=None):
    pane = claim_pane(case)
    control = None
    try:
        console = Console()
        color = GRID if pane.name == "left" else COLORS["stationary_sibling"]
        console.send(f"{ESC}[?25l{ESC}[2J" + mark(0, 0, color, 4))
        mark_ready(pane)
        if pane.name == "left":
            dimensions = pane / "cell-height"
            deadline = time.monotonic() + 30
            while not dimensions.is_file():
                if time.monotonic() >= deadline:
                    raise RuntimeError("The driver did not send the cell height")
                time.sleep(0.01)
            height = int(dimensions.read_text(encoding="ascii"))
            red, green, blue = COLORS["glyph"]
            ink = cup(MARKER_ROW, 13) + f"{ESC}[38;2;{red};{green};{blue}mHHH{ESC}[0m"
            history = cup(ROWS - 1, 0) + "\r\n".join(history_lines or [""] * 25)
            console.send(history + mark(MARKER_ROW, 0, COLORS["cell_bg"], 2) + image(height) + ink)
            control = connect_control()
            mount(console, control)
            console.send(cup(ROWS - 1, 0))
        # The socket and the normal terminal session stay live until the driver closes the window.
        time.sleep(120)
    except Exception:
        (pane / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise
    finally:
        if control is not None:
            control.close()


def prepare(case, entry, *, acrylic_cards=False, fixture_mode="--fixture"):
    for pane in ("left", "right"):
        (case / pane).mkdir()
    argv = (sys.executable, str(entry), fixture_mode, str(case))
    launch = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in argv)
    backdrop = "  win32_system_backdrop = 'Acrylic',\n" if acrylic_cards else ""
    opacity = 0 if acrylic_cards else 1
    focus_bindings = """
    { key = 'F2', action = laztty.action.ActivatePaneDirection 'Left' },
    { key = 'F3', action = laztty.action.ActivatePaneDirection 'Right' },
""" if fixture_mode == "--pane-input-fixture" else ""
    (case / "laztty.lua").write_text(f"""local laztty = require 'laztty'
return {{
  default_prog = {{ {launch} }},
  font = 'Consolas', font_size = 12, window_background_opacity = {opacity},
{backdrop}  colors = {{ background = '#17283f', foreground = '#efefef' }},
  keys = {{
    {{ key = 'F9', action = laztty.action.SplitPane {{ direction = 'Right' }} }},
{focus_bindings}  }},
}}
""", encoding="utf-8")
