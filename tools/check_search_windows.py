# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Exercise scrollback search in a shell or on a private Windows desktop."""

import argparse
import ctypes
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import traceback
from ctypes import wintypes
from itertools import groupby
from pathlib import Path
from uuid import uuid4

from bench_windows import ROOT, activate, capture, executable, find_window, wait_until
from check_config_windows import close
from check_daily_windows import chord
from check_ime import imm, physical_key, user
from check_webview_private_windows import PrivateWindow, api, input_desktop_name, thread_dpi
from check_webview_surface_windows import Console, color_bounds, write_json
from check_windows import wait_file
from webview_test_artifacts import fingerprint_bundle, verify_loaded_bundle

PRIVATE_QUERY = "workneedle"
PRIVATE_APPEND_TITLE = "Search fixture appended output"
HIGHLIGHT = (18, 212, 161)


def select_marker_word(hwnd, color):
    frame = capture(hwnd)
    y = next(y for y in range(frame.height) if frame.getpixel((2, y))[:3] == color)
    w = (
        next(x for x in range(frame.width) if frame.getpixel((x, y + 5))[:3] != color)
        // 4
    )
    point = wintypes.POINT(7 * w, y + 8)
    user.ClientToScreen(hwnd, ctypes.byref(point))
    assert user.GetForegroundWindow() == hwnd
    assert user.GetAncestor(user.WindowFromPoint(point), 2) == hwnd
    assert not user.GetAsyncKeyState(1) & 0x8000
    original = wintypes.POINT()
    user.GetCursorPos(ctypes.byref(original))
    wait_until(lambda: user.OpenClipboard(None), 2, "protect existing clipboard")
    try:
        user.SetCursorPos(point.x, point.y)
        for _ in range(2):
            user.mouse_event(2, 0, 0, 0, 0)
            user.mouse_event(4, 0, 0, 0, 0)
            time.sleep(0.055)
        time.sleep(0.2)
    finally:
        user.CloseClipboard()
        user.SetCursorPos(original.x, original.y)


def live_child(directory):
    import msvcrt

    print("\n".join(f"old row {i} 日誌" for i in range(10020)), flush=True)
    (directory / "ready").touch()
    wait_until((directory / "go").exists, 12, "search input")
    cols = os.get_terminal_size().columns
    # 'late' starts in the last two columns; its suffix wraps to the next row.
    print("\x1b[48;2;188;47;108m    \x1b[0m" + " " * (cols - 6) + "late", flush=True)
    print("other output\n" * 180, flush=True)
    k = msvcrt.getwch()
    (directory / "key").write_text(k, encoding="utf-8")


def live_search(binary, directory):
    proc = subprocess.Popen(
        [binary, "--", sys.executable, Path(__file__).resolve(), "--child", directory]
    )
    hwnd = None
    try:
        hwnd, _ = wait_until(
            lambda: find_window(proc.pid, "LazttyWindow"), 12, "live search window"
        )
        activate(hwnd)
        wait_until((directory / "ready").exists, 12, "history ready")
        chord(hwnd, 0x11, 0x10, ord("F"))
        for c in "LATE":
            chord(hwnd, ord(c), settle=0.03)
        time.sleep(0.25)
        (directory / "go").touch()

        def visible_match():
            img = capture(hwnd)
            return any(
                img.getpixel((2, y))[:3] == (188, 47, 108)
                for y in range(img.height - 27)
            )

        wait_until(visible_match, 5, "new wrapped match in live history")
        time.sleep(0.3)
        assert visible_match(), "match lost when more output scrolled in"
        chord(hwnd, 27)
        chord(hwnd, ord("Z"))
        assert wait_file(directory / "key") == "z"
        assert proc.wait(6) == 0
        print(
            "live search updated after new output; wrapped match visible, child received only z",
            flush=True,
        )
    finally:
        close(proc, hwnd)


