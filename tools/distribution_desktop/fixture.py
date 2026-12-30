"""Populate the split panes through the bundle's real ConPTY and Orzma connection."""

import base64
import ctypes as ct
import json
import os
from pathlib import Path
import sys
import time
import traceback
from ctypes import wintypes as wt

from .window import api, check, kernel32
from .dom_pixels import instrument

ESC = "\x1b"
ST = ESC + "\\"
COLS, ROWS = 100, 30
HOSTED_MOTION_COLS = 64  # Fit the entire split window; each pane still holds the 24-column fixture.
MARKER_ROW = 3
SIBLING_ROW = 1  # Keep the ruler below the compositor-owned non-client border.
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


def mount(console, *, cols=VIEW_COLS, rows=VIEW_ROWS):
    encoded = base64.b64encode(instrument(PAGE.read_bytes())).decode("ascii")
    if len(encoded) > 4096:
        raise RuntimeError("The desktop fixture must fit in one Orzma V2 APC chunk")
    console.send(cup(MARKER_ROW, VIEW_COL)
                 + f"{ESC}_Oa=T,i=7,r={rows},c={cols},C=1,q=2;{encoded}{ST}")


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
    try:
        console = Console()
        color = GRID if pane.name == "left" else COLORS["stationary_sibling"]
        console.send(f"{ESC}[?25l{ESC}[2J" + mark(0 if pane.name == "left" else SIBLING_ROW, 0, color, 4))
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
            mount(console)
            console.send(cup(ROWS - 1, 0))
        # Keep the terminal session live until the driver closes the window.
        time.sleep(120)
    except Exception:
        (pane / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


def prepare(case, entry, *, acrylic_cards=False, fixture_mode="--fixture", cols=COLS):
    for pane in ("left", "right"):
        (case / pane).mkdir()
    argv = (sys.executable, str(entry), fixture_mode, str(case))
    launch = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in argv)
    backdrop = "acrylic" if acrylic_cards else "none"
    opacity = 0 if acrylic_cards else 1
    focus_bindings = """
keymap.set("n", "<F2>", action.focusPane("left"));
keymap.set("n", "<F3>", action.focusPane("right"));
keymap.set("n", "<F10><F11>", "seq<Esc>");
keymap.set("n", "<F12>", () => "pass");
keymap.set("n", "<F12><F11>", "long");
""" if fixture_mode == "--pane-input-fixture" else ""
    (case / "laztty.ts").write_text(f"""import {{ action, config, keymap }} from "laztty";
import {{ lazttyDark }} from "laztty/themes";
import {{ DefaultSidebar }} from "laztty/defaults";

config({{
  sidebar: {{ render: DefaultSidebar }},
  shell: {{ program: [{launch}] }},
  font: {{ family: "Consolas", size: 12 }},
  window: {{
    backdrop: {json.dumps(backdrop)},
    opacity: {opacity},
    startMaximized: false,
    cols: {cols},
    rows: {ROWS},
  }},
  theme: {{ ...lazttyDark, background: "#17283f", foreground: "#efefef" }},
}});
keymap.set("n", "<F9>", action.splitPane("right"));
{focus_bindings}
""", encoding="utf-8")
