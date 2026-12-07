# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Check WebView and terminal cell layering in a private Windows desktop."""

import argparse
import ctypes as ct
import json
import socket
import sys
import time
import traceback
from pathlib import Path
from uuid import uuid4

from check_webview_instances_windows import Client
from check_webview_private_windows import PrivateWindow, input_desktop_name, thread_dpi
from check_webview_surface_windows import (
    GRID,
    TERMINAL_BG,
    Console,
    Devtools,
    color_bounds,
    cup,
    mark,
    page_endpoints,
    write_json,
)
from PIL import Image, ImageChops
from webview_test_artifacts import fingerprint_bundle, verify_loaded_bundle

SCRIPT = Path(__file__).resolve()
EVIDENCE = SCRIPT.parents[1] / "target" / "measurements" / "webview-composition-windows"
WIDTH, HEIGHT = 54, 18
ROW, COL, ROWS = 3, 3, 8
LANE_COLS, SAMPLE_ROWS = 7, 5
LANES = ("blank", "foreground", "explicit", "explicit_default")
COLS = LANE_COLS * len(LANES)
HTML = (247, 7, 183)
FG = (251, 197, 40)
EXPLICIT = (49, 169, 118)
REPAINTED = (74, 122, 232)
REPAINT_MARK = (230, 172, 62)
RESET_MARK = (152, 106, 232)
INPUT = "端末合成"
PAGE = """<!doctype html>
<meta charset="utf-8"><title>Laztty WebView composition</title>
<style>
html, body { margin:0; width:100%; height:100%; overflow:hidden; background:transparent; }
body::before {
  content:""; position:absolute; inset:0; background:#f707b7; pointer-events:none;
  clip-path:polygon(0 0, 100% 0, 100% calc(100% - 20px), calc(100% - 20px) calc(100% - 20px),
                    calc(100% - 20px) 100%, 0 100%);
}
input { position:absolute; bottom:12px; left:12px; width:146px; height:26px; }
</style>
<input id="field" autocomplete="off" aria-label="Composition check">
<script>
window.documentId = crypto.randomUUID();
window.pointerLog = [];
for (const name of ['pointerdown', 'wheel']) {
  document.addEventListener(name, event => window.pointerLog.push({
    name, point:[event.clientX, event.clientY], trusted:event.isTrusted, target:event.target.id
  }));
}
</script>
"""


def prepare(case):
    (case / "ui").mkdir(parents=True)
    (case / "ui" / "form.html").write_text(PAGE, encoding="utf-8")
    launch = json.dumps([sys.executable, str(SCRIPT), "--child", str(case)])
    config = f"""import {{ laztty }} from 'laztty'
laztty.opt.default_prog = {launch}
laztty.opt.font = laztty.font('Consolas')
laztty.opt.font_size = 12
laztty.opt.initial_cols = {WIDTH}
laztty.opt.initial_rows = {HEIGHT}
laztty.opt.show_status_line = false
laztty.opt.start_maximized = false
laztty.opt.window_background_opacity = 1
laztty.opt.colors = {{ background: '#17283f', foreground: '#efefef' }}
"""
    (case / "laztty.ts").write_text(config, encoding="utf-8")


def rgb(prefix, color):
    return ";".join(str(value) for value in (prefix, 2, *color))


def paint(terminal, explicit, glyphs, marker):
    spaces = " " * LANE_COLS
    foreground = rgb(38, FG)
    for index in range(SAMPLE_ROWS):
        row = ROW + index
        decoration = index == SAMPLE_ROWS - 1
        style = f"4;{foreground}" if decoration else foreground
        text = spaces if decoration else glyphs
        terminal.send(
            cup(row, COL + LANE_COLS) + f"\x1b[{style}m{text}\x1b[0m"
            + f"\x1b[{rgb(48, explicit)}m{spaces}\x1b[0m"
            + f"\x1b[{rgb(48, TERMINAL_BG)}m{spaces}\x1b[0m"
        )
    terminal.send(mark(0, 0, marker, 4))


def child(case):
    terminal = Console()
    control = Client()
    try:
        terminal.send("\x1b[?25l\x1b[2J")
        paint(terminal, EXPLICIT, "MWm MWm", GRID)
        control.send({"op": "register", "kind": "dir", "root": str(case / "ui"), "entry": "form.html"})
        response = control.reply()
        assert response["ok"], response
        instance = response["instance"]
        write_json(case / "ready.json", {"registered": True})

        path = case / "command.json"
        while True:
            deadline = time.monotonic() + 30
            while not path.is_file():
                assert time.monotonic() < deadline, "Composition check stopped issuing commands"
                time.sleep(0.005)
            action = json.loads(path.read_text(encoding="utf-8"))["action"]
            path.unlink()
            if action == "mount":
                terminal.send(cup(ROW, COL) + f"\x1b_Omount;n={instance},r={ROWS},c={COLS}\x1b\\")
            elif action == "unmount":
                terminal.send(f"\x1b_Ounmount;n={instance}\x1b\\")
            elif action == "repaint":
                paint(terminal, REPAINTED, "QxX QxX", REPAINT_MARK)
            elif action == "reset":
                for row in range(ROW, ROW + SAMPLE_ROWS):
                    terminal.send(cup(row, COL) + "\x1b[0m" + " " * COLS)
                terminal.send(mark(0, 0, RESET_MARK, 4))
            else:
                raise AssertionError(action)
            write_json(case / "reply.json", {"action": action})
    finally:
        control.close()