def check(host, binary, directory, out):
    cls = "LazttyWindow" if host == "laztty" else "LazttySearchCompare"
    args = (
        [binary]
        if host == "laztty"
        else [
            executable("wezterm-gui"),
            "start",
            "--always-new-process",
            "--class",
            cls,
            "--cwd",
            str(directory),
        ]
    )
    colors = [(162, 48, 54), (50, 159, 68), (55, 84, 173)]
    lines = [f"ordinary line {i}" for i in range(260)]
    for i, color in zip([10, 110, 210], colors):
        r, g, b = color
        lines[i] = f"\x1b[48;2;{r};{g};{b}m    \x1b[0m  event 日本語 {i}"
    lines[10] += " にほん KeyTag"
    lines[110] += " needle"
    lines[210] += " keytag"
    (directory / "rows.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    (directory / "emit.nu").write_text(
        "print (open --raw rows.txt); 'ok' | save -f ready", encoding="utf-8"
    )
    (directory / "proof.nu").write_text("'pending command' | save -f proof")
    nu = subprocess.check_output(
        [executable("nu"), "-n", "-c", "$nu.current-exe"], encoding="utf-8"
    ).strip()
    proc = subprocess.Popen(
        [*args, "--", nu, "--no-history", "-e", "source emit.nu"], cwd=directory
    )
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, cls)
        activate(hwnd)
        time.sleep(1)
        wait_file(directory / "ready", "ok")

        def type_keys(line):
            for c in line:
                vk = ctypes.windll.user32.VkKeyScanW(ord(c))
                assert vk >= 0
                mods = [
                    k for flag, k in [(1, 0x10), (2, 0x11), (4, 0x12)] if vk >> 8 & flag
                ]
                chord(hwnd, *mods, vk & 255, settle=0.02)

        type_keys("source proof.nu")
        select_marker_word(hwnd, colors[-1])
        chord(hwnd, 0x11, 0x10, ord("F"))
        time.sleep(0.5)

        def marker():
            img = capture(hwnd).convert("RGB")
            scan = {img.getpixel((2, y)) for y in range(img.height - 27)}
            return next((i for i, c in enumerate(colors) if c in scan), None)

        positions = [marker()]
        capture(hwnd).save(out / f"{host}-search.png")
        for keys in [(13,), (0x11, ord("P")), (0x11, ord("N")), (0x28,)]:
            chord(hwnd, *keys)
            time.sleep(0.3)
            positions.append(marker())
        print(host, "match markers", positions, flush=True)
        assert positions == [2, 1, 0, 1, 2], positions
        chord(hwnd, 0x11, ord("U"))
        ime = imm.ImmGetDefaultIMEWnd(hwnd)
        was_open = bool(user.SendMessageW(ime, 0x283, 0x5, 0))
        try:
            if not was_open:
                physical_key(hwnd, 0x16)
            for c in "NIHON":
                physical_key(hwnd, ord(c))
            # F6 requests hiragana, independent of the PC's conversion dictionary.
            physical_key(hwnd, 0x75)
            physical_key(hwnd, 13)
            wait_until(lambda: marker() == 0, 4, "committed hiragana search")
        finally:
            if bool(user.SendMessageW(ime, 0x283, 0x5, 0)) != was_open:
                physical_key(hwnd, 0x16 if was_open else 0x1A)
        print(host, "Japanese IME search found the first marker", flush=True)
        chord(hwnd, 0x11, ord("U"))
        type_keys("keytag")
        chord(hwnd, 13)
        wait_until(lambda: marker() == 2, 4, "case-sensitive match")
        chord(hwnd, 0x11, ord("R"))
        time.sleep(0.25)
        chord(hwnd, 13)
        wait_until(lambda: marker() == 0, 4, "case-insensitive prior match")
        chord(hwnd, 0x11, ord("U"))
        chord(hwnd, 0x11, ord("R"))
        type_keys("KeyTag")
        wait_until(lambda: marker() == 0, 4, "smart-case uppercase match")
        chord(hwnd, 0x11, ord("U"))
        chord(hwnd, 0x11, ord("R"))
        type_keys("ne.dle")
        wait_until(lambda: marker() == 1, 4, "regex match")
        print(
            host,
            "case-sensitive, case-insensitive, smart-case and regex navigation passed",
            flush=True,
        )
        chord(hwnd, 27)
        time.sleep(0.2)
        chord(hwnd, 13)
        assert wait_file(directory / "proof", "pending command") == "pending command"
        type_keys("exit")
        chord(hwnd, 13)
        assert proc.wait(6) == 0
        return positions
    except Exception:
        if hwnd and user.IsWindow(hwnd):
            capture(hwnd).save(out / f"{host}-failure.png")
        raise
    finally:
        close(proc, hwnd)


def private_child(case):
    console = Console()

    def output(start, end):
        for row in range(start, end + 1):
            green, blue = divmod(row, 100)
            label = PRIVATE_QUERY if row in (45, 284, 316) else "plain"
            console.send(
                f"\x1b[48;2;139;{green + 31};{blue + 31}m      \x1b[0m row {row:03} {label}\r\n"
            )

    console.send("\x1b[?25l")
    output(1, 300)
    wait_until((case / "append").is_file, 60, "request for more output")
    output(301, 320)
    console.send(f"\x1b]2;{PRIVATE_APPEND_TITLE}\x07")
    wait_until((case / "finished").is_file, 60, "search probe shutdown")


def private_markers(image):
    rows = {}
    top = 0
    strip = (image.getpixel((4, y)) for y in range(image.height))
    for (red, green, blue), run in groupby(strip):
        bottom = top + sum(1 for _ in run)
        if red == 139 and 31 <= green <= 34 and 31 <= blue <= 130:
            rows[(green - 31) * 100 + blue - 31] = (top, bottom)
        top = bottom
    return rows


