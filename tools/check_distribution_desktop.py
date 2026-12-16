# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Verify native scrollback, WebView input and pane input routing using a Windows ZIP."""

import argparse
from contextlib import ExitStack
import ctypes as ct
import json
from pathlib import Path
import shutil
import socket
import sys
from tempfile import TemporaryDirectory
import time
import traceback
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, build_opener
from uuid import uuid4

from PIL import ImageChops
from websocket import create_connection

from distribution_desktop import fixture, pane_input
from distribution_desktop.bundle import RUNTIME, extract, loaded_runtime, sha256, verify_archive
from distribution_desktop.window import (
    PrivateWindow, bounds, check, child_processes, client_area_animations, enable_client_area_animations,
    input_desktop_name, private_webviews, reap, set_thread_dpi, webview2_runner_policy,
)

ENTRY = Path(__file__).resolve()
CARD_INSET_DIP = 14
SIDEBAR_COLS = 24


def observe(frame, colors):
    return {layer: bounds(frame, color) for layer, color in colors.items()}


def translated(rect, offset, clip_y):
    left, top, right, bottom = rect
    top, bottom = max(clip_y[0], top + offset), min(clip_y[1], bottom + offset)
    return (left, top, right, bottom) if top < bottom else None


class WebView:
    def __init__(self, window, port):
        loopback = f"127.0.0.1:{port}"
        opener = build_opener(ProxyHandler({}))
        last_response = None

        def endpoint():
            nonlocal last_response
            try:
                with opener.open(f"http://{loopback}/json/list", timeout=0.4) as response:
                    pages = json.load(response)
            except OSError as error:
                last_response = str(error)
                return None
            last_response = [urlsplit(page.get("url", "")).path for page in pages]
            matches = [page["webSocketDebuggerUrl"] for page in pages
                       if page.get("type") == "page" and urlsplit(page["url"]).path.endswith("/scroll.html")]
            if len(matches) > 1:
                raise RuntimeError(f"Expected one WebView fixture page, observed {matches}")
            return matches[0] if matches else None

        try:
            address = window.until(endpoint, "local WebView2 debugger endpoint", timeout=20)
        except RuntimeError as error:
            raise RuntimeError(f"{error} at {loopback}. Last response: {last_response}") from error
        if not address.startswith(f"ws://{loopback}/devtools/page/"):
            raise RuntimeError(f"Expected the test page on {loopback}, got {address}")
        self.wire = create_connection(address, timeout=3, suppress_origin=True)
        self.request_id = 0

    def state(self):
        self.request_id += 1
        self.wire.send(json.dumps({
            "id": self.request_id,
            "method": "Runtime.evaluate",
            "params": {"returnByValue": True, "expression":
                       "({documentId, clicks, dpr:devicePixelRatio, viewport:[innerWidth,innerHeight], "
                       "userAgent:navigator.userAgent})"},
        }))
        while True:
            reply = json.loads(self.wire.recv())
            if reply.get("id") == self.request_id:
                value = reply.get("result", {}).get("result", {}).get("value")
                if value is None:
                    raise RuntimeError(f"Could not read the WebView fixture: {reply}")
                return value


