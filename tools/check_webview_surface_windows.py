# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Exercise orzma APC and AF_UNIX placement in a private Windows desktop."""

import argparse
import ctypes as ct
import json
import os
import re
import socket
import struct
import sys
import time
import traceback
from ctypes import wintypes as wt
from pathlib import Path
from urllib.request import urlopen
from uuid import uuid4

from check_webview_private_windows import (
    PrivateWindow,
    api,
    input_desktop_name,
    thread_dpi,
)
from PIL import ImageChops
from websocket import create_connection
from webview_test_artifacts import fingerprint_bundle, verify_loaded_bundle

SCRIPT = Path(__file__).resolve()
ROOT = SCRIPT.parents[1]
EVIDENCE = ROOT / "target" / "measurements" / "webview-surface-windows"
COLS, ROWS = 54, 18
VIEW_COLS, VIEW_ROWS = 28, 6
NORMAL, ALT = (5, 4), (6, 7)
FORM = (247, 7, 183)
TERMINAL_BG = (23, 40, 63)
GRID = (37, 192, 233)
NORMAL_MARK = (238, 188, 55)
ALT_MARK = (54, 204, 108)
REGION_MARK = (162, 101, 242)
REGION_GLYPH = (252, 220, 62)
LIVE_MARK = (192, 92, 105)
MARK_COL, MARK_COLS = 0, 4
VALUE = "入力を保持"
PAGE = """<!doctype html>
<meta charset="utf-8">
<title>Laztty WebView placement test</title>
<link rel="stylesheet" href="../layout.css">
<input id="field" autocomplete="off" aria-label="Test value">
<script>
window.documentId = crypto.randomUUID();
window.pointerLog = [];
document.addEventListener('pointerdown', (event) => window.pointerLog.push({
  point: [event.clientX, event.clientY], trusted: event.isTrusted, target: event.target.id
}));
</script>
"""
STYLE = """html, body { margin: 0; width: 100%; height: 100%; overflow: hidden; background-color: #f707b7; }
input { position: absolute; top: 5px; left: 8px; width: 128px; height: 22px; }
"""


def write_json(path, data):
    temporary = path.with_suffix(".next")
    temporary.write_text(json.dumps(data, ensure_ascii=False) + "\n", encoding="utf-8")
    temporary.replace(path)


def read_json(path):
    deadline = time.monotonic() + 0.5
    while True:
        try:
            return json.loads(path.read_text(encoding="utf-8"))
        except PermissionError as error:
            # Windows can briefly deny opening the harness file just after its rename.
            if getattr(error, "winerror", None) not in (None, 5, 32, 33) or time.monotonic() >= deadline:
                raise
            time.sleep(0.02)


def connect_control(path):
    # CPython on Windows can send/receive on family 1, but lacks its
    # sockaddr conversion for connect(). Winsock accepts the same socket.
    unix_family = 1
    encoded = os.fsencode(path)
    assert len(encoded) < 108
    address = struct.pack("H108s", unix_family, encoded)
    winsock = ct.WinDLL("ws2_32")
    connect = api(winsock, "connect", ct.c_int, ct.c_size_t, ct.c_char_p, ct.c_int)
    wire = socket.socket(unix_family, socket.SOCK_STREAM)
    if connect(wire.fileno(), address, len(address)):
        error = winsock.WSAGetLastError()
        wire.close()
        raise OSError(error, "connect to ORZMA_SOCK")
    wire.settimeout(15)
    return wire


class Console:
    def __init__(self):
        kernel = ct.WinDLL("kernel32", use_last_error=True)
        stdout = api(kernel, "GetStdHandle", wt.HANDLE, wt.DWORD)
        get_mode = api(kernel, "GetConsoleMode", wt.BOOL, wt.HANDLE, ct.POINTER(wt.DWORD))
        set_mode = api(kernel, "SetConsoleMode", wt.BOOL, wt.HANDLE, wt.DWORD)
        self.write = api(kernel, "WriteConsoleW", wt.BOOL, wt.HANDLE, wt.LPCWSTR, wt.DWORD,
                         ct.POINTER(wt.DWORD), ct.c_void_p)
        self.handle = stdout(-11)
        mode = wt.DWORD()
        assert get_mode(self.handle, ct.byref(mode)), ct.WinError(ct.get_last_error())
        assert set_mode(self.handle, mode.value | 5), ct.WinError(ct.get_last_error())

    def send(self, text):
        written = wt.DWORD()
        assert self.write(self.handle, text, len(text), ct.byref(written), None), ct.WinError(ct.get_last_error())
        assert written.value == len(text)