def check_private(bundle, case, desktop, report):
    launch = json.dumps([sys.executable, str(Path(__file__).resolve()), "--private-child", str(case)])
    config = f"""import {{ laztty }} from 'laztty'
laztty.opt.default_prog = {launch}
laztty.opt.font = laztty.font('Consolas')
laztty.opt.font_size = 12
laztty.opt.initial_cols = 64
laztty.opt.initial_rows = 18
laztty.opt.show_status_line = false
laztty.opt.start_maximized = false
laztty.opt.window_background_opacity = 1
laztty.opt.colors = {{ background: '#17283f', foreground: '#efefef', selection_fg: '#17283f', selection_bg: '#12d4a1' }}
laztty.keymap.set('<F9>', laztty.action.Search('CurrentSelectionOrEmptyString'))
"""
    (case / "laztty.ts").write_text(config, encoding="utf-8")
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    window = PrivateWindow(Path(bundle["laztty.exe"]["path"]), case, port, desktop)
    report["private_desktop"] = window.desktop_name
    frames = report["frames"] = {}
    window_text = api(user, "GetWindowTextW", ctypes.c_int,
                      wintypes.HWND, wintypes.LPWSTR, ctypes.c_int)

    def output_painted():
        title = ctypes.create_unicode_buffer(100)
        return window_text(window.hwnd, title, len(title)) and PRIVATE_APPEND_TITLE in title.value

    def painted(name, row, cell_width=None):
        last = None

        def compare():
            nonlocal last
            last = window.capture()
            rows = private_markers(last)
            found = color_bounds(last, HIGHLIGHT)
            expected = None
            if cell_width and row in rows:
                top, bottom = rows[row]
                # Six colored cells, then ` row NNN `, then the search term.
                expected = (15 * cell_width, top, (15 + len(PRIVATE_QUERY)) * cell_width, bottom)
            frames[name] = {
                "row": row, "visible_rows": list(rows), "client_px": last.size,
                "highlight_px": found, "expected_px": expected,
            }
            return last if row in rows and found == expected else None

        try:
            return window.until(compare, name, timeout=7)
        finally:
            if last is not None:
                last.save(case / f"{name}.png")

    try:
        initial = painted("live", 300)
        top, bottom = private_markers(initial)[300]
        middle = (top + bottom) // 2
        color = initial.getpixel((4, middle))
        width, height = initial.size
        run = next(x for x in range(4, width) if initial.getpixel((x, middle)) != color)
        assert run % 6 == 0, run
        cell_width = run // 6
        report["loaded_modules"] = verify_loaded_bundle(window.process.pid, bundle)
        window.focus_terminal()
        window.key(0x78)  # F9 starts search via the fixture keymap.
        for char in PRIVATE_QUERY:
            window.message(0x0102, ord(char), 1)  # WM_CHAR
        painted("latest", 284, cell_width)
        window.key(0x26)  # Up
        painted("older", 45, cell_width)
        (case / "append").touch()
        window.until(output_painted, "parsed output confirmed by the window title")
        painted("older-after-output", 45, cell_width)
        window.resize(width + 6 * cell_width, height)
        painted("older-after-resize", 45, cell_width)
        window.key(0x28)  # Down
        painted("latest-before-append", 284, cell_width)
        window.key(0x28)
        painted("latest-after-append", 316, cell_width)
        window.key(0x1B)  # Escape
        painted("closed", 316)
        window.key(0x78)
        painted("reopened", 316, cell_width)
    finally:
        report["terminal_exit"] = window.close()
        (case / "finished").touch()
    assert report["terminal_exit"] == 0


def private_search(binary_dir):
    assert thread_dpi(ctypes.c_void_p(-4)), ctypes.WinError(ctypes.get_last_error())
    bundle = fingerprint_bundle(binary_dir.resolve(strict=True))
    case = ROOT / "target/measurements/search" / f"private-{uuid4().hex}"
    case.mkdir(parents=True)
    desktop = input_desktop_name()
    report = {"passed": False, "binaries": bundle, "input_desktop_before": desktop}
    try:
        check_private(bundle, case, desktop, report)
        report["passed"] = True
    except Exception:
        report["error"] = traceback.format_exc()
        print(report["error"], file=sys.stderr)
    finally:
        report["input_desktop_after"] = input_desktop_name()
        report["passed"] &= report["input_desktop_after"] == desktop
        result = case / "result.json"
        write_json(result, report)
        print(result, flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=ROOT / "target/release/laztty.exe"
    )
    parser.add_argument(
        "--hosts",
        nargs="+",
        choices=["wezterm", "laztty"],
        default=["wezterm", "laztty"],
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--private", type=Path, metavar="BUNDLE_DIR",
                      help="verify painted matches in a packaged laztty on a private desktop")
    mode.add_argument("--private-child", type=Path, help=argparse.SUPPRESS)
    mode.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.private_child:
        private_child(args.private_child)
        sys.exit(0)
    if args.private:
        sys.exit(private_search(args.private))
    if args.child:
        live_child(args.child)
        sys.exit(0)
    out = ROOT / "target/measurements/search"
    out.mkdir(parents=True, exist_ok=True)
    ctypes.windll.user32.SetProcessDPIAware()
    for host in args.hosts:
        with tempfile.TemporaryDirectory(prefix="laztty-search-") as tmp:
            check(host, args.binary.resolve(), Path(tmp), out)
    if "laztty" in args.hosts:
        with tempfile.TemporaryDirectory(prefix="laztty-live-search-") as tmp:
            live_search(args.binary.resolve(), Path(tmp))
