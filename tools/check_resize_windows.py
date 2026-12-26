# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Check the child PTY and painted output while a native resize is still in progress."""
import argparse
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from win32_harness import (
    ROOT,
    ProbeTimeout,
    timeout_scale,
    activate,
    capture,
    find_window,
    user,
    visible_client,
    wait_until,
    wezterm_start,
    window_rect,
)

COLORS = [(56, 114, 178), (192, 91, 43), (28, 167, 103), (156, 83, 197), (46, 173, 177), (165, 117, 55)]


def child(directory):
    import msvcrt
    previous = None
    until = time.monotonic() + 50
    while time.monotonic() < until and not (directory / "stop").exists():
        grid = tuple(os.get_terminal_size())
        step = sum((directory / f"step-{i}").exists() for i in range(1, len(COLORS)))
        if (grid, step) != previous:
            previous = grid, step
            r, g, b = COLORS[step]
            ink = f"\x1b[48;2;{r};{g};{b}m"
            # Both spaces need to appear, one in the last column, the other
            # wrapped onto the next line by the terminal.
            print(f"\x1b[2J\x1b[H{ink}      \x1b[0m {grid}"
                  f"\x1b[3;{grid[0]}H{ink}  \x1b[0m\x1b[8;1H"
                  "0123456789\r\nabcdefghij\r\nABCDEFGHIJ\x1b[6;1H", end="", flush=True)
            (directory / f"grid-{step}-{grid[0]}-{grid[1]}").touch()
        if msvcrt.kbhit() and msvcrt.getwch() == "k":
            (directory / "input-received").touch()
        time.sleep(.02)


def latest_grid(directory, step):
    files = list(directory.glob(f"grid-{step}-*"))
    if files:
        return tuple(map(int, max(files, key=lambda f: f.stat().st_mtime_ns).name.split("-")[2:]))


def frame_rects(hwnd):
    outer = window_rect(hwnd)
    client = window_rect(hwnd, True)
    bounds = wintypes.RECT()
    if ctypes.windll.dwmapi.DwmGetWindowAttribute(hwnd, 9, ctypes.byref(bounds), ctypes.sizeof(bounds)):
        raise RuntimeError("Could not read extended frame bounds")
    return outer, client, (bounds.left, bounds.top, bounds.right, bounds.bottom)


def frame_geometry(hwnd, rects=None):
    from distribution_desktop.window import send

    outer, client, frame = rects if rects is not None else frame_rects(hwnd)

    def insets(rect):
        return client[0] - rect[0], client[1] - rect[1], rect[2] - client[2], rect[3] - client[3]

    def hit(x, y):
        # HTNOWHERE (0) is a valid reply, not evidence that delivery succeeded.
        result = ctypes.c_size_t()
        point = ((y & 0xffff) << 16) | (x & 0xffff)
        ctypes.set_last_error(0)
        if not send(hwnd, 0x84, 0, point, 0x22, 5000, ctypes.byref(result)):  # ABORTIFHUNG | ERRORONEXIT
            error = ctypes.get_last_error()
            raise RuntimeError(f"WM_NCHITTEST delivery failed at {(x, y)}: hwnd={hwnd}, "
                               f"winerror={error}, live={bool(user.IsWindow(hwnd))}")
        return ctypes.c_ssize_t(result.value).value

    left, top, right, bottom = client
    x = (left + right) // 2
    dpi = user.GetDpiForWindow(hwnd)
    corner = user.GetSystemMetricsForDpi(32, dpi) + user.GetSystemMetricsForDpi(92, dpi)
    top_height = user.GetSystemMetricsForDpi(33, dpi)
    corners = (left, left + corner, left + corner + 1, right - corner - 1, right - corner, right - 1)
    return {
        "outer insets": insets(outer), "visible insets": insets(frame),
        "client": (right - left, bottom - top),
        "top hit tests": [hit(x, top + y) for y in range(top_height * 2 + 2)],
        "corners": [hit(cx, top + 1) for cx in corners],
    }