def near_count(image, color, tolerance=3):
    diff = ImageChops.difference(image, Image.new("RGB", image.size, color))
    red, green, blue = diff.split()
    maximum = ImageChops.lighter(ImageChops.lighter(red, green), blue)
    return sum(maximum.histogram()[:tolerance + 1])


class Check:
    def __init__(self, window, case, port, report):
        self.window, self.case, self.port, self.report = window, case, port, report
        self.browser = None
        self.last = None

    def healthy(self):
        error = self.case / "child-error.txt"
        assert not error.is_file(), error.read_text(encoding="utf-8")
        return True

    def ready(self, bundle):
        self.window.until(lambda: self.healthy() and (self.case / "ready.json").is_file(), "registration")
        self.report["loaded_modules"] = verify_loaded_bundle(self.window.process.pid, bundle)
        self.ruler = self.window.until(lambda: color_bounds(self.window.capture(), GRID), "cell ruler")
        self.cw, self.ch = self.ruler[2] // 4, self.ruler[3]
        assert self.ruler == (0, 0, 4 * self.cw, self.ch)
        assert self.window.client_size() == (WIDTH * self.cw, HEIGHT * self.ch)
        self.origin = (COL * self.cw, ROW * self.ch)
        self.report["cell_px"] = (self.cw, self.ch)
        right, bottom = (COL + COLS) * self.cw, (ROW + ROWS) * self.ch
        self.report["page_px"] = (*self.origin, right, bottom)
        self.hole = (right - 4, bottom - 4)
        self.report["transparent_hole_px"] = self.hole
        self.lane_px = self.cw * LANE_COLS * self.ch * SAMPLE_ROWS

    def command(self, action):
        write_json(self.case / "command.json", {"action": action})
        reply = self.case / "reply.json"
        self.window.until(lambda: self.healthy() and reply.is_file(), action)
        assert json.loads(reply.read_text(encoding="utf-8")) == {"action": action}
        reply.unlink()

    def rect(self, lane):
        x, y = self.origin
        width = self.cw * LANE_COLS
        left = x + LANES.index(lane) * width
        return left, y, left + width, y + self.ch * SAMPLE_ROWS

    def counts(self, frame):
        colors = {"html": HTML, "default": TERMINAL_BG, "explicit": EXPLICIT, "repainted": REPAINTED, "glyph": FG}
        counts = {}
        for lane in LANES:
            crop = frame.crop(self.rect(lane))
            counts[lane] = {
                key: near_count(crop, color, tolerance=8 if key == "glyph" else 3)
                for key, color in colors.items()
            }
        left, top, right, bottom = self.rect("foreground")
        counts["underline_pixels"] = near_count(frame.crop((left, bottom - self.ch, right, bottom)), FG, tolerance=8)
        counts["glyph_pixels"] = near_count(frame.crop((left, top, right, bottom - self.ch)), FG, tolerance=8)
        return counts

    def stage(self, name, *, mounted, color="explicit", painted=True, marker=GRID):
        blank_key = "html" if mounted else "default"

        def find():
            self.last = frame = self.window.capture()
            counts = self.counts(frame)
            transparent = frame.getpixel(self.hole)
            self.report["stages"][name] = {
                "counts": counts, "screenshot": f"{name}.png", "transparent_hole_rgb": transparent,
            }
            if color_bounds(frame, marker) != self.ruler or any(
                abs(a - b) > 3 for a, b in zip(transparent, TERMINAL_BG, strict=True)
            ):
                return None
            if not painted:
                return frame if all(counts[lane][blank_key] == self.lane_px for lane in LANES) else None
            match = (
                counts["blank"][blank_key] == self.lane_px
                and counts["foreground"][blank_key] > self.lane_px // 2
                and (not mounted or counts["foreground"]["default"] == 0)
                and counts["glyph_pixels"] > 30 and counts["underline_pixels"] > 8
                and counts["explicit"][color] == self.lane_px
                and counts["explicit_default"]["default"] == self.lane_px
            )
            return frame if match else None

        try:
            capture = self.window.until(find, name, 12)
        except AssertionError:
            if self.last:
                self.last.save(self.case / f"{name}.png")
            raise
        capture.save(self.case / f"{name}.png")
        print(name, self.report["stages"][name]["counts"], flush=True)
        return capture

    def attach(self):
        endpoints = self.window.until(lambda: page_endpoints(self.port), "WebView2 document")
        assert len(endpoints) == 1
        self.browser = Devtools(next(iter(endpoints)), self.port)
        return self.window.until(
            lambda: (state := self.browser.state()).get("document_id") and state,
            "WebView2 pointer listener",
        )

    def pointer(self, name, point, event, action, *, accepted=True):
        before = len(self.browser.state()["events"])
        messages = action()
        if accepted:
            self.window.until(lambda: len(self.browser.state()["events"]) > before, name, 5)
        time.sleep(0.15)
        state = self.browser.state()
        events = state["events"][before:]
        self.report["pointer"][name] = {"host_px": point, "host_messages": messages, "events": events}
        if not accepted:
            assert not events, (name, events)
            return state
        assert len(events) == 1 and events[0]["name"] == event and events[0]["trusted"], (name, events)
        expected = [(pixel - offset) / state["dpr"] for pixel, offset in zip(point, self.origin, strict=True)]
        assert all(abs(a - b) <= 1 for a, b in zip(events[0]["point"], expected, strict=True)), (events, expected)
        self.report["pointer"][name]["expected_dom_px"] = expected
        return state

    def input(self):
        initial = self.attach()
        self.window.focus_terminal()
        left, top, _, _ = self.rect("explicit_default")
        masked = left + self.cw, top + self.ch
        self.pointer("wheel-before-focus", masked, "wheel", lambda: self.window.wheel(masked, 1), accepted=False)
        self.pointer("click-through-explicit-default", masked, "pointerdown", lambda: self.window.click(masked))
        self.pointer("wheel-with-focus", masked, "wheel", lambda: self.window.wheel(masked, -1))
        left, top, _, _ = self.rect("explicit")
        colored = left + self.cw, top + self.ch
        self.pointer("click-through-explicit-color", colored, "pointerdown", lambda: self.window.click(colored))

        point = self.browser.call(
            "Runtime.evaluate",
            expression="(() => { const r = document.querySelector('input').getBoundingClientRect(); "
            "return [r.left + r.width/2, r.top + r.height/2]; })()",
            returnByValue=True,
        )["result"]["value"]
        field = tuple(offset + round(position * initial["dpr"]) for offset, position in zip(self.origin, point, strict=True))
        state = self.pointer("click-field", field, "pointerdown", lambda: self.window.click(field))
        assert state["active"] == "field" and state["events"][-1]["target"] == "field", state
        self.browser.call("Input.insertText", text=INPUT)
        self.window.until(lambda: self.browser.state()["value"] == INPUT, "WebView2 field value")
        return initial["document_id"]

    def run(self, bundle):
        self.ready(bundle)
        self.stage("01-terminal-baseline", mounted=False)
        self.command("mount")
        initial = self.stage("02-html-behind-terminal", mounted=True)
        document = self.input()
        self.command("repaint")
        repainted = self.stage("03-terminal-redraw", mounted=True, color="repainted", marker=REPAINT_MARK)
        foreground = self.rect("foreground")
        assert ImageChops.difference(initial.crop(foreground), repainted.crop(foreground)).getbbox()
        self.command("reset")
        self.stage("04-default-reset-reveals-html", mounted=True, painted=False, marker=RESET_MARK)
        state = self.browser.state()
        assert state["document_id"] == document and state["value"] == INPUT, state
        assert [event["name"] for event in state["events"]] == ["pointerdown", "wheel", "pointerdown", "pointerdown"]
        self.report["retained_after_redraw"] = {"document_id": document, "value": state["value"]}
        self.command("unmount")
        self.stage("05-unmount-restores-terminal-background", mounted=False, painted=False, marker=RESET_MARK)
        self.window.until(lambda: not page_endpoints(self.port), "formerly mounted DOM destroyed")


