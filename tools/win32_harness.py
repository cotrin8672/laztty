"""Shared Win32 window, input, process, and capture harness for Windows tool checks."""

from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import math
import os
from pathlib import Path
import shutil
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]

WS_CAPTION = 0x00C00000
WS_THICKFRAME = 0x00040000

if hasattr(ctypes, "windll"):
    user = ctypes.windll.user32
    imm = ctypes.windll.imm32
    # HWND_TOPMOST is a signed pointer-sized pseudo-handle on 64-bit Windows.
    user.SetWindowPos.argtypes = [
        wintypes.HWND,
        wintypes.HWND,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.UINT,
    ]
    user.GetForegroundWindow.restype = wintypes.HWND
    imm.ImmGetDefaultIMEWnd.restype = wintypes.HWND
else:  # pragma: no cover - non-Windows import guard
    user = None
    imm = None


class Keyboard(ctypes.Structure):
    _fields_ = [
        ("vk", wintypes.WORD),
        ("scan", wintypes.WORD),
        ("flags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("extra", ctypes.c_size_t),
    ]


class Payload(ctypes.Union):
    _fields_ = [
        ("key", Keyboard),
        (
            "mouse_size",
            ctypes.c_ubyte * (32 if ctypes.sizeof(ctypes.c_void_p) == 8 else 24),
        ),
    ]


class Input(ctypes.Structure):
    _fields_ = [("kind", wintypes.DWORD), ("payload", Payload)]


class ProbeTimeout(RuntimeError):
    """A readiness probe did not succeed before its deadline."""


def timeout_scale():
    raw = os.environ.get("LAZTTY_E2E_TIMEOUT_SCALE", "1")
    try:
        scale = float(raw)
    except ValueError:
        raise ValueError(f"LAZTTY_E2E_TIMEOUT_SCALE must be a number >= 1, got {raw!r}") from None
    if not math.isfinite(scale) or scale < 1:
        raise ValueError(f"LAZTTY_E2E_TIMEOUT_SCALE must be a finite number >= 1, got {raw!r}")
    return scale


def wait_until(fn, seconds, description, interval=0.004):
    end = time.monotonic() + seconds * timeout_scale()
    while time.monotonic() < end:
        value = fn()
        if value:
            return value
        time.sleep(interval)
    raise ProbeTimeout(f"Timed out waiting for {description}")


def pane_keys_complete(actual, expected):
    """Compare all input, including partial reads of the startup cursor reply."""
    # ConPTY can deliver its initial home-position report to the first reader.
    # It may occur once, before any keys. Keep all raw input in the test report.
    candidates = (expected, "\x1b[1;1R" + expected)
    if actual in candidates:
        return True
    if any(candidate.startswith(actual) for candidate in candidates):
        return False
    raise ValueError(f"received {actual!r}; expected {expected!r}")


def wait_file(path, expected=None, timeout=10):
    path = Path(path)

    def read():
        if path.exists():
            text = path.read_text(encoding="utf-8-sig", errors="replace").strip()
            if text and (expected is None or expected in text):
                return text
        return None

    return wait_until(read, timeout, f"{path.name} containing {expected!r}")


def executable(name):
    path = Path(shutil.which(name) or name).resolve()
    shim = path.with_suffix(".shim")
    if shim.is_file():
        for line in shim.read_text(encoding="utf-8-sig").splitlines():
            if line.startswith("path = "):
                return line.partition("=")[2].strip().strip('"')
    return str(path)


def nushell_executable():
    return subprocess.check_output(
        [executable("nu"), "-n", "-c", "$nu.current-exe"], encoding="utf-8"
    ).strip()


def wezterm_start(window_class, cwd=None, options=(), binary=None):
    cmd = [
        binary or executable("wezterm-gui"),
        *options,
        "start",
        "--always-new-process",
        "--class",
        window_class,
    ]
    if cwd is not None:
        cmd.extend(["--cwd", str(cwd)])
    return cmd


def child_named(root, name):
    return any(
        p.name().lower() == name
        for p in root.children(recursive=True)
        if p.is_running()
    )


def style(hwnd):
    return user.GetWindowLongW(hwnd, -16)


def window_rect(hwnd, client=False):
    rect = wintypes.RECT()
    if client:
        user.GetClientRect(hwnd, ctypes.byref(rect))
        pt = wintypes.POINT()
        user.ClientToScreen(hwnd, ctypes.byref(pt))
        return pt.x, pt.y, pt.x + rect.right, pt.y + rect.bottom
    user.GetWindowRect(hwnd, ctypes.byref(rect))
    return rect.left, rect.top, rect.right, rect.bottom


def find_window(pid, window_class=None):
    import psutil

    try:
        processes = {
            pid,
            *(p.pid for p in psutil.Process(pid).children(recursive=True)),
        }
    except psutil.NoSuchProcess:
        return None
    found = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def enum(hwnd, _):
        owner = wintypes.DWORD()
        user.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value in processes and user.IsWindowVisible(hwnd):
            name = ctypes.create_unicode_buffer(256)
            user.GetClassNameW(hwnd, name, len(name))
            if window_class and name.value != window_class:
                return True
            if (
                name.value not in ("ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS")
                and user.GetWindowTextLengthW(hwnd)
            ):
                found.append((hwnd, owner.value))
        return True

    user.EnumWindows(enum, 0)
    return found[0] if found else None


def place_on_screen(hwnd):
    if not user.SetWindowPos(hwnd, -1, 40, 45, 0, 0, 0x0001 | 0x0010):
        raise ctypes.WinError()


def activate(hwnd):
    if user.GetForegroundWindow() != hwnd:
        user.SetForegroundWindow(hwnd)
    if user.GetForegroundWindow() != hwnd:
        user.SwitchToThisWindow(hwnd, True)
    if user.GetForegroundWindow() != hwnd:
        # When another terminal already owns foreground, Windows may ignore
        # activation from the test process's separate input queue.
        foreground = user.GetWindowThreadProcessId(user.GetForegroundWindow(), None)
        current = ctypes.windll.kernel32.GetCurrentThreadId()
        if foreground and user.AttachThreadInput(current, foreground, True):
            try:
                user.BringWindowToTop(hwnd)
                user.SetForegroundWindow(hwnd)
            finally:
                user.AttachThreadInput(current, foreground, False)
    wait_until(lambda: user.GetForegroundWindow() == hwnd, 3, "active test window")


def visible_client(hwnd):
    rect = wintypes.RECT()
    user.GetClientRect(hwnd, ctypes.byref(rect))
    origin = wintypes.POINT()
    user.ClientToScreen(hwnd, ctypes.byref(origin))
    for x, y in [
        (5, 5),
        (rect.right - 6, 5),
        (5, rect.bottom - 6),
        (rect.right // 2, rect.bottom // 2),
        (rect.right - 6, rect.bottom - 6),
    ]:
        point = wintypes.POINT(origin.x + x, origin.y + y)
        covering = user.GetAncestor(user.WindowFromPoint(point), 2)
        if covering != hwnd:
            name = ctypes.create_unicode_buffer(128)
            user.GetClassNameW(covering, name, len(name))
            raise RuntimeError(
                f"Test window occluded at ({point.x}, {point.y}) by {name.value!r}"
            )
    return (origin.x, origin.y, origin.x + rect.right, origin.y + rect.bottom)


def capture(hwnd):
    from PIL import ImageGrab

    return ImageGrab.grab(bbox=visible_client(hwnd), all_screens=True)


def close(proc, hwnd):
    if proc.poll() is None and hwnd:
        user.PostMessageW(hwnd, 0x10, 0, 0)
    try:
        proc.wait(4)
    except subprocess.TimeoutExpired:
        proc.terminate()
        proc.wait(5)


def key(hwnd, vk):
    scan = user.MapVirtualKeyW(vk, 0)
    for msg, flags in ((0x100, 0), (0x101, 3 << 30)):
        if not user.PostMessageW(hwnd, msg, vk, 1 | scan << 16 | flags):
            raise ctypes.WinError()


def type_text(hwnd, text):
    encoded = text.encode("utf-16-le")
    for pos in range(0, len(encoded), 2):
        if not user.PostMessageW(
            hwnd, 0x102, int.from_bytes(encoded[pos : pos + 2], "little"), 1
        ):
            raise ctypes.WinError()


def command(hwnd, text):
    type_text(hwnd, text)
    key(hwnd, 13)


def chord(hwnd, *keys, settle=0.12):
    if user.GetForegroundWindow() != hwnd:
        raise RuntimeError("Test window lost foreground")
    transitions = [(vk, 0) for vk in keys] + [(vk, 2) for vk in reversed(keys)]
    events = (Input * len(transitions))()
    for idx, (vk, flags) in enumerate(transitions):
        scan = user.MapVirtualKeyW(vk, 4)  # MAPVK_VK_TO_VSC_EX
        if scan >> 8 == 0xE0:
            flags |= 1  # KEYEVENTF_EXTENDEDKEY, e.g. the dedicated arrows
        events[idx] = Input(1, Payload(key=Keyboard(vk, scan & 255, flags, 0, 0)))
    if user.SendInput(len(events), events, ctypes.sizeof(Input)) != len(events):
        raise ctypes.WinError()
    time.sleep(settle)


def physical_key(hwnd, vk):
    if user.GetForegroundWindow() != hwnd:
        raise RuntimeError("Test HWND lost foreground; stopping input")
    scan = user.MapVirtualKeyW(vk, 0)
    events = (Input * 2)(
        *[Input(1, Payload(key=Keyboard(vk, scan, flags, 0, 0))) for flags in (0, 2)]
    )
    if user.SendInput(2, events, ctypes.sizeof(Input)) != 2:
        raise ctypes.WinError()
    time.sleep(0.08)


def type_words(hwnd, text):
    for char in text:
        chord(hwnd, ord(char.upper()), settle=0.015)


def type_keys(hwnd, text, settle=0.018):
    for char in text:
        vk = user.VkKeyScanW(ord(char))
        assert vk != -1, f"VkKeyScanW could not map {char!r}"
        mods = [
            mod for i, mod in enumerate((0x10, 0x11, 0x12)) if (vk >> 8) & (1 << i)
        ]
        chord(hwnd, *mods, vk & 255, settle=settle)


@contextmanager
def window(host, binary, directory, child):
    cls = "LazttyEditKeys" if host == "wezterm" else "LazttyWindow"
    args = wezterm_start(cls, directory) if host == "wezterm" else [binary]
    previous = user.GetForegroundWindow()
    proc = subprocess.Popen([*args, "--", *child], cwd=directory)
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, cls)
        activate(hwnd)
        yield hwnd
        proc.wait(8)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(5)
        if previous and user.IsWindow(previous):
            user.SetForegroundWindow(previous)


def monitor_pair(require_mixed=False):
    monitors = []
    callback = ctypes.WINFUNCTYPE(
        wintypes.BOOL,
        wintypes.HANDLE,
        wintypes.HDC,
        ctypes.POINTER(wintypes.RECT),
        wintypes.LPARAM,
    )

    @callback
    def record(monitor, dc, rect, data):
        r = rect.contents
        x, y = wintypes.UINT(), wintypes.UINT()
        hr = ctypes.windll.shcore.GetDpiForMonitor(
            wintypes.HANDLE(monitor), 0, ctypes.byref(x), ctypes.byref(y)
        )
        monitors.append(((r.left, r.top, r.right, r.bottom), x.value if hr == 0 else 0))
        return True

    if not user.EnumDisplayMonitors(None, None, record, 0):
        raise ctypes.WinError()
    if len(monitors) < 2 or any(not dpi for _, dpi in monitors):
        raise RuntimeError(
            f"Two displays with readable effective DPI required: {monitors}"
        )
    first = next(m for m in monitors if m[0][:2] == (0, 0))
    second = max(
        (m for m in monitors if m != first), key=lambda m: abs(m[1] - first[1])
    )
    if require_mixed and first[1] == second[1]:
        raise RuntimeError(
            f"Different monitor scaling required; attached effective DPI: {[dpi for _, dpi in monitors]}"
        )
    return first, second


def move_to(hwnd, monitor):
    left, top, right, bottom = monitor
    if not user.SetWindowPos(
        hwnd,
        None,
        left + (right - left) // 8,
        top + (bottom - top) // 8,
        0,
        0,
        0x15,  # NOSIZE | NOZORDER | NOACTIVATE
    ):
        raise ctypes.WinError()

    def arrived():
        r = wintypes.RECT()
        user.GetWindowRect(hwnd, ctypes.byref(r))
        return (
            left <= (r.left + r.right) // 2 < right
            and top <= (r.top + r.bottom) // 2 < bottom
        )

    wait_until(arrived, 3, "IME test window on destination monitor")
    time.sleep(0.35)


def color_bounds(rgb, color, tolerance=0):
    from PIL import Image, ImageChops

    delta = ImageChops.difference(rgb, Image.new("RGB", rgb.size, color))
    r, g, b = delta.split()
    return (
        ImageChops.lighter(ImageChops.lighter(r, g), b)
        .point(lambda v: 255 if v <= tolerance else 0)
        .getbbox()
    )


def ruler(rgb):
    marker = color_bounds(rgb, (34, 118, 178))
    assert marker and (marker[2] - marker[0]) % 4 == 0, (
        "missing four-cell ruler",
        marker,
    )
    return (
        (marker[2] - marker[0]) // 4,
        marker[3] - marker[1],
        marker[0],
        marker[1],
    )