def cup(row, col):
    return f"\x1b[{row + 1};{col + 1}H"


def mark(row, col, color, cols):
    red, green, blue = color
    return cup(row, col) + f"\x1b[48;2;{red};{green};{blue}m" + " " * cols + "\x1b[0m"


def child(case, mode):
    console = Console()
    console.send("\x1b[?25l\x1b[2J" + mark(0, 0, GRID, MARK_COLS)
                 + mark(NORMAL[0], MARK_COL, NORMAL_MARK, MARK_COLS))
    with connect_control(os.environ["ORZMA_SOCK"]) as wire, wire.makefile("rb") as source:
        def send(op, **params):
            wire.sendall(json.dumps({"op": op, **params}).encode("utf-8") + b"\n")

        send("hello", token=os.environ["ORZMA_TOKEN"])
        send("register", kind="dir", root=str(case / "ui"), entry="page/form.html", interactive=True)
        reply = json.loads(source.readline())
        assert reply["ok"] and re.fullmatch("[0-9a-f]{32}", reply["instance"]), reply
        handle, instance = reply["handle"], reply["instance"]
        write_json(case / "ready.json", {
            "pid": os.getpid(), "transport": "AF_UNIX", "instance": instance,
        })
        command = case / "command.json"
        while True:
            deadline = time.monotonic() + 120
            while not command.is_file():
                assert time.monotonic() < deadline, "Harness stopped issuing commands"
                time.sleep(0.02)
            args = read_json(command)
            command.unlink()
            action = args["action"]
            if action in ("mount", "replace"):
                row, col = args["row"], args["col"]
                rows, cols = args["rows"], args["cols"]
                if mode == "apc":
                    remove = f"\x1b_Ounmount;n={instance}\x1b\\" if action == "replace" else ""
                    console.send(remove + cup(row, col) + f"\x1b_Omount;n={instance},r={rows},c={cols}\x1b\\")
                elif action == "replace":
                    unmount = {"op": "unmount", "instance": instance}
                    mount = {"op": "mount", "instance": instance, "row": row, "col": col, "rows": rows, "cols": cols}
                    wire.sendall((json.dumps(unmount) + "\n" + json.dumps(mount) + "\n").encode("utf-8"))
                else:
                    send("mount", instance=instance, row=row, col=col, rows=rows, cols=cols)
            elif action == "unmount":
                if mode == "apc":
                    params = "" if args.get("all") else f";n={instance}"
                    console.send(f"\x1b_Ounmount{params}\x1b\\")
                else:
                    send("unmount", instance=instance)
            elif action == "scroll-output":
                console.send("\x1b[999;1H" + "\r\n" * args["rows"])
            elif action == "enter-alt":
                console.send("\x1b[?1049h" + mark(ALT[0], MARK_COL, ALT_MARK, MARK_COLS))
            elif action == "leave-alt":
                console.send("\x1b[?1049l")
            elif action == "set-region":
                row = args["marker_row"]
                console.send(f"\x1b[{args['top']};{args['bottom']}r" + mark(row, MARK_COL, REGION_MARK, MARK_COLS))
                if "glyph_col" in args:
                    rgb = ";".join(str(channel) for channel in REGION_GLYPH)
                    console.send(cup(row, args["glyph_col"]) + f"\x1b[38;2;{rgb}mM\x1b[0m")
            elif action == "reset-region":
                console.send("\x1b[r")
            elif action == "mark-live":
                console.send(mark(ROWS - 2, MARK_COL, LIVE_MARK, MARK_COLS))
            elif action in ("insert-lines", "delete-lines"):
                verb = "L" if action == "insert-lines" else "M"
                console.send(cup(args.get("row", 5), 0) + f"\x1b[{args['rows']}{verb}")
            elif action == "unregister":
                send("unregister", handle=handle)
            else:
                raise AssertionError(f"Unknown harness action: {action}")
            write_json(case / "reply.json", {"action": action})


