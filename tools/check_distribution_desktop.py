# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Verify native scrollback and WebView input using a Windows distribution ZIP."""

import argparse
import ctypes as ct
import hashlib
import json
from pathlib import Path
import shutil
import socket
import sys
from tempfile import TemporaryDirectory
import time
import traceback
from urllib.parse import urlsplit
from urllib.request import urlopen
from uuid import uuid4
from zipfile import ZipFile

import psutil
from PIL import ImageChops
from websocket import create_connection

from distribution_desktop import fixture
from distribution_desktop.window import PrivateWindow, check, file_version, input_desktop_name, set_thread_dpi

ENTRY = Path(__file__).resolve()
RUNTIME = ("laztty.exe", "conpty.dll", "OpenConsole.exe")
CARD_INSET_DIP = 14


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def extract(archive, directory):
    with ZipFile(archive) as package:
        names = package.namelist()
        for name in RUNTIME:
            if name not in names or sum(item.casefold() == name.casefold() for item in names) != 1:
                raise RuntimeError(f"Expected one ZIP entry named {name} in {archive}")
        package.extractall(directory)
    return {name: {"path": str(directory / name), "sha256": sha256(directory / name)} for name in RUNTIME}


def loaded_runtime(pid, binaries):
    process = psutil.Process(pid)
    dlls = [Path(item.path) for item in process.memory_maps()
            if Path(item.path).name.casefold() == "conpty.dll"]
    hosts = {child.pid: Path(child.exe()) for child in process.children(recursive=True)
             if child.name().casefold() == "openconsole.exe"}
    if len(dlls) != 1 or not hosts:
        raise RuntimeError(f"PID {pid} must use bundled ConPTY and OpenConsole; found DLLs {dlls}, hosts {hosts}")
    actual = {"laztty.exe": [Path(process.exe())], "conpty.dll": dlls, "OpenConsole.exe": list(hosts.values())}
    for name, paths in actual.items():
        expected = binaries[name]
        for path in set(paths):
            if not path.samefile(expected["path"]) or sha256(path) != expected["sha256"]:
                raise RuntimeError(f"Expected {expected['path']} to supply {name}; loaded {path}")
    return {name: sorted({str(path) for path in paths}) for name, paths in actual.items()} | {
        "open_console_pids": sorted(hosts),
        "conpty_file_version": file_version(dlls[0]),
    }


def verify_archive(archive, manifest, report):
    if sha256(archive) != report["archive"]["sha256"]:
        raise RuntimeError(f"The ZIP changed during verification: {archive}")
    report["archive"]["entries"] = {}
    with ZipFile(archive) as package:
        for name, binary in report["binaries"].items():
            with package.open(name) as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if digest != binary["sha256"]:
                raise RuntimeError(f"{name} in the ZIP has SHA-256 {digest}; tested {binary['sha256']}")
            report["archive"]["entries"][name] = digest
    if manifest:
        architecture = json.loads(manifest.read_text(encoding="utf-8-sig"))["architecture"]["64bit"]
        url = architecture["url"]
        if (urlsplit(url).path.rsplit("/", 1)[-1] != archive.name
                or architecture["hash"].lower() != report["archive"]["sha256"]):
            raise RuntimeError(f"The Scoop manifest does not describe {archive}: {manifest}")
        report["archive"]["manifest"] = {"path": str(manifest), "url": url, "sha256": architecture["hash"]}


def bounds(frame, color):
    masks = [channel.point([255 if abs(level - target) <= 3 else 0 for level in range(256)])
             for channel, target in zip(frame.split(), color)]
    return ImageChops.multiply(ImageChops.multiply(masks[0], masks[1]), masks[2]).getbbox()


def observe(frame, colors):
    return {layer: bounds(frame, color) for layer, color in colors.items()}


def translated(rect, offset, clip_y):
    left, top, right, bottom = rect
    top, bottom = max(clip_y[0], top + offset), min(clip_y[1], bottom + offset)
    return (left, top, right, bottom) if top < bottom else None


