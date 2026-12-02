# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise scrollback search in a running shell and verify the command line survives it."""

import argparse
import ctypes
import os
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes
from pathlib import Path

from bench_windows import ROOT, activate, capture, executable, find_window, wait_until
from check_config_windows import close
from check_daily_windows import chord
from check_ime import imm, physical_key, user
from check_windows import wait_file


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
    parser.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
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