def run(case, bundle, report):
    prepare(case)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    window = PrivateWindow(Path(bundle["laztty.exe"]["path"]), case, port, report["input_desktop_before"])
    check = Check(window, case, port, report)
    try:
        check.run(bundle)
    finally:
        if check.browser:
            check.browser.wire.close()
        report["terminal_exit"] = window.close()
    assert report["terminal_exit"] == 0


def main():
    if not __debug__:
        raise SystemExit("Run the WebView GUI check without PYTHONOPTIMIZE or -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path, nargs="?")
    parser.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.child:
        try:
            child(args.child)
        except Exception:
            (args.child / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
            raise
        return 0
    if not args.bin_dir:
        parser.error("specify the production Windows binary directory")

    assert thread_dpi(ct.c_void_p(-4)), ct.WinError(ct.get_last_error())
    bundle = fingerprint_bundle(args.bin_dir.resolve(strict=True))
    case = EVIDENCE / f"run-{uuid4().hex}"
    report = {
        "passed": False, "binaries": bundle, "windows_build": sys.getwindowsversion().build,
        "input_desktop_before": input_desktop_name(), "stages": {}, "pointer": {},
    }
    try:
        run(case, bundle, report)
        report["passed"] = True
    except Exception:
        report["error"] = traceback.format_exc()
        raise
    finally:
        report["input_desktop_after"] = input_desktop_name()
        report["passed"] = report["passed"] and report["input_desktop_before"] == report["input_desktop_after"]
        result = case / "result.json"
        write_json(result, report)
        print(result, flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