class WebView:
    def __init__(self, window, port):
        loopback = f"127.0.0.1:{port}"

        def endpoint():
            try:
                with urlopen(f"http://{loopback}/json/list", timeout=0.4) as response:
                    pages = json.load(response)
            except OSError:
                return None
            matches = [page["webSocketDebuggerUrl"] for page in pages
                       if page.get("type") == "page" and urlsplit(page["url"]).path.endswith("/scroll.html")]
            if len(matches) > 1:
                raise RuntimeError(f"Expected one WebView fixture page, observed {matches}")
            return matches[0] if matches else None

        address = window.until(endpoint, "local WebView2 debugger endpoint", timeout=20)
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
    def __init__(self, window, case, output, report, *, acrylic_cards=False):
        self.window, self.case, self.output, self.report = window, case, output, report
        self.acrylic_cards = acrylic_cards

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
        width, height = window.size()
        if (marker != (inset, inset, inset + cw * 4, inset + ch)
                or width != fixture.COLS * cw + 2 * inset or height != fixture.ROWS * ch + 2 * inset):
            raise RuntimeError(f"Unexpected grid geometry: ruler {marker}, client {width}x{height}, inset {inset}")
        self.cell_height = ch
        self.pane_y = (inset, height - inset)
        self.point = (inset + cw, inset + 8 * ch)  # Terminal cells outside any WebView position.
        self.report.update(cell_px=[cw, ch], client_px=[width, height], wheel_point_px=self.point,
                           grid_clip_px=[inset, inset, width - inset, height - inset])
        window.focus_terminal()
        window.key(0x78)  # F9 uses the configured split-pane key binding.
        window.until(lambda: self.fixture_input("right", "ready"), "right ConPTY child")
        x = inset + (fixture.COLS // 2) * cw
        sibling = (x, inset, x + 4 * cw, inset + ch)
        window.until(lambda: bounds(window.capture(), fixture.COLORS["stationary_sibling"]) == sibling,
                     "right pane's stationary ruler")
        window.click(self.point)
        cell_height = self.case / "left" / "cell-height"
        temporary = cell_height.with_suffix(".tmp")
        temporary.write_text(str(ch), encoding="ascii")
        temporary.rename(cell_height)

        top = inset + fixture.MARKER_ROW * ch
        left = inset + fixture.VIEW_COL * cw
        kitty_left = inset + 8 * cw
        expected = {"cell_bg": (inset, top, inset + 2 * cw, top + ch),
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
                    and ink and inset + 13 * cw <= ink[0] < ink[2] <= inset + 16 * cw
                    and top <= ink[1] < ink[3] <= top + ch):
                self.colors = colors
                self.report["colors_rgb"] = colors
                return actual

        try:
            self.baseline = window.until(live, "text, cell background, Kitty image and WebView", timeout=20)
        finally:
            if hasattr(self, "live_frame"):
                self.live_frame.save(self.output / "live.png")

    def expected(self, offset):
        return {name: rect if name == "stationary_sibling" else translated(rect, offset, self.pane_y)
                for name, rect in self.baseline.items()}

    def wheel(self, name, delta, offset, *, animated=True):
        window = self.window
        target = offset + int(self.cell_height * 3 * delta / 120 + (0.5 if delta > 0 else -0.5))
        before = window.capture()
        before.save(self.output / f"{name}-before.png")
        if observe(before, self.colors) != self.expected(offset):
            raise RuntimeError(f"{name}: layers are not at the expected starting offset {offset}px")
        started = time.perf_counter()
        messages = window.wheel(self.point, delta)
        returned = time.perf_counter()
        frames = []
        while time.perf_counter() - returned < 0.36 and len(frames) < 160:
            begin = time.perf_counter()
            frame = window.capture()
            frames.append((begin, time.perf_counter(), frame))
        event = {"wheel_delta": delta, "from_px": offset, "expected_end_px": target,
                 "win32_messages": messages, "send_returned_ms": round((returned - started) * 1000, 3),
                 "samples": []}
        self.report["wheel_runs"][name] = event

        screenshots = {}
        for index, (begin, end, frame) in enumerate(frames):
            actual = observe(frame, self.colors)
            key = tuple(actual.values())
            if key not in screenshots:
                screenshots[key] = f"{name}-{index:03}.png"
                frame.save(self.output / screenshots[key])
            ruler = actual["cell_bg"]
            moved = ruler[1] - self.baseline["cell_bg"][1] if ruler else None
            event["samples"].append({"capture_start_ms": round((begin - started) * 1000, 3),
                                     "capture_end_ms": round((end - started) * 1000, 3),
                                     "bounds_px": actual, "offset_px": moved, "screenshot": screenshots[key]})

        offsets = [offset]
        for sample in event["samples"]:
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
        if animated and len(intermediate) < 2:
            raise RuntimeError(f"{name}: expected at least two intermediate frames, observed {intermediate}")
        if not animated and intermediate:
            raise RuntimeError(f"{name}: fractional input interpolated through {intermediate}")
        print(f"{name}: {offset} -> {intermediate} -> {target} px", flush=True)
        return target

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

    def run(self, port, binaries):
        self.seed()
        self.report["loaded_runtime"] = loaded_runtime(self.window.pid, binaries)
        browser = WebView(self.window, port)
        try:
            self.report["webview"] = browser.state()
            # Seed history well above the latest position before either evaluated notch.
            starting_offset = 3 * self.cell_height
            self.window.wheel(self.point, 120)
            self.window.until(lambda: observe(self.window.capture(), self.colors) == self.expected(starting_offset),
                              "first scrolled position away from the history edge")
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
        window = PrivateWindow(Path(binaries["laztty.exe"]["path"]), case, output / "process.log", port)
        try:
            report.update(private_desktop=window.desktop_name, laztty_pid=window.pid,
                          hwnd=window.hwnd, dpi=window.dpi())
            if input_desktop_name() != report["input_desktop_before"]:
                raise RuntimeError("The Windows input desktop changed before the measurement")
            Motion(window, case, output, report, acrylic_cards=args.acrylic_cards).run(port, binaries)
        finally:
            try:
                children = psutil.Process(window.pid).children(recursive=True)
            except psutil.NoSuchProcess:
                children = []
            finally:
                report["gui_exit"] = window.close()
            psutil.wait_procs(children, timeout=5)
            for name in ("left", "right"):
                error = case / name / "child-error.txt"
                if error.is_file():
                    shutil.copyfile(error, output / f"{name}-child-error.txt")
        if report["gui_exit"] != 0:
            raise RuntimeError(f"Laztty closed with exit code {report['gui_exit']}")
        verify_archive(args.archive, args.manifest, report)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--fixture":
        fixture.child(Path(sys.argv[2]))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="laztty-windows-x64.zip from the Windows artifact")
    parser.add_argument("--manifest", type=Path, help="matching laztty.json Scoop manifest")
    parser.add_argument("--acrylic-cards", action="store_true", help="test with the Acrylic pane backdrop")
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