class Devtools:
    def __init__(self, endpoint, port):
        assert endpoint.startswith(f"ws://127.0.0.1:{port}/devtools/page/"), endpoint
        self.wire = create_connection(endpoint, timeout=3, suppress_origin=True)
        self.id = 0

    def call(self, method, **params):
        self.id += 1
        self.wire.send(json.dumps({"id": self.id, "method": method, "params": params}))
        while True:
            reply = json.loads(self.wire.recv())
            if reply.get("id") == self.id:
                assert "error" not in reply, reply
                return reply["result"]

    def state(self):
        script = """({
          viewport:[innerWidth,innerHeight], dpr:devicePixelRatio,
          value:document.querySelector('input')?.value,
          active:document.activeElement?.id,
          document_id:window.documentId, events:window.pointerLog
        })"""
        state = self.call("Runtime.evaluate", expression=script, returnByValue=True)
        return state["result"]["value"]


def page_endpoints(port):
    try:
        with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=0.5) as response:
            return {page["webSocketDebuggerUrl"] for page in json.load(response)
                    if page.get("url", "").endswith("/form.html")}
    except OSError:
        return set()


def color_bounds(image, color):
    masks = (channel.point([255 if abs(level - target) <= 3 else 0 for level in range(256)])
             for channel, target in zip(image.split(), color))
    red, green, blue = masks
    return ImageChops.multiply(ImageChops.multiply(red, green), blue).getbbox()


def prepare(case, mode):
    (case / "ui" / "page").mkdir(parents=True)
    (case / "ui" / "page" / "form.html").write_text(PAGE, encoding="utf-8")
    (case / "ui" / "layout.css").write_text(STYLE, encoding="utf-8")
    launch = json.dumps([sys.executable, str(SCRIPT), "--child", mode])
    config = f"""import {{ laztty }} from 'laztty'
laztty.opt.default_prog = {launch}
laztty.opt.font = laztty.font('Consolas')
laztty.opt.font_size = 12
laztty.opt.initial_cols = {COLS}
laztty.opt.initial_rows = {ROWS}
laztty.opt.show_status_line = false
laztty.opt.start_maximized = false
laztty.opt.window_background_opacity = 1
laztty.opt.colors = {{ background: '#17283f', foreground: '#efefef' }}
laztty.keymap.set('<F9>', laztty.action.ClearScrollback('ScrollbackOnly'))
"""
    (case / "laztty.ts").write_text(config, encoding="utf-8")


