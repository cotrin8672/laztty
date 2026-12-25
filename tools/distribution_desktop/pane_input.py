"""Check which visible pane receives Win32 keyboard input before and after attaching."""

from contextlib import closing, contextmanager
import ctypes as ct
from ctypes import wintypes as wt
import json
from pathlib import Path
import subprocess
import traceback
from uuid import uuid4

import psutil

from check_session_protocol_windows import Wire, endpoint, sessions
from check_session_server_windows import DesktopProcess
from win32_harness import pane_keys_complete, wait_until
from . import fixture
from .bundle import loaded_runtime
from .window import (
    DESKTOP_RIGHTS, PrivateWindow, api, bounds, check, child_processes, close_desktop, create_desktop,
    kernel32, private_environment, private_webviews, reap, user32,
)

COLORS = {"left": fixture.GRID, "right": fixture.COLORS["stationary_sibling"]}
FOCUS_KEYS = {"left": 0x71, "right": 0x72}  # F2 and F3, bound by fixture.prepare.
FOCUS_NAMES = {"left": "F2", "right": "F3"}
KEYS = {"F5": ((0x74,), "\x1b[15~"), "F6": ((0x75,), "\x1b[17~"),
        "F7": ((0x76,), "\x1b[18~"), "F8": ((0x77,), "\x1b[19~"),
        "F10-F11": ((0x79, 0x7A), "seq\x1b"),
        "F12-timeout": ((0x7B,), "\x1b[24~"), "F12-F6": ((0x7B, 0x75), "\x1b[24~\x1b[17~")}
get_window_text = api(user32, "GetWindowTextW", ct.c_int, wt.HWND, wt.LPWSTR, ct.c_int)