class Motion:
    def __init__(self, window, case, output, report, *, acrylic_cards=False, sample_retries=0):
        self.window, self.case, self.output, self.report = window, case, output, report
        self.acrylic_cards = acrylic_cards
        self.sample_retries = sample_retries

    def fixture_input(self, pane, name):
        path = self.case / pane
        error = path / "child-error.txt"
        if error.is_file():
            raise RuntimeError(error.read_text(encoding="utf-8"))
        return (path / name).is_file()

    def seed(self):
        window = self.window
        window.until(lambda: self.fixture_input("left", "ready"), "left ConPTY child")
        marker = window.until(lambda: bounds(window.capture(), fixture.GRID), "rendered cell ruler")
        inset = (CARD_INSET_DIP * window.dpi() + 48) // 96 if self.acrylic_cards else 0
        cw, ch = (marker[2] - marker[0]) // 4, marker[3] - marker[1]
        sidebar_width = SIDEBAR_COLS * cw + inset
        grid_left = sidebar_width + inset
        width, height = window.size()
        if (marker != (grid_left, inset, grid_left + cw * 4, inset + ch)
                or width != fixture.COLS * cw + 2 * inset + sidebar_width
                or height != fixture.ROWS * ch + 2 * inset):
            raise RuntimeError(
                f"Unexpected grid geometry: ruler {marker}, client {width}x{height}, "
                f"inset {inset}, sidebar {sidebar_width}"
            )
        self.cell_height = ch
        self.pane_y = (inset, height - inset)
        self.point = (grid_left + cw, inset + 8 * ch)  # Terminal cells outside any WebView position.
        self.report.update(cell_px=[cw, ch], client_px=[width, height], wheel_point_px=self.point,
                           grid_clip_px=[grid_left, inset, width - inset, height - inset])
        window.focus_terminal()
        window.key(0x78)  # F9 uses the configured split-pane key binding.
        window.until(lambda: self.fixture_input("right", "ready"), "right ConPTY child")
        x = grid_left + (fixture.COLS // 2) * cw
        sibling = (x, inset, x + 4 * cw, inset + ch)
        window.until(lambda: bounds(window.capture(), fixture.COLORS["stationary_sibling"]) == sibling,
                     "right pane's stationary ruler")
        window.click(self.point)
        window.until(lambda: bounds(window.capture(), fixture.GRID) == marker, "left pane active after click")
        cell_height = self.case / "left" / "cell-height"
        temporary = cell_height.with_suffix(".tmp")
        temporary.write_text(str(ch), encoding="ascii")
        temporary.rename(cell_height)

        top = inset + fixture.MARKER_ROW * ch
        left = grid_left + fixture.VIEW_COL * cw
        kitty_left = grid_left + 8 * cw
        expected = {"cell_bg": (grid_left, top, grid_left + 2 * cw, top + ch),
                    "kitty": (kitty_left, top, kitty_left + 15, top + ch + 4),
                    "webview": (left, top, left + fixture.VIEW_COLS * cw, top + fixture.VIEW_ROWS * ch),
                    "stationary_sibling": sibling}

        def live():
            self.fixture_input("left", "ready")  # Surface a failure in the ConPTY child.
            self.live_frame = frame = window.capture()
            # The sibling's background is dimmed when this click makes the left pane active.
            colors = fixture.COLORS | {"stationary_sibling": frame.getpixel((x + cw, inset + ch // 2))}
            actual = observe(frame, colors)
            self.report["live_bounds_px"] = actual
            ink = actual["glyph"]
            if (all(actual[name] == rect for name, rect in expected.items())
                    and ink and grid_left + 13 * cw <= ink[0] < ink[2] <= grid_left + 16 * cw
                    and top <= ink[1] < ink[3] <= top + ch):
                self.colors = colors
                self.report["colors_rgb"] = colors
                return actual

        try:
            self.baseline = window.until(live, "text, cell background, Kitty image and WebView", timeout=20)
        finally:
            if hasattr(self, "live_frame"):
                self.live_frame.save(self.output / "live.png")
        self.stationary = (sibling[0] - cw, inset, width, height - inset)
        self.reference = self.live_frame.crop(self.stationary)
        self.report["stationary_region_px"] = self.stationary

    def expected(self, offset):
        return {name: rect if name == "stationary_sibling" else translated(rect, offset, self.pane_y)
                for name, rect in self.baseline.items()}

    def inspect_frame(self, frame):
        # Partial readbacks can leave the same color bounds even when the
        # divider and parts of the stationary pane are missing inside them.
        changed = ImageChops.difference(self.reference, frame.crop(self.stationary)).getbbox()
        return observe(frame, self.colors), changed

    def wait_for_start(self, name, offset):
        # A posted click may still be updating the scene. Require consecutive
        # complete frames before dispatching input. Once sent, check every frame.
        expected = self.expected(offset)
        state = {"expected_px": expected, "captures": 0, "consecutive": 0}
        self.report.setdefault("wheel_start", {})[name] = state

        def settled():
            frame = self.window.capture()
            actual, changed = self.inspect_frame(frame)
            state.update(captures=state["captures"] + 1, bounds_px=actual, stationary_difference_px=changed)
            if actual != expected or changed:
                state["consecutive"] = 0
                if "first_mismatch" not in state:
                    path = self.output / f"{name}-waiting.png"
                    frame.save(path)
                    state["first_mismatch"] = {"screenshot": path.name, "bounds_px": actual,
                                               "stationary_difference_px": changed}
                return None
            state["consecutive"] += 1
            return frame if state["consecutive"] >= 2 else None

        before = self.window.until(settled, f"{name}: two complete frames at {offset}px")
        before.save(self.output / f"{name}-before.png")

    def wheel(self, name, delta, offset, *, animated=True):
        observed_intermediates = set()
        for retry in range(self.sample_retries + 1):
            label = name if retry == 0 else f"{name}-retry-{retry}"
            # Shift the capture phase after dispatching the notch. wait_for_start
            # realigns later attempts with the paint cadence, so sleeping before
            # the next attempt would sample the same phase on every retry.
            capture_delay = 0.008 * retry if animated else 0.0
            target, intermediate = self.measure_wheel(
                label, delta, offset, animated=animated, capture_delay=capture_delay)
            observed_intermediates.update(intermediate)
            if not animated or len(intermediate) >= 2 or (self.sample_retries > 0 and len(observed_intermediates) >= 2):
                self.report["wheel_runs"][label]["accepted"] = True
                return target
            if retry == self.sample_retries:
                raise RuntimeError(
                    f"{label}: expected at least two intermediate frames, observed {intermediate} "
                    f"(distinct across retries: {sorted(observed_intermediates)})"
                )
            print(f"{label}: captured {len(intermediate)} intermediate frame(s); measuring the same notch again", flush=True)
            self.measure_wheel(f"{label}-reset", -delta, target, animated=True)

    def measure_wheel(self, name, delta, offset, *, animated, capture_delay=0.0):
        window = self.window
        target = offset + int(self.cell_height * 3 * delta / 120 + (0.5 if delta > 0 else -0.5))
        self.wait_for_start(name, offset)
        started = time.perf_counter()
        messages = window.wheel(self.point, delta)
        returned = time.perf_counter()
        if capture_delay:
            time.sleep(capture_delay)
        frames = []
        while time.perf_counter() - returned < 0.36 and len(frames) < 160:
            begin = time.perf_counter()
            frame = window.capture()
            frames.append((begin, time.perf_counter(), frame))
        event = {"wheel_delta": delta, "from_px": offset, "expected_end_px": target,
                 "win32_messages": messages, "send_returned_ms": round((returned - started) * 1000, 3),
                 "capture_delay_ms": round(capture_delay * 1000, 3), "samples": []}
        self.report["wheel_runs"][name] = event

        screenshots = {}
        for index, (begin, end, frame) in enumerate(frames):
            actual, changed = self.inspect_frame(frame)
            key = (tuple(actual.values()), changed)
            if key not in screenshots:
                screenshots[key] = f"{name}-{index:03}.png"
                frame.save(self.output / screenshots[key])
            ruler = actual["cell_bg"]
            moved = ruler[1] - self.baseline["cell_bg"][1] if ruler else None
            event["samples"].append({"capture_start_ms": round((begin - started) * 1000, 3),
                                     "capture_end_ms": round((end - started) * 1000, 3),
                                     "bounds_px": actual, "offset_px": moved, "screenshot": screenshots[key],
                                     "stationary_difference_px": changed})

        offsets = [offset]
        for sample in event["samples"]:
            if changed := sample["stationary_difference_px"]:
                raise RuntimeError(
                    f"{name} {sample['screenshot']}: divider or stationary pane changed at {changed} "
                    f"relative to {self.stationary}"
                )
            moved = sample["offset_px"]
            if moved is None:
                raise RuntimeError(f"{name}: cell background disappeared in {sample['screenshot']}")
            for layer, expected in self.expected(moved).items():
                actual = sample["bounds_px"][layer]
                if actual != expected:
                    raise RuntimeError(f"{name} {sample['screenshot']}: {layer} expected {expected}, observed {actual}")
            offsets.append(moved)
        if offsets[-2:] != [target, target]:
            raise RuntimeError(f"{name}: expected settled offset {target}px, observed {offsets}")
        direction = 1 if target > offset else -1
        if any(direction * (after - before) < 0 for before, after in zip(offsets, offsets[1:])):
            raise RuntimeError(f"{name}: offsets reversed direction within one notch: {offsets}")
        intermediate = list(dict.fromkeys(moved for moved in offsets if moved not in (offset, target)))
        event.update(end_px=target, intermediate_offsets_px=intermediate, first_target_ms=next(
            sample["capture_end_ms"] for sample in event["samples"] if sample["offset_px"] == target))
        if not animated and intermediate:
            raise RuntimeError(f"{name}: fractional input interpolated through {intermediate}")
        print(f"{name}: {offset} -> {intermediate} -> {target} px", flush=True)
        return target, intermediate

    def click(self, browser, name, offset, *, blocked=False):
        before = browser.state()
        document = self.report["webview"]["documentId"]
        if before["documentId"] != document:
            raise RuntimeError(f"{name}: scrolling replaced the WebView document")
        count = len(before["clicks"])
        left, top, _, _ = self.baseline["webview"]
        dpr = before["dpr"]
        x, y = round(24 * dpr), round(13 * dpr)
        point = (left + x, top + offset + y)
        messages = self.window.click(point)
        if blocked:
            # Allow Chromium to dispatch a click before querying for a misdirected event.
            time.sleep(0.2)
            after = browser.state()
        else:
            def clicked():
                state = browser.state()
                return state if len(state["clicks"]) > count else None

            after = self.window.until(clicked, f"{name} native WebView click")
        received = after["clicks"][count:]
        expected = None if blocked else [x / dpr, y / dpr]
        self.report["clicks"][name] = {"host_px": point, "win32_messages": messages,
                                        "expected_dom_css_px": expected, "events": received}
        if after["documentId"] != document:
            raise RuntimeError(f"{name}: the WebView document changed during the click")
        if blocked:
            if received:
                raise RuntimeError(f"{name}: the previous WebView position received a click: {received}")
            return
        if (len(received) != 1 or not received[0]["trusted"] or received[0]["target"] != "probe"
                or any(abs(got - want) > 1 for got, want in zip(received[0]["point"], expected))):
            raise RuntimeError(f"{name}: expected one trusted DOM click at {expected}, received {received}")

    def run(self, port, binaries, owner):
        self.seed()
        children = [json.loads((self.case / pane / "ready").read_bytes()) for pane in ("left", "right")]
        pane_input.require_children(owner, children)
        hosts = [child.pid for child in child_processes(owner)
                 if child.name().casefold() == "laztty.exe" and child.cmdline()[1:] == ["__surface-host"]]
        if hosts:
            raise RuntimeError(f"Unexpected server-side WebView hosts: {hosts}")
        # Elevated WebView2 may use a broker outside the GUI process tree.
        # The exclusive test profile and the DOM checks below identify the browser.
        browsers = [child.pid for child in private_webviews(self.case)
                    if child.name().casefold() == "msedgewebview2.exe"
                    and not any(arg.startswith("--type=") for arg in child.cmdline())]
        if len(browsers) != 1:
            raise RuntimeError(f"Expected one local WebView2 browser for GUI {self.window.pid}, found {browsers}")
        self.report.update(children=children, webview_gui_pid=self.window.pid, browser_pid=browsers[0],
                           loaded_runtime=loaded_runtime(owner, binaries, localappdata=self.case))
        browser = WebView(self.window, port)
        try:
            self.report["webview"] = browser.state()
            # Seed history well above the latest position before either evaluated notch.
            starting_offset = 3 * self.cell_height
            self.wait_for_start("seed", 0)
            self.window.wheel(self.point, 120)
            moved = self.wheel("up", 120, starting_offset)
            clipped = self.expected(moved)["webview"]
            if clipped[3] != self.pane_y[1] or clipped[3] - clipped[1] >= fixture.VIEW_ROWS * self.cell_height:
                raise RuntimeError(f"The scrolled WebView should be clipped at the pane bottom: {clipped}")
            self.click(browser, "previous-location", 0, blocked=True)
            self.click(browser, "clipped-webview", moved)
            self.window.focus_terminal()
            self.window.click(self.point)
            restored = self.wheel("down", -120, moved)
            self.click(browser, "restored-webview", restored)
            self.window.focus_terminal()
            self.window.click(self.point)
            fractional = self.wheel("fractional", 20, restored, animated=False)
            self.click(browser, "fractional-webview", fractional)
            self.window.focus_terminal()
            self.window.click(self.point)
            self.wheel("fractional-return", -20, fractional, animated=False)
            if len(browser.state()["clicks"]) != 3:
                raise RuntimeError("The WebView received an extra click")
        finally:
            browser.wire.close()


def run_motion(args, case, binaries, port, report, output):
    binary = Path(binaries["laztty.exe"]["path"])
    build = binaries["laztty.exe"]["sha256"]
    try:
        with pane_input.session_server(binary, case, output, build, "motion", port=port) as (owner, desktop):
            window = PrivateWindow(binary, case, output / "process.log", port, desktop_name=desktop)
            try:
                report.update(private_desktop=desktop, laztty_pid=window.pid, server_pid=owner,
                              hwnd=window.hwnd, dpi=window.dpi())
                if input_desktop_name() != report["input_desktop_before"]:
                    raise RuntimeError("The Windows input desktop changed before the measurement")
                Motion(window, case, output, report, acrylic_cards=args.acrylic_cards,
                       sample_retries=3 if args.configure_hosted_runner else 0).run(port, binaries, owner)
            finally:
                children = child_processes(window.pid)
                report["gui_exit"] = window.close()
                reap(children)
    finally:
        for name in ("left", "right"):
            error = case / name / "child-error.txt"
            if error.is_file():
                shutil.copyfile(error, output / f"{name}-child-error.txt")
    if report["gui_exit"] != 0:
        raise RuntimeError(f"Laztty closed with exit code {report['gui_exit']}")


def run(args, report, output):
    report["archive"] = {"path": str(args.archive), "sha256": sha256(args.archive)}
    report["input_desktop_before"] = input_desktop_name()
    check(set_thread_dpi(ct.c_void_p(-4)))  # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
    with TemporaryDirectory(prefix="laztty-desktop-") as directory:
        case = Path(directory)
        binaries = extract(args.archive, case / "bundle")
        report["binaries"] = binaries
        fixture.prepare(case, ENTRY, acrylic_cards=args.acrylic_cards)
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        report["client_area_animations_before"] = client_area_animations()
        with ExitStack() as settings:
            if args.configure_hosted_runner:
                settings.enter_context(enable_client_area_animations())
                settings.enter_context(webview2_runner_policy(port))
            report["client_area_animations_during"] = client_area_animations()
            run_motion(args, case, binaries, port, report, output)
        report["pane_input"] = {}
        pane_input.run(case / "pane-input", ENTRY, binaries, output, report["pane_input"])
        verify_archive(args.archive, args.manifest, report)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--fixture":
        fixture.child(Path(sys.argv[2]))
        return 0
    if len(sys.argv) == 3 and sys.argv[1] == "--pane-input-fixture":
        pane_input.child(Path(sys.argv[2]))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="laztty-windows-x64.zip from the Windows artifact")
    parser.add_argument("--manifest", type=Path, help="matching laztty.json Scoop manifest")
    parser.add_argument("--acrylic-cards", action="store_true", help="test with the Acrylic pane backdrop")
    parser.add_argument("--configure-hosted-runner", action="store_true",
                        help="enable animations and per-app WebView2 debugging for this run, then restore both")
    parser.add_argument("--output", type=Path, help="new directory for screenshots and the JSON report")
    args = parser.parse_args()
    args.archive = args.archive.resolve()
    if args.manifest:
        args.manifest = args.manifest.resolve()
    output = (args.output or ENTRY.parents[1] / "target" / "desktop-verification" / uuid4().hex).resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {"passed": False, "windows_build": sys.getwindowsversion().build, "wheel_runs": {}, "clicks": {},
              "acrylic_cards": args.acrylic_cards, "capture": "PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT)"}
    try:
        try:
            run(args, report, output)
        finally:
            if "input_desktop_before" in report:
                report["input_desktop_after"] = input_desktop_name()
        if report["input_desktop_before"] != report["input_desktop_after"]:
            raise RuntimeError("The Windows input desktop changed during verification")
        report["passed"] = True
    except Exception:
        report["error"] = traceback.format_exc()
        print(report["error"], file=sys.stderr)
    finally:
        result = output / "result.json"
        result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(result, flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