def check_restored_grips(hwnd, label, record, send):
    """Poll geometry, not the hit-test result. All coordinates are physical pixels."""
    started = time.monotonic()
    scale = timeout_scale()
    deadline = started + 5 * scale
    restore = bool(user.IsZoomed(hwnd))
    delivered = restore_error = None
    first = previous = None
    samples = 0

    def settled():
        nonlocal first, previous, samples
        current = (bool(user.IsZoomed(hwnd)), user.GetDpiForWindow(hwnd), *frame_rects(hwnd))
        zoomed, dpi, outer, client, frame = current
        repeated = previous == current
        previous = current
        if first is None:
            first = current
        samples += 1
        # Extended frame excludes invisible resize borders. During startup or
        # restore it can still describe the previous size or monitor position.
        def inside(rect):
            l, t, r, b = rect
            return outer[0] <= l < r <= outer[2] and outer[1] <= t < b <= outer[3]
        if repeated and not zoomed and dpi and inside(client) and inside(frame):
            return outer, client, frame

    try:
        if restore:
            settled()  # Keep a pre-dispatch sample even if the receiver is not responsive.
            budget_ms = int((deadline - time.monotonic()) * 1000)
            # SendMessageTimeoutW dispatches SC_RESTORE in the window thread.
            # Delivery alone does not mean the restored geometry is observable.
            # Past queue inactivity (SMTO_ABORTIFHUNG) is not this request's timeout.
            # Send just once with our remaining deadline; a disappearing HWND is a failure.
            if sys.platform == "win32":
                ctypes.set_last_error(0)
            delivered = budget_ms > 0 and bool(send(hwnd, 0x0112, 0xF120, 0, 0x20, budget_ms, None))  # ERRORONEXIT
            if not delivered:
                if budget_ms > 0 and sys.platform == "win32":
                    restore_error = ctypes.get_last_error()  # zero means Windows supplied no reason
                raise ProbeTimeout(f"{label} did not acknowledge SC_RESTORE (winerror={restore_error})")
        rects = wait_until(settled, max(0, deadline - time.monotonic()) / scale,
                           f"{label} restored frame coordinates")
    finally:
        record("resize frame readiness", label=label, restore_requested=restore,
               restore_acknowledged=delivered, restore_winerror=restore_error, samples=samples,
               elapsed_ms=round(1000 * (time.monotonic() - started)), first=first, last=previous)
    geometry = frame_geometry(hwnd, rects)
    assert geometry["top hit tests"][1] == 12, (label, geometry)  # HTTOP
    assert (geometry["corners"][0], geometry["corners"][-1]) == (13, 14), (label, geometry)