class Check:
    def __init__(self, window, case, report, port):
        self.window, self.case, self.report, self.port = window, case, report, port
        self.origin = case.parent
        self.browser = None
        self.endpoint = None
        self.baseline = None
        self.document_ids = set()
        self.last_frame = None
        self.mode = case.name
        self.pointer_hits = 0

    def command(self, action, **params):
        operation = {"action": action, **params}
        self.report["operations"].append(operation)
        path = self.case / "reply.json"
        write_json(self.case / "command.json", operation)

        assert self.window.until(lambda: self.child_result(path), action) == {"action": action}
        path.unlink()

    def child_result(self, path):
        error = self.case / "child-error.txt"
        assert not error.is_file(), error.read_text(encoding="utf-8")
        return read_json(path) if path.is_file() else None

    def mount(self, cell, size=(VIEW_ROWS, VIEW_COLS), *, replace=False):
        self.command("replace" if replace else "mount", row=cell[0], col=cell[1], rows=size[0], cols=size[1],
                     transport=self.mode)

    def full_rect(self, cell, size=(VIEW_ROWS, VIEW_COLS)):
        row, col = cell
        rows, cols = size
        return col * self.cw, row * self.ch, (col + cols) * self.cw, (row + rows) * self.ch

    def marker_rect(self, row):
        return MARK_COL * self.cw, row * self.ch, (MARK_COL + MARK_COLS) * self.cw, (row + 1) * self.ch

    def frame(self, stage, rect, marker=None):
        def matches():
            shot = self.window.capture()
            actual = color_bounds(shot, FORM)
            observed_marker = color_bounds(shot, marker[0]) if marker else None
            background = color_bounds(shot, TERMINAL_BG)
            self.last_frame = shot
            self.report["frames"][stage] = {
                "client_px": shot.size, "rect_px": actual, "expected_rect_px": rect,
                "marker_px": observed_marker,
                "expected_marker_px": self.marker_rect(marker[1]) if marker else None,
                "marker_color": marker[0] if marker else None,
                "background_px": background,
                "screenshot": f"{self.case.name}/{stage}.png",
            }
            if background and actual == rect and (marker is None or observed_marker == self.marker_rect(marker[1])):
                return shot

        try:
            shot = self.window.until(matches, f"{stage} native geometry", 15)
        except AssertionError:
            if self.last_frame:
                self.last_frame.save(self.case / f"{stage}.png")
            raise
        shot.save(self.case / f"{stage}.png")
        print(stage, self.report["frames"][stage]["rect_px"], flush=True)
        return shot

    def dom(self, stage, value=VALUE, size=(VIEW_ROWS, VIEW_COLS)):
        rows, cols = size

        def matches():
            state = self.browser.state()
            fields = {key: state[key] for key in ("document_id", "viewport", "dpr", "value")}
            self.report["dom"][stage] = fields
            assert fields["document_id"] == self.baseline["document_id"], (stage, fields)
            assert fields["value"] == value and fields["dpr"] == self.baseline["dpr"], (stage, fields)
            physical = [round(length * fields["dpr"]) for length in fields["viewport"]]
            return state if physical == [cols * self.cw, rows * self.ch] else None

        return self.window.until(matches, f"{stage} DOM viewport")

    def click(self, stage, rect, local_px, *, target=None, blocked=False):
        x, y = local_px
        host = rect[0] + x, rect[1] + y
        width, height = self.window.client_size()
        assert 0 <= host[0] < width and 0 <= host[1] < height, (stage, host, width, height)
        if self.browser is None:
            assert blocked
            messages = self.window.click(host)
            time.sleep(0.2)
            assert not page_endpoints(self.port), (stage, "A retired page still exists")
            self.report["clicks"][stage] = {
                "host_px": host, "host_messages": messages, "dom_px": None,
                "expected_dom_px": None, "hit_count": 0, "document_id": None,
                "trusted": None, "target": None,
            }
            return
        dpr = self.baseline["dpr"]
        expected = None if blocked else [x / dpr, y / dpr]
        before = self.browser.state()
        count = len(before["events"])
        assert count == self.pointer_hits, (stage, "Unexpected delayed pointerdown", before["events"])
        messages = self.window.click(host)
        if blocked:
            # SendMessage is synchronous, and Chromium gets a message turn
            # before querying its state again.
            time.sleep(0.2)
            after = self.browser.state()
        else:
            def clicked():
                state = self.browser.state()
                if len(state["events"]) > count:
                    return state

            after = self.window.until(clicked, f"{stage} native WebView click")
        new_events = after["events"][count:]
        self.report["clicks"][stage] = {
            "host_px": host, "dom_px": new_events[0]["point"] if new_events else None,
            "host_messages": messages,
            "expected_dom_px": expected, "hit_count": len(new_events),
            "document_id": after["document_id"],
            "trusted": new_events[0]["trusted"] if new_events else None,
            "target": new_events[0]["target"] if new_events else None,
        }
        if blocked:
            assert not new_events, (stage, new_events)
            return
        assert len(new_events) == 1 and new_events[0]["trusted"], (stage, new_events)
        assert all(abs(a - b) <= 1 for a, b in zip(new_events[0]["point"], expected)), (stage, new_events, expected)
        if target:
            assert new_events[0]["target"] == target and after["active"] == target, (stage, after)
        self.pointer_hits += 1

    def attach_document(self, stage, rect):
        endpoints = self.window.until(lambda: page_endpoints(self.port), "WebView2 page on loopback", 20)
        assert len(endpoints) == 1, endpoints
        self.endpoint = next(iter(endpoints))
        self.browser = Devtools(self.endpoint, self.port)
        self.baseline = self.window.until(
            lambda: (state := self.browser.state()).get("events") is not None and state,
            "page controls and event recording",
        )
        document_id = self.baseline["document_id"]
        assert document_id not in self.document_ids, (stage, document_id)
        self.document_ids.add(document_id)
        self.pointer_hits = 0
        self.dom(stage, value="")
        self.report["fresh"][stage] = document_id
        self.window.focus_terminal()
        dpr = self.baseline["dpr"]
        self.click(stage, rect, (round(24 * dpr), round(13 * dpr)), target="field")
        self.browser.call("Input.insertText", text=VALUE)
        self.window.until(lambda: self.browser.state()["value"] == VALUE, "the input value")
        self.dom(f"{stage}-input")

    def retire_document(self, stage, *, replacement=False):
        def retired():
            endpoints = page_endpoints(self.port)
            return self.endpoint not in endpoints if replacement else not endpoints

        self.window.until(retired, f"WebView2 destruction after {stage}")
        self.report["retired"][stage] = self.baseline["document_id"]
        self.browser.wire.close()
        self.browser = self.endpoint = self.baseline = None

    def resize_mount(self, screen, cell):
        size = (VIEW_ROWS - 1, VIEW_COLS - 3)
        self.mount(cell, size)
        rect = self.full_rect(cell, size)
        self.frame(f"{screen}-mount-resized", rect)
        self.dom(f"{screen}-mount-resized", size=size)
        self.click(f"{screen}-mount-resized", rect, (3 * self.cw, self.ch))
        self.mount(cell)
        self.frame(f"{screen}-mount-size-restored", self.full_rect(cell))
        self.dom(f"{screen}-mount-size-restored")

    def resize_cycle(self, screen, full, marker):
        old_width, height = self.window.client_size()
        clip_right = full[2] - 6 * self.cw
        fringe = max(1, self.cw // 2)
        width = clip_right + fringe
        self.report["operations"].append({"action": "resize", "client_px": [width, height]})
        self.window.resize(width, height)
        self.frame(f"{screen}-resize-clipped", (full[0], full[1], clip_right, full[3]), marker)
        self.dom(f"{screen}-resize-clipped")
        self.click(f"{screen}-resize-visible", full, (self.cw * 3, self.ch + 5))
        self.click(f"{screen}-resize-hidden", full, (clip_right - full[0], self.ch + 5), blocked=True)
        self.report["operations"].append({"action": "resize", "client_px": [old_width, height]})
        self.window.resize(old_width, height)
        self.frame(f"{screen}-resize-restored", full, marker)
        self.dom(f"{screen}-resize-restored")

    def alternate_width(self):
        far = ALT[0], 24
        marker = ALT_MARK, ALT[0]
        original = self.full_rect(far)
        self.mount(far)
        self.frame("alt-width-original-column", original, marker)
        self.dom("alt-width-original-column")
        width, height = self.window.client_size()
        narrowed = (far[1] - 2) * self.cw + self.cw // 2
        self.report["operations"].append({"action": "resize", "client_px": [narrowed, height]})
        self.window.resize(narrowed, height)
        self.frame("alt-width-anchor-hidden", None, marker)
        self.dom("alt-width-anchor-hidden")
        self.report["operations"].append({"action": "resize", "client_px": [width, height]})
        self.window.resize(width, height)
        self.frame("alt-width-anchor-restored", original, marker)
        self.dom("alt-width-anchor-restored")
        self.click("alt-width-anchor-restored", original, (3 * self.cw, self.ch))
        self.mount(ALT)
        self.frame("alt-width-return-to-anchor", self.full_rect(ALT), marker)

    def wheel(self, ticks):
        point = self.window.client_size()[0] - 2 * self.cw, 2 * self.ch
        self.report["operations"].append({"action": "wheel", "ticks": ticks, "host_px": point})
        self.window.wheel(point, ticks)

    def start(self, bundle):
        ready = self.case / "ready.json"
        self.report["registration"] = self.window.until(
            lambda: self.child_result(ready),
            "AF_UNIX hello and registration by the ConPTY child",
        )
        self.report["loaded_modules"] = verify_loaded_bundle(self.window.process.pid, bundle)
        grid = self.window.until(lambda: color_bounds(self.window.capture(), GRID), "terminal ruler")
        self.cw, remainder = divmod(grid[2] - grid[0], MARK_COLS)
        self.ch = grid[3] - grid[1]
        assert grid[:2] == (0, 0) and self.cw > 1 and self.ch > 1 and not remainder, grid
        self.report["cell_px"] = (self.cw, self.ch)
        assert self.window.client_size() == (self.cw * COLS, self.ch * ROWS)
        self.frame("register-hidden", None, (NORMAL_MARK, NORMAL[0]))
        self.mount(NORMAL)
        full = self.full_rect(NORMAL)
        self.frame("normal-mount", full, (NORMAL_MARK, NORMAL[0]))
        self.report["initial_capture"] = self.report["frames"]["normal-mount"]["screenshot"]
        self.attach_document("normal-mount", full)

    def normal(self):
        full = self.full_rect(NORMAL)
        self.resize_mount("normal", NORMAL)
        self.resize_cycle("normal", full, (NORMAL_MARK, NORMAL[0]))
        self.command("unmount")
        self.frame("normal-unmount", None, (NORMAL_MARK, NORMAL[0]))
        self.retire_document("normal-unmount")
        self.click("normal-unmount", full, (3 * self.cw, self.ch), blocked=True)
        self.mount(NORMAL)
        self.frame("normal-remount", full, (NORMAL_MARK, NORMAL[0]))
        self.attach_document("normal-remount", full)
        self.mount(NORMAL, replace=True)
        self.retire_document("atomic-unmount-remount", replacement=True)
        self.frame("atomic-unmount-remount", full, (NORMAL_MARK, NORMAL[0]))
        self.attach_document("atomic-unmount-remount", full)

    def alternate(self):
        normal_full, alt_full = self.full_rect(NORMAL), self.full_rect(ALT)
        self.command("enter-alt")
        self.frame("normal-hidden-in-alt", None, (ALT_MARK, ALT[0]))
        self.dom("normal-hidden-in-alt")
        self.click("normal-hidden-in-alt", normal_full, (3 * self.cw, self.ch), blocked=True)
        self.command("leave-alt")
        self.frame("normal-restored-after-alt", normal_full, (NORMAL_MARK, NORMAL[0]))
        self.dom("normal-restored-after-alt")

        self.command("enter-alt")
        self.frame("alt-before-mount", None, (ALT_MARK, ALT[0]))
        self.mount(ALT)
        self.frame("alt-mount", alt_full, (ALT_MARK, ALT[0]))
        self.dom("alt-mount")
        self.click("alt-mount", alt_full, (3 * self.cw, self.ch))
        self.resize_mount("alt", ALT)
        self.resize_cycle("alt", alt_full, (ALT_MARK, ALT[0]))
        self.alternate_width()
        self.command("scroll-output", rows=3)
        shifted = self.full_rect((ALT[0] - 3, ALT[1]))
        self.frame("alt-scroll-shifted", shifted, (ALT_MARK, ALT[0] - 3))
        self.click("alt-scroll-shifted", shifted, (3 * self.cw, self.ch))
        self.wheel(2)
        time.sleep(0.2)
        self.frame("alt-wheel-unchanged", shifted, (ALT_MARK, ALT[0] - 3))
        self.command("unmount", all=self.mode == "apc")
        self.frame("alt-unmount", None, (ALT_MARK, ALT[0] - 3))
        self.retire_document("alt-unmount")
        self.click("alt-unmount", shifted, (3 * self.cw, self.ch), blocked=True)
        self.mount(ALT)
        self.frame("alt-remount", alt_full, (ALT_MARK, ALT[0] - 3))
        self.attach_document("alt-remount", alt_full)
        self.command("scroll-output", rows=9)
        self.frame("alt-scrolled-away", None)
        self.retire_document("alt-scrolled-away")
        self.click("alt-scrolled-away", alt_full, (3 * self.cw, self.ch), blocked=True)
        self.mount(ALT)
        self.frame("alt-remount-after-scroll", alt_full)
        self.attach_document("alt-remount-after-scroll", alt_full)
        self.alternate_region()
        self.command("leave-alt")
        self.frame("alt-mount-gone-on-exit", None, (NORMAL_MARK, NORMAL[0]))
        self.retire_document("alt-mount-gone-on-exit")
        self.command("enter-alt")
        self.frame("alt-mount-gone-on-reentry", None, (ALT_MARK, ALT[0]))
        assert not page_endpoints(self.port)
        self.command("leave-alt")
        self.frame("normal-before-remount", None, (NORMAL_MARK, NORMAL[0]))

    def alternate_region(self):
        self.command("set-region", top=3, bottom=12, marker_row=6)
        outside = 0, ALT[1]
        guard_rect = self.full_rect(outside)
        self.mount(outside)
        self.frame("alt-region-guard", guard_rect, (REGION_MARK, 6))
        self.command("insert-lines", rows=2)
        self.frame("alt-region-guard-unmoved", guard_rect, (REGION_MARK, 8))
        self.dom("alt-region-guard-unmoved")
        self.click("alt-region-guard-unmoved", guard_rect, (3 * self.cw, self.ch))
        self.command("delete-lines", rows=2)
        self.frame("alt-region-guard-restored", guard_rect, (REGION_MARK, 6))

        full = self.full_rect(ALT)
        self.mount(ALT)
        self.frame("alt-region-inside", full, (REGION_MARK, 6))
        self.command("insert-lines", rows=2)
        shifted = self.full_rect((ALT[0] + 2, ALT[1]))
        self.frame("alt-region-lines-inserted", shifted, (REGION_MARK, 8))
        self.dom("alt-region-lines-inserted")
        self.click("alt-region-lines-inserted", shifted, (3 * self.cw, self.ch))
        self.command("delete-lines", rows=2)
        self.frame("alt-region-lines-deleted", full, (REGION_MARK, 6))
        self.dom("alt-region-lines-deleted")
        self.click("alt-region-lines-deleted", full, (3 * self.cw, self.ch))
        self.command("delete-lines", rows=3)
        self.frame("alt-region-anchor-deleted", None)
        self.retire_document("alt-region-anchor-deleted")
        self.command("reset-region")
        self.mount(ALT)
        self.frame("alt-remount-after-region", full)
        self.attach_document("alt-remount-after-region", full)

    def primary_region(self, live_marker):
        row, col = 4, 4
        full = self.full_rect((row, col))
        shifted = self.full_rect((row + 1, col))
        self.command("set-region", top=3, bottom=8, marker_row=row, glyph_col=col)
        self.mount((row, col))

        def with_glyph(stage, rect, marker_row):
            shot = self.frame(stage, rect, (REGION_MARK, marker_row))
            glyph = color_bounds(shot, REGION_GLYPH)
            left, top = rect[:2]
            assert glyph and left <= glyph[0] < glyph[2] <= left + self.cw, (stage, glyph, rect)
            assert top <= glyph[1] < glyph[3] <= top + self.ch, (stage, glyph, rect)
            self.report["frames"][stage]["glyph_px"] = glyph
            self.report["frames"][stage]["glyph_color"] = REGION_GLYPH
            self.dom(stage)
            return glyph

        initial = with_glyph("normal-region-before-insert", full, row)
        self.command("insert-lines", row=row, rows=1)
        moved = with_glyph("normal-region-line-inserted", shifted, row + 1)
        assert moved == (initial[0], initial[1] + self.ch, initial[2], initial[3] + self.ch), (initial, moved)
        self.click("normal-region-line-inserted", shifted, (3 * self.cw, self.ch))
        self.command("delete-lines", row=row, rows=1)
        restored = with_glyph("normal-region-line-deleted", full, row)
        assert restored == initial, (initial, restored)
        self.click("normal-region-line-deleted", full, (3 * self.cw, self.ch))
        self.command("delete-lines", row=row, rows=1)
        cleaned = self.frame("normal-region-anchor-deleted", None, live_marker)
        assert not color_bounds(cleaned, REGION_GLYPH)
        self.report["frames"]["normal-region-anchor-deleted"]["glyph_px"] = None
        self.report["frames"]["normal-region-anchor-deleted"]["glyph_color"] = REGION_GLYPH
        self.retire_document("normal-region-anchor-deleted")
        self.command("reset-region")

    def scrollback(self):
        full = self.full_rect(NORMAL)
        self.mount(NORMAL)
        self.frame("normal-remount-after-alt", full, (NORMAL_MARK, NORMAL[0]))
        self.attach_document("normal-remount-after-alt", full)
        self.command("scroll-output", rows=3)
        shifted = self.full_rect((NORMAL[0] - 3, NORMAL[1]))
        self.frame("normal-scroll-shifted", shifted, (NORMAL_MARK, NORMAL[0] - 3))
        self.click("normal-scroll-shifted", shifted, (3 * self.cw, self.ch))
        self.command("scroll-output", rows=6)
        partial = self.full_rect((NORMAL[0] - 9, NORMAL[1]))
        clipped = partial[0], 0, partial[2], partial[3]
        self.frame("normal-scroll-partial", clipped)
        self.dom("normal-scroll-partial")
        self.click("normal-scroll-partial", partial, (3 * self.cw, -partial[1] + 4))
        self.command("scroll-output", rows=12)
        self.frame("normal-scrolled-away", None)
        self.dom("normal-scrolled-away")
        self.click("normal-scrolled-away", full, (3 * self.cw, self.ch), blocked=True)
        for _ in range(4):
            self.wheel(1)
        self.frame("normal-wheel-partial", clipped)
        self.dom("normal-wheel-partial")
        self.click("normal-wheel-partial", partial, (3 * self.cw, -partial[1] + 4))
        for _ in range(3):
            self.wheel(1)
        self.frame("normal-wheel-restored", full, (NORMAL_MARK, NORMAL[0]))
        self.dom("normal-wheel-restored")
        self.click("normal-wheel-restored", full, (3 * self.cw, self.ch))
        self.wheel(-7)
        self.frame("normal-wheel-back-to-live", None)
        self.dom("normal-wheel-back-to-live")
        self.command("mark-live")
        live = LIVE_MARK, ROWS - 2
        self.frame("normal-before-history-clear", None, live)
        self.window.focus_terminal()
        self.report["operations"].append({"action": "clear-scrollback-hotkey", "key": "F9"})
        self.window.key(0x78)
        self.retire_document("normal-history-cleared")
        self.frame("normal-history-cleared", None, live)
        self.mount(NORMAL)
        self.frame("normal-remount-after-history-clear", full, live)
        self.attach_document("normal-remount-after-history-clear", full)
        self.primary_region(live)
        self.mount(NORMAL)
        self.frame("normal-remount-after-region", full, live)
        self.attach_document("normal-remount-after-region", full)
        self.command("unregister")
        self.frame("unregister", None, live)
        self.report["final_capture"] = self.report["frames"]["unregister"]["screenshot"]
        self.retire_document("unregister")
        self.report["destroyed_after_unregister"] = True


def run(binary, mode, case, report, input_desktop, bundle):
    print(f"Testing {mode}", flush=True)
    prepare(case, mode)
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    window = PrivateWindow(binary, case, port, input_desktop)
    check = Check(window, case, report, port)
    report["private_window_desktop"] = window.desktop_name
    try:
        check.start(bundle)
        check.normal()
        check.alternate()
        check.scrollback()
    except Exception:
        if window.owned_window() == window.hwnd:
            try:
                window.capture().save(case / "failure.png")
            except (AssertionError, OSError) as error:
                report["failure_screenshot_error"] = str(error)
        raise
    finally:
        if check.browser:
            check.browser.wire.close()
        report["terminal_exit"] = window.close()
    assert report["terminal_exit"] == 0, report["terminal_exit"]
    report["passed"] = True


def main():
    if not __debug__:
        raise SystemExit("Run the WebView GUI check without PYTHONOPTIMIZE or -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path, nargs="?")
    parser.add_argument("--case", choices=["apc", "socket"])
    parser.add_argument("--child", choices=["apc", "socket"], help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.child:
        case = Path.cwd()
        try:
            child(case, args.child)
        except Exception:
            (case / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
            raise
        return

    assert args.bin_dir, "Specify the production Windows binary directory"
    bundle = fingerprint_bundle(args.bin_dir.resolve(strict=True))
    binary = Path(bundle["laztty.exe"]["path"])
    target = EVIDENCE / f"run-{uuid4().hex}"
    target.mkdir(parents=True)
    assert thread_dpi(wt.HANDLE(-4)), ct.WinError(ct.get_last_error())
    desktop = input_desktop_name()
    report = {
        "passed": False, "binaries": bundle, "cases": {}, "input_desktop_before": desktop,
        "windows_build": sys.getwindowsversion().build,
        "screenshot_method": "PrintWindow PW_CLIENTONLY | PW_RENDERFULLCONTENT",
        "click_method": "WM_MOUSEMOVE / WM_LBUTTONDOWN / WM_LBUTTONUP to private Laztty HWND",
    }
    try:
        for mode in (args.case,) if args.case else ("apc", "socket"):
            case_report = report["cases"][mode] = {
                "passed": False, "frames": {}, "clicks": {}, "operations": [], "dom": {}, "fresh": {}, "retired": {},
            }
            try:
                run(binary, mode, target / mode, case_report, desktop, bundle)
            except Exception:  # noqa: BLE001 - the other transport still needs to run.
                case_report["error"] = traceback.format_exc()
                print(case_report["error"], file=sys.stderr)
    finally:
        report["input_desktop_after"] = input_desktop_name()
        report["passed"] = all(case["passed"] for case in report["cases"].values()) and (
            report["input_desktop_after"] == desktop
        )
        evidence = target / "result.json"
        evidence.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(evidence, flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
