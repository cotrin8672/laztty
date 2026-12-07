# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Check rendered sub-row Windows wheel scrolling and Neovim wheel input."""

import argparse
import ctypes as ct
import json
import math
import shutil
import socket
import subprocess
import sys
import threading
import time
import traceback
from ctypes import wintypes as wt
from pathlib import Path
from uuid import uuid4

from check_webview_instances_windows import Client, claim_pane
from check_webview_private_windows import (
    PrivateWindow,
    api,
    attach_thread,
    current_thread,
    input_desktop_name,
    map_key,
    peek,
    thread_dpi,
)
from check_webview_surface_windows import (
    FORM,
    Console,
    Devtools,
    color_bounds,
    cup,
    mark,
    page_endpoints,
    read_json,
    write_json,
)
from PIL import ImageChops
from webview_test_artifacts import fingerprint_bundle, verify_loaded_bundle

SCRIPT = Path(__file__).resolve()
EVIDENCE = SCRIPT.parents[1] / "target" / "measurements" / "pixel-scroll-windows"
COLS, ROWS, HISTORY = 64, 18, 30
VIEW_COLS, VIEW_ROWS = 20, 6
ANCHOR = (5, 5)
VALUE = "履歴の入力"
OLD = (250, 172, 39)
OLD_NEXT = (200, 83, 39)
LEFT = (38, 197, 230)
LEFT_TWIN = (141, 233, 97)
RIGHT = (168, 112, 232)
INK = (231, 116, 249)
MOUSE_MODE_MARK = {"cell": (74, 193, 153), "pixel": (224, 123, 184)}

PAGE = """<!doctype html><meta charset="utf-8"><title>Pixel scroll test</title>
<style>
html,body{margin:0;width:100%;height:100%;overflow:hidden;background:#f707b7}
input{position:absolute;top:5px;left:8px;width:125px;height:22px}
</style>
<input id="field" autocomplete="off" aria-label="Retained test value">
<script>
window.documentId = crypto.randomUUID();
window.pointerLog = [];
document.addEventListener('pointerdown', event => window.pointerLog.push({
  point:[event.clientX,event.clientY], target:event.target.id, trusted:event.isTrusted
}));
</script>
"""


