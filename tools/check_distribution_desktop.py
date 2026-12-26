# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8", "cbor2>=5.6,<6"]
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

from distribution_desktop import file_links, fixture, pane_input
from distribution_desktop.captured_release import verify_capture
from distribution_desktop.bundle import (
    RUNTIME, extract, loaded_runtime, sha256, verify_archive, verify_generation_manifest,
)
from distribution_desktop.pointer_evidence import POINTER_TRACE, use_hosted_cursor_alignment, verify_click
from distribution_desktop.wheel_capture import visible_client
from distribution_desktop.wheel_evidence import intermediate_offsets, presented_offsets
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
                       if page.get("type") == "page"
                       and urlsplit(page["url"]).scheme == "orzma"
                       and (urlsplit(page["url"]).hostname or "").startswith("apc-")
                       and urlsplit(page["url"]).path == "/index.html"]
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
                       f"pointerEvents:(window.lazttyPointerTrace ??= {POINTER_TRACE}), "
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
    def __init__(self, window, case, output, report, *, acrylic_cards=False,
                 align_hosted_cursor=False, cols=fixture.COLS):
        self.window, self.case, self.output, self.report = window, case, output, report
        self.acrylic_cards = acrylic_cards
        self.cols = cols
        self.align_hosted_cursor = align_hosted_cursor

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
                or width != self.cols * cw + 2 * inset + sidebar_width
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
        x = grid_left + (self.cols // 2) * cw
        sibling_top = inset + fixture.SIBLING_ROW * ch
        sibling = (x, sibling_top, x + 4 * cw, sibling_top + ch)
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
            colors = fixture.COLORS | {"stationary_sibling": frame.getpixel((x + cw, sibling_top + ch // 2))}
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

    def wait_for_start(self, name, offset, capture=None):
        capture = capture or self.window.capture
        # A posted click may still be updating the scene. Require consecutive
        # complete frames before dispatching input. Once sent, check every frame.
        expected = self.expected(offset)
        state = {"expected_px": expected, "captures": 0, "consecutive": 0}
        self.report.setdefault("wheel_start", {})[name] = state

        def settled():
            frame = capture()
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
        if use_hosted_cursor_alignment(self.align_hosted_cursor):
            # Activate only the owned disposable CI desktop. Keep the real cursor on the
            # terminal and copy presented pixels without sending WM_PRINT to the GUI.
            def measure(point):
                with visible_client(self.window) as capture:
                    return self.measure_wheel(name, delta, offset, animated, capture, self.window.wheel_at_cursor)
            with self.window.aligned_pointer(True, measure) as aligned:
                target = aligned(self.point)
        else:
            target = self.measure_wheel(name, delta, offset, animated, self.window.capture,
                                                      self.window.wheel)
        self.report["wheel_runs"][name]["accepted"] = True
        return target

    def measure_wheel(self, name, delta, offset, animated, capture, send):
        target = offset + int(self.cell_height * 3 * delta / 120 + (0.5 if delta > 0 else -0.5))
        self.wait_for_start(name, offset, capture)
        trace = self.output / self.report["native_pointer_log"]
        trace_start = trace.stat().st_size
        started = time.perf_counter()
        messages = send(self.point, delta)
        returned = time.perf_counter()
        frames = []
        # Keep the same observation deadline and validate every sampled image.
        while time.perf_counter() - returned < 0.36 and len(frames) < 160:
            begin = time.perf_counter()
            frame = capture()
            frames.append((begin, time.perf_counter(), frame))
        event = {"wheel_delta": delta, "from_px": offset, "expected_end_px": target,
                 "win32_messages": messages, "send_returned_ms": round((returned - started) * 1000, 3),
                 "capture": "composited-client" if use_hosted_cursor_alignment(self.align_hosted_cursor) else "PrintWindow",
                 "samples": []}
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

        offsets = []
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
        try:
            with trace.open("rb") as handle:
                handle.seek(trace_start)
                present = presented_offsets(handle.read().decode("utf-8"), self.cell_height)
            event["presented_offsets_by_pane_px"] = present
            intermediate = intermediate_offsets(offset, target, offsets, animated, present)
        except ValueError as error:
            raise RuntimeError(f"{name}: {error}") from error
        event.update(end_px=target, intermediate_offsets_px=intermediate, first_target_ms=next(
            sample["capture_end_ms"] for sample in event["samples"] if sample["offset_px"] == target))
        print(f"{name}: {offset} -> {intermediate} -> {target} px", flush=True)
        return target

    def click(self, browser, name, offset, *, blocked=False, align=False):
        before = browser.state()
        document = self.report["webview"]["documentId"]
        if before["documentId"] != document:
            raise RuntimeError(f"{name}: scrolling replaced the WebView document")
        left, top, _, _ = self.baseline["webview"]
        dpr = before["dpr"]
        x, y = round(24 * dpr), round(13 * dpr)
        point = (left + x, top + offset + y)
        expected = None if blocked else [x / dpr, y / dpr]
        with self.window.aligned_click(align and self.align_hosted_cursor) as click:
            verify_click(self.window, browser, before, self.report["clicks"], name, point, expected, click=click)

    def seed_wheel(self):
        if not use_hosted_cursor_alignment(self.align_hosted_cursor):
            self.window.wheel(self.point, 120)
            return

        def seed(point):
            with visible_client(self.window) as capture:
                # DWM draws its own top border over a client pixel. Take the
                # stationary region from the same source used for all later
                # frames; keep comparing the entire region, including that row.
                def baseline():
                    frame = capture()
                    return frame if observe(frame, self.colors) == self.expected(0) else None

                frame = self.window.until(baseline, "complete composited baseline before seeding")
                self.reference = frame.crop(self.stationary)
                self.wait_for_start("visible-seed", 0, capture)
                self.window.wheel_at_cursor(point, 120)
                # A posted wheel is asynchronous. Never switch away between sending
                # it and the owned GUI actually displaying its requested endpoint.
                self.wait_for_start("visible-seed-settled", 3 * self.cell_height, capture)

        with self.window.aligned_pointer(True, seed) as aligned:
            aligned(self.point)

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
                           loaded_runtime=loaded_runtime(owner, binaries))
        browser = WebView(self.window, port)
        try:
            self.report["webview"] = browser.state()
            # Seed history well above the latest position before either evaluated notch.
            starting_offset = 3 * self.cell_height
            self.wait_for_start("seed", 0)
            self.seed_wheel()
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
            self.click(browser, "fractional-webview", fractional, align=True)
            self.window.focus_terminal()
            self.window.click(self.point)
            final_offset = self.wheel("fractional-return", -20, fractional, animated=False)
            if len(browser.state()["clicks"]) != 3:
                raise RuntimeError("The WebView received an extra click")
            verify_capture(self.window, browser, self.expected(final_offset)["webview"],
                           self.report.setdefault("captured_releases", {}))
        finally:
            browser.wire.close()


def run_motion(args, case, binaries, port, report, output, cols):
    binary = Path(binaries["laztty.exe"]["path"])
    build = report["runtime_identity"]["generation_id"]
    try:
        with pane_input.session_server(binary, case, output, build, "motion", port=port) as (owner, desktop):
            log = output / "webview-input.log"
            report["native_pointer_log"] = log.name
            window = PrivateWindow(binary, case, output / "process.log", port, desktop_name=desktop,
                                   input_trace=log, trace_filter="warn,laztty::wheel_present=trace",
                                   webview_profile_override=False)
            try:
                report.update(private_desktop=desktop, laztty_pid=window.pid, server_pid=owner,
                              hwnd=window.hwnd, dpi=window.dpi())
                if input_desktop_name() != report["input_desktop_before"]:
                    raise RuntimeError("The Windows input desktop changed before the measurement")
                Motion(window, case, output, report, acrylic_cards=args.acrylic_cards,
                       cols=cols,
                       align_hosted_cursor=args.configure_hosted_runner).run(port, binaries, owner)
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
        binaries = extract(args.archive, case / "bundle", allow_split=True)
        report["binaries"] = binaries
        report["runtime_identity"] = verify_generation_manifest(case / "bundle", binaries)
        cols = fixture.HOSTED_MOTION_COLS if use_hosted_cursor_alignment(args.configure_hosted_runner) else fixture.COLS
        fixture.prepare(case, ENTRY, acrylic_cards=args.acrylic_cards, cols=cols)
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        report["client_area_animations_before"] = client_area_animations()
        with ExitStack() as settings:
            if args.configure_hosted_runner:
                settings.enter_context(enable_client_area_animations())
                settings.enter_context(webview2_runner_policy(port))
            report["client_area_animations_during"] = client_area_animations()
            run_motion(args, case, binaries, port, report, output, cols)
        report["pane_input"] = {}
        pane_input.run(case / "pane-input", ENTRY, binaries, output, report["pane_input"])
        report["file_links"] = {}
        # Hover and delayed click replies need a real cursor. The guard is
        # intentionally hosted-only so a manual run never switches a user's
        # active Windows desktop merely to test a hyperlink.
        if use_hosted_cursor_alignment(args.configure_hosted_runner):
            file_links.run(case / "file-links", ENTRY, binaries, output, report["file_links"])
        else:
            report["file_links"]["skipped"] = "requires the isolated hosted runner's real cursor"
        verify_archive(args.archive, args.manifest, report)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--fixture":
        fixture.child(Path(sys.argv[2]))
        return 0
    if len(sys.argv) == 3 and sys.argv[1] == "--pane-input-fixture":
        pane_input.child(Path(sys.argv[2]))
        return 0
    if len(sys.argv) == 3 and sys.argv[1] == "--file-link-fixture":
        file_links.fixture_child(Path(sys.argv[2]))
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
