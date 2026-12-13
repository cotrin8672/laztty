"""Check which visible pane receives Win32 keyboard input before and after attaching."""

from contextlib import closing, contextmanager
import ctypes as ct
from ctypes import wintypes as wt
import json
import os
from pathlib import Path
import subprocess
import traceback
from uuid import uuid4

import psutil

from check_session_protocol_windows import Wire, endpoint
from . import fixture
from .bundle import loaded_runtime
from .window import (
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, PrivateWindow, api, bounds, check,
    child_processes, kernel32, pack_point, post, reap,
)

COLORS = {"left": fixture.GRID, "right": fixture.COLORS["stationary_sibling"]}
FOCUS_KEYS = {"left": 0x71, "right": 0x72}  # F2 and F3, bound by fixture.prepare.
KEYS = {"F5": (0x74, "\x1b[15~"), "F6": (0x75, "\x1b[17~"),
        "F7": (0x76, "\x1b[18~"), "F8": (0x77, "\x1b[19~")}


def child(case):
    pane = fixture.claim_pane(case)
    try:
        console = fixture.Console()
        stdin = api(kernel32, "GetStdHandle", wt.HANDLE, wt.DWORD)(-10)
        set_mode = api(kernel32, "SetConsoleMode", wt.BOOL, wt.HANDLE, wt.DWORD)
        check(set_mode(stdin, 0x0200))  # ENABLE_VIRTUAL_TERMINAL_INPUT, without echo or line buffering.
        read = api(kernel32, "ReadConsoleW", wt.BOOL, wt.HANDLE, ct.c_void_p, wt.DWORD,
                   ct.POINTER(wt.DWORD), ct.c_void_p)
        units = (ct.c_char * 256)()
        count = wt.DWORD()
        with (pane / "input.utf16").open("wb", buffering=0) as capture:
            console.send(f"{fixture.ESC}[?25l{fixture.ESC}[2J" + fixture.mark(0, 0, COLORS[pane.name], 4))
            state = {"pid": os.getpid(), "parent_pid": os.getppid()}
            ready = pane / "ready.tmp"
            ready.write_text(json.dumps(state), encoding="utf-8")
            ready.rename(pane / "ready")
            while True:
                check(read(stdin, units, len(units) // 2, ct.byref(count), None))
                if not count.value:
                    return
                capture.write(units[:count.value * 2])
    except Exception:
        (pane / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


@contextmanager
def gui(binary, case, output, label, *arguments):
    window = PrivateWindow(binary, case, output / f"{label}.log", None, arguments=arguments)
    try:
        yield window
    finally:
        children = child_processes(window.pid)
        code = window.close()
        reap(children)
    if code:
        raise RuntimeError(f"{label} closed with exit code {code}")


@contextmanager
def session_server(binary, case, output, build, name):
    with (output / "session-server.log").open("wb") as log:
        server = subprocess.Popen(
            [binary, "__session-server"], cwd=case, env=os.environ | {"LOCALAPPDATA": str(case)},
            stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
    try:
        # The discovery pipe is keyed by the EXE hash and the Windows logon.
        # Only use a server we started with the unmodified ZIP executable.
        with closing(Wire(endpoint(build), {server.pid})) as control:
            control.handshake(build)
            yield server.pid
            control.ok({"Close": {"name": name}})
    finally:
        children = child_processes(server.pid)
        server.kill()
        server.wait(timeout=8)
        reap(children)


def require_children(owner, panes):
    for pane in panes:
        # CPython's virtual environment launcher can be between Laztty and Python.
        if not any(parent.pid == owner for parent in psutil.Process(pane["pid"]).parents()):
            raise RuntimeError(f"Pane process {pane['pid']} does not belong to Laztty PID {owner}")


class Routing:
    def __init__(self, case, entry, output, report):
        self.case = case
        self.output = output
        self.report = report
        self.expected = dict.fromkeys(COLORS, "")
        self.report["probes"] = []
        case.mkdir()
        fixture.prepare(case, entry, fixture_mode="--pane-input-fixture")

    def read(self, pane, name):
        folder = self.case / pane
        error = folder / "child-error.txt"
        if error.is_file():
            raise RuntimeError(error.read_text(encoding="utf-8"))
        path = folder / name
        return path.read_bytes() if path.is_file() else b""

    def ready(self, window, pane):
        return json.loads(window.until(lambda: self.read(pane, "ready"), f"{pane} input fixture"))

    def active(self, window, target=None):
        candidates = (target,) if target else COLORS
        frame = None

        def rendered():
            nonlocal frame
            frame = window.capture()
            for pane in candidates:
                marker = bounds(frame, COLORS[pane])
                if marker and (marker[0] < frame.width // 2) == (pane == "left"):
                    return pane

        try:
            return window.until(rendered, f"{target or 'either'} pane visibly active")
        except RuntimeError:
            if frame is not None:
                frame.save(self.output / f"{self.case.name}-{target or 'startup'}-focus.png")
            raise

    def split(self, window):
        window.focus_terminal()
        window.key(0x78)  # F9 is the split binding installed by fixture.prepare.
        right = self.ready(window, "right")
        self.active(window, "right")
        return right

    def press(self, window, pane, key):
        vk, sequence = KEYS[key]
        self.expected[pane] += sequence
        probe = {"key": key, "pane": pane, "expected": self.expected.copy()}
        self.report["probes"].append(probe)

        def received():
            probe["received"] = {name: self.read(name, "input.utf16").decode("utf-16-le") for name in COLORS}
            for name, actual in probe["received"].items():
                if not self.expected[name].startswith(actual):
                    raise RuntimeError(
                        f"{key} to {pane}: {name} received {actual!r}; expected {self.expected[name]!r}"
                    )
            return probe["received"] == self.expected

        window.key(vk)
        window.until(received, f"{key} via ConPTY to {pane} only")

    def switch_and_press(self, window):
        for pane, key in (("left", "F6"), ("right", "F7"), ("left", "F8")):
            window.key(FOCUS_KEYS[pane])
            self.active(window, pane)
            self.press(window, pane, key)

    def click_and_press(self, window):
        # Starting on the left after switch_and_press. Stay well inside each
        # pane, away from the sidebar, split handle and title bar.
        width, height = window.size()
        points = {"left": (width * 2 // 5, height // 2), "right": (width * 4 // 5, height // 2)}
        self.report["click_points"] = points
        # winit coalesces moves to the last reported position. Move within
        # the pane between wheel and click, even on the private desktop.
        window.wheel((points["right"][0] - 10, points["right"][1]), 120)
        self.press(window, "left", "F5")
        for pane, key in (("right", "F6"), ("left", "F7")):
            window.require_owner()
            # Queue the gesture together. Synchronous sends can allow a
            # synthetic leave between the move and press on this desktop.
            for message in (WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP):
                check(post(window.hwnd, message, int(message == WM_LBUTTONDOWN), pack_point(*points[pane])))
            self.active(window, pane)
            self.press(window, pane, key)


def run(case, entry, binaries, output, report):
    case.mkdir()
    binary = Path(binaries["laztty.exe"]["path"])
    report["direct"] = {}
    direct = Routing(case / "direct", entry, output, report["direct"])
    with gui(binary, direct.case, output, "direct") as first:
        left = direct.ready(first, "left")
        direct.active(first, "left")
        first.focus_terminal()
        direct.press(first, "left", "F5")
        right = direct.split(first)
        require_children(first.pid, (left, right))
        direct.report.update(children=[left, right], loaded_runtime=loaded_runtime(first.pid, binaries))
        direct.switch_and_press(first)
        direct.click_and_press(first)
    print("Direct launch: keys reached only the selected pane", flush=True)

    report["reattached"] = {}
    attached = Routing(case / "session", entry, output, report["reattached"])
    name = f"desktop-{uuid4().hex}"
    with session_server(binary, attached.case, output, binaries["laztty.exe"]["sha256"], name) as owner:
        with gui(binary, attached.case, output, "session-new", "session", "new", name) as original:
            left = attached.ready(original, "left")
            attached.active(original, "left")
            right = attached.split(original)
            require_children(owner, (left, right))
            attached.report.update(children=[left, right], original_gui=original.pid,
                                   loaded_runtime=loaded_runtime(owner, binaries))
        with gui(binary, attached.case, output, "session-attach", "session", "attach", name) as reopened:
            attached.report["reattached_gui"] = reopened.pid
            if reopened.pid == original.pid:
                raise RuntimeError("Attach must open a new GUI")
            require_children(owner, (left, right))
            initial = attached.active(reopened)
            attached.report["initial_pane"] = initial
            reopened.focus_terminal()
            attached.press(reopened, initial, "F5")
            attached.switch_and_press(reopened)
            attached.click_and_press(reopened)
    print("Session attach: the same pane processes received only their own keys", flush=True)