def prepare(case, program):
    case.mkdir(parents=True, exist_ok=True)
    launch = json.dumps([str(item) for item in program])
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
laztty.keymap.set('<F9>', laztty.action.SplitPane({{ direction: 'Right' }}))
"""
    (case / "laztty.ts").write_text(config, encoding="utf-8")


def write_history(console, pane):
    markers = (
        {0: OLD, 1: OLD_NEXT, HISTORY + ANCHOR[0]: LEFT, HISTORY + ANCHOR[0] + 1: LEFT_TWIN}
        if pane == "left" else {HISTORY + ANCHOR[0]: RIGHT}
    )
    output = ["\x1b[?25l\x1b[2J\x1b[H"]
    for line in range(HISTORY + ROWS):
        color = markers.get(line)
        if color:
            rgb = ";".join(str(channel) for channel in color)
            output.extend((f"\x1b[48;2;{rgb}m", " " * 4, "\x1b[0m"))
        if pane == "left" and line == HISTORY + ANCHOR[0]:
            rgb = ";".join(str(channel) for channel in INK)
            output.extend(("\x1b[29G", f"\x1b[38;2;{rgb}mHHH\x1b[0m"))
        if line + 1 != HISTORY + ROWS:
            output.append("\r\n")
    console.send("".join(output))


def record_console_input(directory):
    kernel = ct.WinDLL("kernel32", use_last_error=True)
    std_handle = api(kernel, "GetStdHandle", wt.HANDLE, wt.DWORD)
    set_mode = api(kernel, "SetConsoleMode", wt.BOOL, wt.HANDLE, wt.DWORD)
    read = api(kernel, "ReadConsoleW", wt.BOOL, wt.HANDLE, wt.LPWSTR, wt.DWORD,
               ct.POINTER(wt.DWORD), ct.c_void_p)
    handle = std_handle(-10)
    assert set_mode(handle, 0x0200), ct.WinError(ct.get_last_error())  # ENABLE_VIRTUAL_TERMINAL_INPUT

    def collect():
        received = ""
        buffer = ct.create_unicode_buffer(128)
        count = wt.DWORD()
        try:
            while True:
                assert read(handle, buffer, len(buffer), ct.byref(count), None), ct.WinError(ct.get_last_error())
                if not count.value:
                    break
                received += buffer[:count.value]
                write_json(directory / "mouse-input.json", {"received": received})
        except (AssertionError, OSError):
            (directory / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")

    threading.Thread(target=collect, daemon=True).start()


def child(case):
    directory = claim_pane(case)
    try:
        console = Console()
        write_history(console, directory.name)
        client = Client() if directory.name == "left" else None
        try:
            instance = None
            if client:
                client.send({"op": "register", "kind": "dir", "root": str(case / "ui"), "entry": "form.html"})
                reply = client.reply()
                assert reply["ok"], reply
                instance = reply["instance"]
            write_json(directory / "ready.json", {"ready": True})
            path = directory / "command.json"
            while True:
                deadline = time.monotonic() + 40
                while not path.is_file():
                    assert time.monotonic() < deadline
                    time.sleep(0.01)
                params = read_json(path)
                path.unlink()
                action = params["action"]
                if action == "mount":
                    row, col = params["cell"]
                    console.send(cup(row, col) + f"\x1b_Omount;n={instance},r={VIEW_ROWS},c={VIEW_COLS}\x1b\\")
                elif action == "append":
                    console.send("\x1b[999;1H" + "\r\n" * params["rows"])
                elif action == "reset-history":
                    console.send("\x1b[3J")
                    write_history(console, directory.name)
                elif action == "mouse-mode":
                    mode = params["mode"]
                    if mode == "cell":
                        record_console_input(directory)
                        console.send("\x1b[?1049h\x1b[?1000h\x1b[?1006h")
                    else:
                        assert mode == "pixel"
                        console.send("\x1b[?1006l\x1b[?1016h")
                    console.send(mark(0, 0, MOUSE_MODE_MARK[mode], 4))
                elif action == "unmount":
                    console.send(f"\x1b_Ounmount;n={instance}\x1b\\")
                else:
                    raise AssertionError(action)
                write_json(directory / "reply.json", {"action": action})
        finally:
            if client:
                client.close()
    except Exception:
        (directory / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


def pointer_devices():
    class PointerDevice(ct.Structure):
        _fields_ = [
            ("orientation", wt.DWORD), ("device", wt.HANDLE), ("kind", wt.UINT), ("monitor", wt.HANDLE),
            ("cursor", wt.ULONG), ("contacts", wt.USHORT), ("product", wt.WCHAR * 520),
        ]

    user = ct.WinDLL("user32", use_last_error=True)
    devices = api(user, "GetPointerDevices", wt.BOOL, ct.POINTER(wt.UINT), ct.POINTER(PointerDevice))
    count = wt.UINT()
    if not devices(ct.byref(count), None):
        return {"get_pointer_devices_error": ct.get_last_error()}
    inventory = (PointerDevice * count.value)()
    if count.value and not devices(ct.byref(count), inventory):
        return {"get_pointer_devices_error": ct.get_last_error()}
    system_metric = api(user, "GetSystemMetrics", ct.c_int, ct.c_int)
    return {
        "pointer_devices": count.value,
        "touchpad_digitizers": sum(device.kind == 4 for device in inventory[:count.value]),
        "mouse_present": bool(system_metric(19)),
    }


def modified_wheel(window, point, delta, virtual_key, side_key, flag):
    user = ct.WinDLL("user32", use_last_error=True)
    keys_type = ct.c_ubyte * 256
    get_keys = api(user, "GetKeyboardState", wt.BOOL, ct.POINTER(ct.c_ubyte))
    set_keys = api(user, "SetKeyboardState", wt.BOOL, ct.POINTER(ct.c_ubyte))

    def send():
        msg = wt.MSG()
        peek(ct.byref(msg), None, 0, 0, 0)
        caller = current_thread()
        assert attach_thread(caller, window.thread, True), ct.WinError(ct.get_last_error())
        try:
            saved = keys_type()
            assert get_keys(saved), ct.WinError(ct.get_last_error())
            scan = map_key(virtual_key, 0)
            keys = keys_type.from_buffer_copy(saved)
            keys[virtual_key] |= 0x80
            keys[side_key] |= 0x80
            assert set_keys(keys), ct.WinError(ct.get_last_error())
            try:
                window.message(0x0100, virtual_key, 1 | scan << 16)
                return window.wheel_delta(point, delta, flag)
            finally:
                assert set_keys(saved), ct.WinError(ct.get_last_error())
                window.message(0x0101, virtual_key, 1 | scan << 16 | 3 << 30)
        finally:
            attach_thread(caller, window.thread, False)

    return window.on_private_desktop(send)


class Scroll:
    def __init__(self, window, case, port, report):
        self.window, self.case, self.port, self.report = window, case, port, report
        self.browser = None
        self.last = None

    def file(self, pane, name):
        directory = self.case / pane
        failed = directory / "child-error.txt"
        assert not failed.is_file(), failed.read_text(encoding="utf-8")
        return (directory / name).is_file()

    def command(self, action, *, pane="left", **params):
        directory = self.case / pane
        write_json(directory / "command.json", {"action": action, **params})
        self.window.until(lambda: self.file(pane, "reply.json"), action)
        reply = directory / "reply.json"
        assert read_json(reply) == {"action": action}
        reply.unlink()

    def wheel(self, where, delta, flags=0):
        self.report["wheel"].append({
            "point_px": where, "delta": delta, "flags": flags, "messages": self.window.wheel_delta(where, delta, flags),
        })

    def positions(self, name, expected):
        def matches():
            self.last = frame = self.window.capture()
            observed = {key: color_bounds(frame, color) for key, (color, _) in expected.items()}
            self.report["frames"][name] = {
                "client_px": frame.size,
                "colors_rgb": {key: color for key, (color, _) in expected.items()},
                "observed_px": observed, "expected_px": {key: choices for key, (_, choices) in expected.items()},
                "screenshot": f"{name}.png",
            }
            if all(observed[key] in choices for key, (_, choices) in expected.items()):
                return frame
            return None

        try:
            frame = self.window.until(matches, name, 5)
        except AssertionError:
            if self.last:
                self.last.save(self.case / f"{name}.png")
            raise
        frame.save(self.case / f"{name}.png")
        print(name, self.report["frames"][name]["observed_px"], flush=True)
        return self.report["frames"][name]["observed_px"]

    def band(self, row, *, x=0, offset=0):
        top = row * self.ch + offset
        if top + self.ch <= 0 or top >= self.body:
            return None
        return x, max(top, 0), x + self.cw * 4, min(top + self.ch, self.body)

    def view(self, row, offset):
        top = row * self.ch + offset
        extent = VIEW_ROWS * self.ch
        if top + extent <= 0 or top >= self.body:
            return None
        left = ANCHOR[1] * self.cw
        return left, max(top, 0), left + VIEW_COLS * self.cw, min(top + extent, self.body)

    def glyph(self, row, offset):
        delta = (row - ANCHOR[0]) * self.ch + offset
        left, top, right, bottom = self.ink
        first, last = max(top, -delta), min(bottom, self.body - delta)
        if first >= last:
            return None
        if first == top and last == bottom:
            return left, top + delta, right, bottom + delta
        clipped = self.ink_capture.crop((left, first, right, last))
        part = color_bounds(clipped, INK)
        return None if part is None else (
            left + part[0], first + delta + part[1], left + part[2], first + delta + part[3],
        )

    def verify_offset(self, name, row, expected):
        # With an odd cell height the renderer can sample either adjacent physical
        # pixel at a half-row. Form placement and the terminal band must agree.
        low, high = math.floor(expected), math.ceil(expected)
        choices = sorted({low, high})
        geometry = self.positions(name, {
            "anchor": (LEFT, [self.band(row, offset=offset) for offset in choices]),
            "following": (LEFT_TWIN, [self.band(row + 1, offset=offset) for offset in choices]),
            "glyph": (INK, [self.glyph(row, offset) for offset in choices]),
            "form": (FORM, [self.view(row, offset) for offset in choices]),
        })
        valid = {
            offset for offset in choices if geometry["anchor"] == self.band(row, offset=offset)
            and geometry["following"] == self.band(row + 1, offset=offset)
            and geometry["glyph"] == self.glyph(row, offset)
            and geometry["form"] == self.view(row, offset)
        }
        assert len(valid) == 1, (name, geometry, choices)
        offset = valid.pop()
        self.report["frames"][name]["measured_offset_px"] = offset
        return offset

    def settled(self):
        time.sleep(0.2)

    def click(self, name, origin, host, *, field=False):
        state = self.browser.state()
        count = len(state["events"])
        messages = self.window.click(host)
        self.window.until(lambda: len(self.browser.state()["events"]) > count, name)
        after = self.browser.state()
        events = after["events"][count:]
        expected = [(p - o) / state["dpr"] for p, o in zip(host, origin, strict=True)]
        assert len(events) == 1 and events[0]["trusted"], (name, events)
        assert all(abs(a - b) <= 1 for a, b in zip(events[0]["point"], expected, strict=True)), (name, events, expected)
        if field:
            assert events[0]["target"] == after["active"] == "field", after
        self.report["clicks"][name] = {
            "host_px": host, "unclipped_origin_px": origin, "device_pixel_ratio": state["dpr"],
            "expected_dom_px": expected, "event": events[0], "messages": messages,
        }

    def start(self, bundle):
        self.window.until(lambda: self.file("left", "ready.json"), "left ConPTY output")
        self.report["loaded_modules"] = verify_loaded_bundle(self.window.process.pid, bundle)
        ruler = self.window.until(lambda: color_bounds(self.window.capture(), LEFT), "cell ruler")
        self.cw, self.ch = ruler[2] // 4, ruler[3] - ruler[1]
        width, self.body = self.window.client_size()
        assert (width, self.body) == (self.cw * COLS, self.ch * ROWS), (ruler, width, self.body)
        assert ruler == self.band(ANCHOR[0])
        def glyph_image():
            image = self.window.capture()
            return image if color_bounds(image, INK) else None

        self.ink_capture = self.window.until(glyph_image, "terminal glyphs")
        self.ink = color_bounds(self.ink_capture, INK)
        assert 28 * self.cw <= self.ink[0] < self.ink[2] <= 31 * self.cw
        assert ruler[1] <= self.ink[1] < self.ink[3] <= ruler[3]
        self.report["cell_px"] = (self.cw, self.ch)
        self.wheel_point = (2 * self.cw, 9 * self.ch)
        self.command("mount", cell=ANCHOR)
        self.verify_offset("live", ANCHOR[0], 0)
        endpoints = self.window.until(lambda: page_endpoints(self.port), "WebView2 page")
        assert len(endpoints) == 1
        self.browser = Devtools(next(iter(endpoints)), self.port)
        self.base = self.window.until(
            lambda: (state := self.browser.state()).get("document_id") and state,
            "ready page",
        )
        self.window.focus_terminal()

    def partial(self):
        row, col = ANCHOR
        half = self.ch / 2
        self.wheel(self.wheel_point, 20)
        offset = self.verify_offset("wheel-up-20", row, half)
        dpr = self.base["dpr"]
        origin = (col * self.cw, row * self.ch + offset)
        point = (origin[0] + round(24 * dpr), origin[1] + round(13 * dpr))
        self.click("shifted-field", origin, point, field=True)
        self.browser.call("Input.insertText", text=VALUE)
        self.window.until(lambda: self.browser.state()["value"] == VALUE, "field value")
        self.wheel(self.wheel_point, 20)
        self.verify_offset("wheel-up-20-twice", row, self.ch)
        self.wheel(self.wheel_point, -20)
        self.verify_offset("reverse-20", row, half)
        self.wheel(self.wheel_point, -60)
        self.verify_offset("clamp-live", row, 0)
        self.wheel(self.wheel_point, -20)
        self.settled()
        self.verify_offset("beyond-live", row, 0)
        self.wheel(self.wheel_point, 20)
        self.verify_offset("away-from-live", row, half)
        self.wheel(self.wheel_point, -20)
        self.verify_offset("back-to-live", row, 0)
        self.wheel(self.wheel_point, 120)
        self.verify_offset("full-notch", row, 3 * self.ch)
        self.wheel(self.wheel_point, -120)
        self.verify_offset("full-notch-reversed", row, 0)

    def boundaries(self):
        self.wheel(self.wheel_point, 2400)
        self.positions("oldest-clamp", {
            "oldest": (OLD, [self.band(0)]), "next": (OLD_NEXT, [self.band(1)]), "form": (FORM, [None]),
        })
        self.wheel(self.wheel_point, 20)
        self.settled()
        self.positions("beyond-oldest", {
            "oldest": (OLD, [self.band(0)]), "next": (OLD_NEXT, [self.band(1)]), "form": (FORM, [None]),
        })
        self.wheel(self.wheel_point, -20)
        half = self.ch / 2
        choices = [-math.floor(half), -math.ceil(half)]
        self.positions("away-from-oldest", {
            "oldest": (OLD, [self.band(0, offset=offset) for offset in choices]),
            "next": (OLD_NEXT, [self.band(1, offset=offset) for offset in choices]),
        })
        self.wheel(self.wheel_point, -2400)
        self.verify_offset("oldest-to-live", ANCHOR[0], 0)

    def clipping(self):
        self.command("append", rows=ANCHOR[0] + 1)
        self.verify_offset("one-line-above-the-window", -1, 0)
        self.wheel(self.wheel_point, 20)
        offset = self.verify_offset("partially-trimmed-at-top", -1, self.ch / 2)
        origin = (ANCHOR[1] * self.cw, offset - self.ch)
        self.click("clipped-page-offset", origin, (origin[0] + self.cw * 3, 4))
        state = self.browser.state()
        assert state["document_id"] == self.base["document_id"] and state["value"] == VALUE, state
        self.report["retained_after_clip"] = {"document": state["document_id"], "value": state["value"]}
        self.wheel(self.wheel_point, -20)
        self.verify_offset("clipped-to-live", -1, 0)
        self.command("unmount")
        self.window.until(lambda: not page_endpoints(self.port), "unmounted page")

    def split(self):
        self.window.click((self.cw, self.ch * (ROWS - 1)))
        self.window.focus_terminal()
        self.window.key(0x78)
        self.window.until(lambda: self.file("right", "ready.json"), "right ConPTY after F9")
        right = self.window.until(lambda: color_bounds(self.window.capture(), RIGHT), "right-hand row")
        right_x, right_y = right[:2]
        assert right == self.band(ANCHOR[0], x=32 * self.cw)
        # Seed the resized left grid with the same history length as the new right session.
        self.command("reset-history")
        self.report["pane_origins_px"] = [0, right_x]
        left_y = ANCHOR[0] * self.ch
        point_right = (right_x + self.cw * 2, self.wheel_point[1])
        self.command("mount", cell=ANCHOR)

        def inactive_row_color():
            frame = self.window.capture()
            color = frame.getpixel((self.cw * 2, left_y + self.ch // 2))
            # The renderer adjusts inactive-pane colors. Calibrate the sample only
            # when its full bounds match the four intended cells.
            return color if color_bounds(frame, color) == self.band(ANCHOR[0]) else None

        left_color = self.window.until(inactive_row_color, "inactive left marker")

        def pair(stage, lhs, rhs):
            def bounds(x, y, offsets):
                return [(x, y + offset, x + 4 * self.cw, y + offset + self.ch) for offset in offsets]

            observed = self.positions(stage, {
                "left": (left_color, bounds(0, left_y, lhs)), "right": (RIGHT, bounds(right_x, right_y, rhs)),
                "form": (FORM, [self.view(ANCHOR[0], offset) for offset in lhs]),
            })
            assert observed["left"][1] == observed["form"][1], (stage, observed)
            return observed

        quarter = self.ch / 4
        choices = [math.floor(quarter), math.ceil(quarter)]
        pair("split-live", [0], [0])
        self.wheel(self.wheel_point, 10)
        left_first = pair("split-inactive-left-quarter", choices, [0])["left"][1] - left_y
        self.wheel(point_right, 10)
        right_first = pair("split-active-right-quarter", [left_first], choices)["right"][1] - right_y
        self.wheel(self.wheel_point, 10)
        halves = [math.floor(self.ch / 2), math.ceil(self.ch / 2)]
        pair("split-inactive-left-half", halves, [right_first])
        self.wheel(self.wheel_point, -20)
        pair("split-left-reversed", [0], [right_first])
        self.wheel(point_right, -10)
        pair("split-right-reversed", [0], [0])


def private_window(bundle, case, desktop):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    window = PrivateWindow(Path(bundle["laztty.exe"]["path"]), case, port, desktop)
    return window, port


def geometry(bundle, case, desktop, report):
    prepare(case, [sys.executable, SCRIPT, "--child", case])
    for name in ("left", "right", "ui"):
        (case / name).mkdir()
    (case / "ui" / "form.html").write_text(PAGE, encoding="utf-8")
    window, port = private_window(bundle, case, desktop)
    check = Scroll(window, case, port, report)
    try:
        check.start(bundle)
        check.partial()
        check.boundaries()
        check.clipping()
        check.split()
    finally:
        if check.browser:
            check.browser.wire.close()
        report["terminal_exit"] = window.close()
    assert report["terminal_exit"] == 0


def mouse_probe(bundle, case, desktop, report):
    prepare(case, [sys.executable, SCRIPT, "--child", case])
    for name in ("left", "right", "ui"):
        (case / name).mkdir()
    (case / "ui" / "form.html").write_text(PAGE, encoding="utf-8")
    window, port = private_window(bundle, case, desktop)
    check = Scroll(window, case, port, report)
    result = case / "right" / "mouse-input.json"

    def read_input():
        return read_json(result)["received"] if result.is_file() else ""

    try:
        window.until(lambda: check.file("left", "ready.json"), "left session")
        report["loaded_modules"] = verify_loaded_bundle(window.process.pid, bundle)
        window.focus_terminal()
        window.key(0x78)
        window.until(lambda: check.file("right", "ready.json"), "right session")
        ruler = window.until(lambda: color_bounds(window.capture(), RIGHT), "right terminal ruler")
        cw, ch = (ruler[2] - ruler[0]) // 4, ruler[3] - ruler[1]
        origin_x = ruler[0]
        point = (origin_x + 3 * cw + 2, 2 * ch + 5)
        points = [point, (point[0] + 1, point[1] + 2)]
        assert cw > 3 and ch > 7  # Both positions lie in the same terminal cell.
        report["mouse_probe"] = {
            "pane_origin_px": [origin_x, 0], "cell_px": [cw, ch], "points_px": points,
            "reader": "ReadConsoleW with ENABLE_VIRTUAL_TERMINAL_INPUT", "modes": {},
        }

        def check_click(mode, at, packets):
            previous = read_input()
            # Pinned Ghostty reports one-based cell coordinates and raw pixel coordinates.
            x, y = (4, 3) if mode == "cell" else (at[0] - origin_x, at[1])
            expected = f"\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m"
            messages = window.click(at)
            observed = {"point_px": at, "expected": expected, "messages": messages}
            packets.append(observed)

            def received():
                check.file("right", "mouse-input.json")
                observed["received"] = read_input()[len(previous):]
                return observed["received"] == expected

            window.until(received, f"SGR {mode} press and release", 3)

        for mode, color in MOUSE_MODE_MARK.items():
            check.command("mouse-mode", pane="right", mode=mode)
            check.positions(f"input-{mode}", {"marker": (color, [(origin_x, 0, origin_x + cw * 4, ch)])})
            packets = report["mouse_probe"]["modes"][mode] = []
            for at in points:
                check_click(mode, at, packets)
    finally:
        report["terminal_exit"] = window.close()
    assert report["terminal_exit"] == 0


def nvim_check(bundle, case, desktop, report):
    nvim = shutil.which("nvim")
    assert nvim, "Install Neovim to run the TUI wheel check"
    pipe = rf"\\.\pipe\laztty-scroll-{uuid4().hex}"
    setup, document = case / "setup.vim", case / "rows.txt"
    prepare(case, [nvim, "-u", "NONE", "-i", "NONE", "-n", "--listen", pipe, "-S", setup, document])
    setup.write_text(
        "set mouse= guicursor=a:blinkon0\nnormal! 120Gzz\ncall writefile(['ready'], 'ready.txt')\n",
        encoding="utf-8",
    )
    document.write_text("\n".join(f"Neovim row {n:03d}" for n in range(1, 301)) + "\n", encoding="utf-8")
    window, _port = private_window(bundle, case, desktop)

    def expr(expression):
        return subprocess.run(
            [nvim, "--headless", "--server", pipe, "--remote-expr", expression],
            capture_output=True, text=True, check=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW,
        ).stdout.strip()

    def row():
        return int(expr("line('.')"))

    def wheel(name, delta, expected, *, stable=False, shift=False):
        before = window.capture() if stable else None
        point = (80, 80)
        messages = (modified_wheel(window, point, delta, 0x10, 0xA0, 0x0004)
                    if shift else window.wheel_delta(point, delta))
        if stable:
            time.sleep(0.2)
        else:
            window.until(lambda: row() == expected, f"Neovim {name}")
        actual = row()
        report["wheel"][name] = {
            "delta": delta, "flags": 0x0004 if shift else 0, "messages": messages,
            "expected_row": expected, "row": actual,
        }
        assert actual == expected
        if before is not None:
            after = window.capture()
            identical = ImageChops.difference(before, after).getbbox() is None
            before_path, after_path = f"{name}-before.png", f"{name}-after.png"
            before.save(case / before_path)
            after.save(case / after_path)
            report["wheel"][name].update(same_alt_viewport=identical, screenshots=[before_path, after_path])
            assert identical, name

    try:
        window.until(lambda: (case / "ready.txt").is_file(), "standalone Neovim")
        report["loaded_modules"] = verify_loaded_bundle(window.process.pid, bundle)
        window.focus_terminal()
        assert row() == 120
        wheel("half-before-alt-arrow", -60, 120, stable=True)
        wheel("alt-arrow-three-lines", -60, 123)
        wheel("alt-arrow-reverse", 120, 120)
        wheel("shift-keeps-alt-cursor", -120, 120, stable=True, shift=True)
        expr("execute('set mouse=a')")
        expr("execute('nnoremap <ScrollWheelDown> 7j')")
        expr("execute('nnoremap <ScrollWheelUp> 7k')")
        time.sleep(0.2)
        window.capture().save(case / "nvim-before.png")
        wheel("half-before-mouse-packet", -60, 120, stable=True)
        wheel("one-mapped-mouse-packet", -60, 127)
        window.capture().save(case / "nvim-mapped.png")
        wheel("mapped-mouse-reverse", 120, 120)
        width = int(expr("&columns"))
        # VK_CONTROL, VK_LCONTROL and MK_CONTROL.
        messages = modified_wheel(window, (80, 80), 120, 0x11, 0xA2, 0x0008)
        window.until(lambda: int(expr("&columns")) < width, "Ctrl+wheel enlarges cells")
        zoomed = int(expr("&columns"))
        assert row() == 120
        modified_wheel(window, (80, 80), -120, 0x11, 0xA2, 0x0008)
        window.until(lambda: int(expr("&columns")) == width, "reverse Ctrl+wheel restores cells")
        assert row() == 120
        report["ctrl_zoom"] = {
            "columns": [width, zoomed, int(expr("&columns"))], "cursor_row": row(), "wheel_messages": messages,
            "modifiers": "attached private keyboard-state queue and MK_CONTROL",
        }
    finally:
        report["terminal_exit"] = window.close()
    assert report["terminal_exit"] == 0


def main():
    if not __debug__:
        raise SystemExit("Run the pixel scroll check without PYTHONOPTIMIZE or -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path, nargs="?")
    parser.add_argument("--case", choices=["geometry", "tui", "mouse"])
    parser.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.child:
        child(args.child)
        return 0
    if not args.bin_dir:
        parser.error("specify the production Windows binary directory")

    assert thread_dpi(ct.c_void_p(-4)), ct.WinError(ct.get_last_error())
    bundle = fingerprint_bundle(args.bin_dir.resolve(strict=True))
    case = EVIDENCE / f"run-{uuid4().hex}"
    case.mkdir(parents=True)
    desktop = input_desktop_name()
    report = {
        "passed": False, "binaries": bundle, "windows_build": sys.getwindowsversion().build,
        "input_desktop_before": desktop, "input_devices": pointer_devices(),
        "input_provenance": "signed wheel and pointer messages to owned HWND on private Win32 desktop", "cases": {},
    }
    try:
        operations = {"geometry": geometry, "tui": nvim_check, "mouse": mouse_probe}
        for name in (args.case,) if args.case else ("geometry", "tui"):
            check = report["cases"][name] = {"passed": False, "frames": {}, "wheel": [] if name == "geometry" else {},
                                             "clicks": {}}
            try:
                operations[name](bundle, case / name, desktop, check)
                check["passed"] = True
            except Exception:  # noqa: BLE001 - the other case still needs a result.
                check["error"] = traceback.format_exc()
                print(check["error"], file=sys.stderr)
    finally:
        report["input_desktop_after"] = input_desktop_name()
        report["passed"] = all(check["passed"] for check in report["cases"].values()) and (
            report["input_desktop_after"] == desktop
        )
        result = case / "result.json"
        write_json(result, report)
        print(result, flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