def check_gestures(hwnd, kind, grid):
    left, top, right, _ = visible_client(hwnd)
    frame = capture(hwnd)
    cw = (right - left) // grid[0]
    marks = [y for y in range(32) if frame.getpixel((3*cw, y))[:3] == COLORS[0]]
    oy, ch = marks[0], len(marks)
    initial = window_rect(hwnd)

    def drag(keys, start, points, observe):
        assert user.GetForegroundWindow() == hwnd
        assert user.GetAncestor(user.WindowFromPoint(wintypes.POINT(*start)), 2) == hwnd
        assert all(not user.GetAsyncKeyState(k) & 0x8000 for k in (*keys, 1))
        user.SetCursorPos(*start)
        for k in keys:
            user.keybd_event(k, 0, 0, 0)
        user.mouse_event(2, 0, 0, 0, 0)
        try:
            for point in points:
                time.sleep(.12)
                user.SetCursorPos(*point)
            observe()
        finally:
            user.mouse_event(4, 0, 0, 0, 0)
            for k in reversed(keys):
                user.keybd_event(k, 0, 2, 0)
            time.sleep(.2)

    def check_block(columns):
        def selected():
            frame = capture(hwnd)
            return [[i for i in range(9) if frame.getpixel((i*cw+1, oy+row*ch+1))[:3] == (60,64,72)]
                    for row in range(7,10)]
        expected = [list(columns)] * 3
        try:
            wait_until(lambda: selected() == expected, 3, f"{kind} rectangular selection")
        except RuntimeError:
            print(kind, "sampled selection", selected(), "cell", cw, ch, "origin", oy)
            capture(hwnd).save(ROOT / "target" / f"{kind}-drag.png")
            raise
        assert window_rect(hwnd) == initial

    # Both terminals copy when the drag ends. Keep the desktop clipboard intact.
    wait_until(lambda: user.OpenClipboard(None), 2, "lock clipboard")
    try:
        edge_height = user.GetSystemMetricsForDpi(33, user.GetDpiForWindow(hwnd))  # SM_CYSIZEFRAME
        y = top + edge_height
        def first_row_selected():
            return capture(hwnd).getpixel((3*cw, oy + ch//2))[:3] == (60, 64, 72)
        drag([], (left + cw + 1, y), [(left + 5*cw - 1, y)],
             lambda: wait_until(first_row_selected, 3, f"{kind} selection beside resize edge"))
        assert window_rect(hwnd) == initial
        drag([0x12], (left+2*cw+1, top+oy+7*ch+ch//2),
             [(left+6*cw-2, top+oy+9*ch+ch//2)], lambda: check_block(range(2,6)))
        drag([0x10,0x12], (left+8*cw-2, top+oy+9*ch+ch//2),
             [], lambda: check_block(range(2,8)))
        time.sleep(user.GetDoubleClickTime()/1000 + .05)
        drag([0x12], (left+6*cw-2, top+oy+9*ch+ch//2),
             [(left+2*cw+1, top+oy+7*ch+ch//2)], lambda: check_block(range(2,6)))
        def mouse_message(message, flags, x, y):
            if not user.PostMessageW(hwnd, message, flags, ((y & 0xffff) << 16) | (x & 0xffff)):
                raise ctypes.WinError()

        # These messages target this window without changing desktop input.
        # Only laztty's Ctrl sampling from wParam is covered by this check.
        y = oy + 6*ch + ch//2
        if kind == "laztty":
            mouse_message(0x201, 0x09, cw, y)  # Ctrl+left down
            try:
                mouse_message(0x200, 0x09, 8*cw, y)
                time.sleep(.15)
                check_block(range(2,6))
            finally:
                mouse_message(0x202, 0x08, 8*cw, y)
            time.sleep(.15)
            check_block(range(2,6))
        for down, up, mask in ((0x204, 0x205, 2), (0x207, 0x208, 16)):  # right, middle
            mouse_message(down, mask, 8*cw, y)
            mouse_message(up, 0, 8*cw, y)
            time.sleep(.15)
            check_block(range(2,6))
    finally:
        user.CloseClipboard()

    def moved():
        rect = window_rect(hwnd)
        return (rect[0] >= initial[0]+50 and rect[1] >= initial[1]+20
                and rect[2]-rect[0] == initial[2]-initial[0] and rect[3]-rect[1] == initial[3]-initial[1])

    x, y = left+cw*18, top+oy+ch*6
    drag([0x11, 0x10], (x,y), [(x+10,y+5), (x+75,y+35), (x+110,y+50)],
         lambda: wait_until(moved, 3, f"{kind} Ctrl+Shift window drag"))
    before = window_rect(hwnd)
    left, top, right, _ = visible_client(hwnd)
    x, y = (left + right)//2, top + edge_height - 1
    drag([], (x, y), [(x, y - 18)], lambda: wait_until(
        lambda: window_rect(hwnd) == (before[0], before[1] - 18, before[2], before[3]),
        3, f"{kind} resize from last pixel of top edge"))
    drag([], (x, y - 18), [(x, y)], lambda: wait_until(lambda: window_rect(hwnd) == before, 3, "restore height"))
    print(kind, "Top-edge resize and first-row selection, rectangular selection and Ctrl+Shift move passed", flush=True)


def painted(hwnd, step, grid):
    from PIL import ImageChops
    if not grid:
        return False
    frame = capture(hwnd).convert("RGB")

    def matches(pixel):
        return max(abs(a - b) for a, b in zip(pixel, COLORS[step])) <= 1

    # Locate the six-cell marker and derive the cell size at the current DPI.
    strip = frame.crop((0, 0, 100, 32))
    masks = [band.point([255 if abs(n-v) <= 1 else 0 for n in range(256)])
             for band, v in zip(strip.split(), COLORS[step])]
    box = ImageChops.multiply(ImageChops.multiply(*masks[:2]), masks[2]).getbbox()
    if not box:
        return False
    x, y, right, bottom = box
    w, h = (right - x) // 6, bottom - y
    last = x + (grid[0] - 1) * w + w // 2
    if not w or last >= frame.width or y + 3 * h + h // 2 >= frame.height:
        return False
    return (matches(frame.getpixel((last, y + 2 * h + h // 2)))
            and matches(frame.getpixel((x + w // 2, y + 3 * h + h // 2))))


def row_thresholds(hwnd, directory):
    outer = window_rect(hwnd)
    client = window_rect(hwnd, True)
    extra_height = (outer[3]-outer[1]) - (client[3]-client[1])
    width = outer[2]-outer[0]
    thresholds = {}
    previous = None
    for h in range(460, 501):
        if not user.SetWindowPos(hwnd, None, 0, 0, width, h+extra_height, 0x16):
            raise ctypes.WinError()
        time.sleep(.14)
        client = window_rect(hwnd, True)
        assert client[3]-client[1] == h
        rows = latest_grid(directory, 5)[1]
        if rows != previous:
            thresholds[h] = rows
        previous = rows
    return thresholds


def measure(kind, binary, directory):
    cls = "LazttyWindow" if kind == "laztty" else "LazttyResizeCompare"
    host = [binary] if kind == "laztty" else wezterm_start(cls)
    proc = subprocess.Popen([*host, "--", sys.executable, Path(__file__).resolve(), "--child", directory])
    hwnd = None
    held = False
    previous = wintypes.POINT()
    user.GetCursorPos(ctypes.byref(previous))
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, cls)
        wait_until(lambda: latest_grid(directory, 0), 12, "child PTY")
        wait_until(lambda: user.IsZoomed(hwnd), 5, "daily startup maximized")
        time.sleep(.5)
        maximized = frame_geometry(hwnd)
        print(kind, "maximized", maximized, flush=True)
        user.PostMessageW(hwnd, 0x112, 0xf120, 0)  # SC_RESTORE
        wait_until(lambda: not user.IsZoomed(hwnd), 3, "restore from maximized")
        activate(hwnd)
        time.sleep(.4)
        restored = frame_geometry(hwnd)
        print(kind, "restored", restored, flush=True)
        # Keep the native restore size, but ensure both drag endpoints lie on screen.
        user.SetWindowPos(hwnd, -1, 90, 90, 0, 0, 0x41)
        wait_until(lambda: painted(hwnd, 0, latest_grid(directory, 0)), 3, "initial frame")
        initial = latest_grid(directory, 0)
        check_gestures(hwnd, kind, initial)
        _, _, r, b = window_rect(hwnd)
        x, y = next((x, y) for y in range(b-1, b-16, -1) for x in range(r-1, r-16, -1)
                    if user.GetAncestor(user.WindowFromPoint(wintypes.POINT(x, y)), 2) == hwnd
                    and user.SendMessageW(hwnd, 0x84, 0, (y << 16) | x) == 17)  # HTBOTTOMRIGHT
        assert not user.GetAsyncKeyState(1) & 0x8000, "left button already held"
        user.SetCursorPos(x, y)
        user.mouse_event(0x0002, 0, 0, 0, 0)
        held = True
        grids = []
        previous_grid = initial
        for step, (dx, dy) in enumerate([(110, 54), (220, 108), (55, 18), (55, 18)], 1):
            assert user.GetForegroundWindow() == hwnd
            (directory / f"step-{step}").touch()
            if step < 4:
                user.SetCursorPos(x + dx, y + dy)
                wait_until(lambda: abs(window_rect(hwnd)[2] - r - dx) < 15, 3, "native resize")
            wait_until(lambda: latest_grid(directory, step), 3, "child wrote in resize loop")
            deadline = time.monotonic() + 2
            while not (visible := painted(hwnd, step, latest_grid(directory, step))) and time.monotonic() < deadline:
                time.sleep(.08)
            grids.append(latest_grid(directory, step))
            print(f"{kind} button down: grid {grids[-1]}, wrapped marker {visible}", flush=True)
            if kind == "laztty":
                assert visible, f"{kind} failed to repaint during the drag"
            expected_direction = 1 if step <= 2 else -1 if step == 3 else 0
            for before, after in zip(previous_grid, grids[-1]):
                assert (after > before) - (after < before) == expected_direction, (previous_grid, grids[-1])
            previous_grid = grids[-1]
        user.mouse_event(0x0004, 0, 0, 0, 0)
        held = False
        (directory / "step-5").touch()
        wait_until(lambda: painted(hwnd, 5, latest_grid(directory, 5)), 3, "output after release")
        if kind == "laztty":
            user.PostMessageW(hwnd, 0x102, ord("k"), 1)
            wait_until((directory / "input-received").exists, 3, "keyboard input after release")
        print(f"{kind}: {initial} -> {grids}; output after release passed", flush=True)
        thresholds = row_thresholds(hwnd, directory)
        print(kind, "client height at row changes", thresholds, flush=True)
        return initial, maximized, restored, thresholds
    finally:
        if held:
            user.mouse_event(0x0004, 0, 0, 0, 0)
        user.SetCursorPos(previous.x, previous.y)
        (directory / "stop").touch()
        try:
            proc.wait(4)
        except subprocess.TimeoutExpired:
            if hwnd:
                user.PostMessageW(hwnd, 0x10, 0, 0)
            try:
                proc.wait(3)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(3)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--child", type=Path)
    args = parser.parse_args()
    if args.child:
        child(args.child)
    else:
        user.SetProcessDPIAware()
        restored = {}
        for kind in ("wezterm", "laztty"):
            with tempfile.TemporaryDirectory(prefix="laztty-resize-") as tmp:
                restored[kind] = measure(kind, args.binary.resolve(), Path(tmp))
        assert restored["wezterm"] == restored["laztty"], restored