def visible_active(frame):
    # A focus change is ready only when exactly one pane still has its undimmed marker.
    active = []
    for pane, color in COLORS.items():
        marker = bounds(frame, color)
        if marker and (marker[0] < frame.width // 2) == (pane == "left"):
            active.append(pane)
    return active[0] if len(active) == 1 else None


def window_title(window):
    text = ct.create_unicode_buffer(512)
    get_window_text(window.hwnd, text, len(text))
    return text.value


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
            fixture.mark_ready(pane)
            while True:
                check(read(stdin, units, len(units) // 2, ct.byref(count), None))
                if not count.value:
                    return
                capture.write(units[:count.value * 2])
    except Exception:
        (pane / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


@contextmanager
def gui(binary, case, output, desktop, label, *arguments, input_trace=None):
    window = PrivateWindow(binary, case, output / f"{label}.log", None, arguments=arguments,
                           desktop_name=desktop, input_trace=input_trace)
    try:
        yield window
    finally:
        children = child_processes(window.pid)
        code = window.close()
        reap(children)
    if code:
        raise RuntimeError(f"{label} closed with exit code {code}")


@contextmanager
def session_server(binary, case, output, build, label, *, name=None, port=None, ssh_share=False):
    # Hosted runners disallow job breakaway. Start the staged server in
    # this job, on the same non-input desktop as the clients and surface host.
    desktop = f"laztty_verification_{uuid4().hex}"
    handle = check(create_desktop(desktop, None, None, 0, DESKTOP_RIGHTS, None))
    args = ["__session-server", "--ssh-share"] if ssh_share else ["__session-server"]
    env = private_environment(case, port)
    try:
        server = DesktopProcess(desktop, binary, args, case, env, output / f"{label}-server.log")
        try:
            if ssh_share:
                from _winapi import WaitNamedPipe

                if not name:
                    raise ValueError("An SSH-share fixture needs a named session")
                pipe = endpoint(build, ssh_share=True)

                def listening():
                    if server.poll() is not None:
                        raise RuntimeError(f"SSH-share server exited with {server.returncode}")
                    try:
                        WaitNamedPipe(pipe, 100)
                        return True
                    except FileNotFoundError:
                        return False

                # The SSH-share pipe accepts the Laztty image, not a Python
                # wire client. Let the real CLI create and close the session.
                wait_until(listening, 15, "SSH-shared server pipe")
                yield server.pid, desktop
                subprocess.run([str(binary), "session", "close", name, "--ssh-share"],
                               cwd=case, env=env, check=True, timeout=15)
            else:
                # The pipe is keyed by the EXE hash and logon. Reject any other owner.
                with closing(Wire(endpoint(build), {server.pid})) as control:
                    control.handshake(build)
                    yield server.pid, desktop
                    running = sessions(control)
                    if len(running) != 1 or (name is not None and running != [name]):
                        raise RuntimeError(f"Unexpected sessions after {label}: {running}")
                    control.ok({"Close": {"name": running[0]}})
        finally:
            children = set(child_processes(server.pid)) | private_webviews(case)
            server.kill()
            server.wait(timeout=8)
            reap(children)
    finally:
        close_desktop(handle)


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
        try:
            if error.is_file():
                raise RuntimeError(error.read_text(encoding="utf-8"))
            path = folder / name
            return path.read_bytes() if path.is_file() else b""
        except (FileNotFoundError, PermissionError):
            return b""

    def ready(self, window, pane):
        return json.loads(window.until(lambda: self.read(pane, "ready"), f"{pane} input fixture"))

    def active(self, window, target=None):
        frame = None

        def rendered():
            nonlocal frame
            frame = window.capture()
            active = visible_active(frame)
            return active if target is None or active == target else None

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

    def record_failure(self, window, probe, label):
        try:
            probe["window_title"] = window_title(window)
        except Exception:
            pass
        try:
            frame = window.capture()
        except Exception as error:
            probe["capture_error"] = str(error)
            return
        path = self.output / f"{self.case.name}-{label}.png"
        frame.save(path)
        probe["frame"] = path.name

    def press(self, window, pane, key, *, focus=False, click=None):
        vks, sequence = KEYS[key]
        self.expected[pane] += sequence
        probe = {"key": key, "pane": pane, "expected": self.expected.copy()}
        if focus:
            probe["focus_key"] = FOCUS_NAMES[pane]
        if click is not None:
            probe["click"] = list(click)
        self.report["probes"].append(probe)

        def received():
            probe["received"] = {name: self.read(name, "input.utf16").decode("utf-16-le") for name in COLORS}
            complete = True
            for name, actual in probe["received"].items():
                try:
                    if not pane_keys_complete(actual, self.expected[name]):
                        complete = False
                except ValueError as error:
                    raise RuntimeError(f"{key} to {pane}: {name} {error}") from error
            return complete

        try:
            # The focus change and scored key travel in the same ordered input
            # stream; the key's terminal bytes are the end-to-end acknowledgement.
            if focus:
                window.key(FOCUS_KEYS[pane])
            if click is not None:
                window.click(click)
            for vk in vks:
                window.key(vk)
            window.until(received, f"{key} via ConPTY to {pane} only")
        except Exception:
            self.record_failure(window, probe, f"{key}-to-{pane}")
            raise
        if focus or click is not None:
            self.active(window, pane)
            probe["visibly_active"] = pane

    def switch_and_press(self, window):
        for pane, key in (("left", "F6"), ("right", "F7"), ("left", "F8")):
            self.press(window, pane, key, focus=True)
        # The focus-switch checks above intentionally post focus and F-key
        # together. A partially entered mapping, however, must be cancelled
        # when a new active pane arrives. Exercise the mapping on the pane
        # already confirmed active, without injecting a focus change between keys.
        self.press(window, "left", "F10-F11")
        self.press(window, "left", "F12-timeout")
        self.press(window, "left", "F12-F6")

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
            self.press(window, pane, key, click=points[pane])


def run(case, entry, binaries, output, report):
    case.mkdir()
    binary = Path(binaries["laztty.exe"]["path"])
    report["direct"] = {}
    direct = Routing(case / "direct", entry, output, report["direct"])
    build = binaries["laztty.exe"]["sha256"]
    with (session_server(binary, direct.case, output, build, "direct") as (owner, desktop),
          gui(binary, direct.case, output, desktop, "direct") as first):
        left = direct.ready(first, "left")
        direct.active(first, "left")
        first.focus_terminal()
        direct.press(first, "left", "F5")
        right = direct.split(first)
        require_children(owner, (left, right))
        direct.report.update(children=[left, right], server_pid=owner, original_gui=first.pid,
                             loaded_runtime=loaded_runtime(owner, binaries))
        direct.switch_and_press(first)
        direct.click_and_press(first)
    print("Direct launch: keys reached only the selected pane", flush=True)

    report["reattached"] = {}
    attached = Routing(case / "session", entry, output, report["reattached"])
    name = f"desktop-{uuid4().hex}"
    with session_server(binary, attached.case, output, build, "session", name=name) as (owner, desktop):
        with gui(binary, attached.case, output, desktop, "session-new", "session", "new", name) as original:
            left = attached.ready(original, "left")
            attached.active(original, "left")
            right = attached.split(original)
            require_children(owner, (left, right))
            attached.report.update(children=[left, right], original_gui=original.pid, server_pid=owner,
                                   loaded_runtime=loaded_runtime(owner, binaries))
        with gui(binary, attached.case, output, desktop, "session-attach", "session", "attach", name) as reopened:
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
