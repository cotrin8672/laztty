# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Compare native snap, PTY resize, and pending shell input in both personal profiles."""

import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import sys
import tempfile
import time

from bench_windows import ROOT, activate, capture, executable, wait_until
from check_daily_windows import chord
from check_edit_keys_windows import type_words, window
from check_windows import wait_file
from compare_windows import window_rect

user = ctypes.windll.user32
WIN, LEFT, RIGHT = 0x5B, 0x25, 0x27


def child(word):
    cols, rows = os.get_terminal_size()
    red = int(Path("marker").read_text())
    mark = f"\x1b[48;2;{red};75;123m    \x1b[0m"
    print(f"\x1b[2J\x1b[H{mark}\x1b[{rows};1H{mark}\x1b[2;1H", end="", flush=True)
    Path("result.json").write_text(json.dumps({"word": word, "grid": [cols, rows]}))
    release = Path("release")
    wait_until(release.exists, 6, "parent pixel capture")
    release.unlink()
    print("\x1b[2J\x1b[H", end="", flush=True)


def painted_rows(hwnd, red):
    image = capture(hwnd).convert("RGB")
    # Sample the body clear of rounded DWM corners and any left sidebar.
    target = (red, 75, 123)
    marker_x = next(
        (x for y in range(min(image.height, 80)) for x in range(image.width) if image.getpixel((x, y)) == target),
        None,
    )
    if marker_x is None:
        return None
    marker = [y for y in range(image.height) if image.getpixel((marker_x, y)) == target]
    if not marker or marker[-1] - marker[0] < image.height // 2:
        return None
    return (min(marker), max(marker))


def geometry(hwnd):
    frame = wintypes.RECT()
    hr = ctypes.windll.dwmapi.DwmGetWindowAttribute(hwnd, 9, ctypes.byref(frame), ctypes.sizeof(frame))
    if hr:
        raise OSError(f"DwmGetWindowAttribute failed: {hr:#x}")
    return {
        "outer": window_rect(hwnd),
        "visible": (frame.left, frame.top, frame.right, frame.bottom),
        "client": window_rect(hwnd, True),
    }


def check(host, binary, directory):
    (directory / "probe.nu").write_text(
        f"def probe [word: string] {{ ^'{sys.executable}' '{Path(__file__).resolve()}' --child $word }}\n"
        "'ok' | save -f ready\n",
        encoding="utf-8",
    )
    results = {}
    with window(host, binary, directory, [executable("nu"), "--no-history", "-e", "source probe.nu"]) as hwnd:
        wait_file(directory / "ready", "ok")
        wait_until(lambda: user.IsZoomed(hwnd), 5, "maximized startup")
        user.ShowWindow(hwnd, 9)  # SW_RESTORE
        wait_until(lambda: not user.IsZoomed(hwnd), 3, "normal startup rectangle")
        user.SetWindowPos(hwnd, None, 120, 100, 0, 0, 0x15)  # same monitor and origin
        activate(hwnd)
        initial = geometry(hwnd)
        fullscreen = (0x11, 0x10, ord("N"))
        zoom, reset = (0x11, 0x6B), (0x11, ord("0"))
        transitions = [
            ("initial", ()),
            ("left", (WIN, LEFT)), ("restoreleft", (WIN, RIGHT)),
            ("right", (WIN, RIGHT)), ("restoreright", (WIN, LEFT)),
            ("snapagain", (WIN, LEFT)), ("fullscreen", fullscreen),
            ("snapzoom", zoom), ("snapreset", reset), ("afterfullscreen", fullscreen),
            ("maximized", (WIN, 0x26)), ("fullfrommax", fullscreen),
            ("fullzoom", zoom), ("fullreset", reset), ("backtomax", fullscreen),
        ]
        for red, (stage, keys) in enumerate(transitions, start=180):
            (directory / "marker").write_text(str(red))
            # Split one command across every window transition.
            type_words(hwnd, "probe ba")
            if keys:
                before = geometry(hwnd)
                chord(hwnd, *keys)
                if keys not in (zoom, reset):
                    wait_until(lambda: geometry(hwnd) != before, 3, stage)
                time.sleep(.35)  # window manager animation and PTY resize
                activate(hwnd)
            current = geometry(hwnd)
            type_words(hwnd, "ck")
            chord(hwnd, 13)
            result = directory / "result.json"
            reply = json.loads(wait_file(result))
            result.unlink()
            assert reply["word"] == "back", (stage, reply)
            try:
                painted = wait_until(lambda: painted_rows(hwnd, red), 3, "first and last grid rows")
            finally:
                (directory / "release").touch()
            results[stage] = {**current, "grid": reply["grid"], "painted": painted}
            print(host, stage, results[stage], flush=True)
            if stage.startswith("restore"):
                assert current == initial, (host, stage, current, initial)
        type_words(hwnd, "exit")
        chord(hwnd, 13)
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--interactive", action="store_true",
                        help="allow fullscreen/snapping, foreground input and desktop capture")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--child")
    args = parser.parse_args()
    if args.child is not None:
        child(args.child)
        sys.exit()
    if not args.interactive:
        parser.error("desktop checks require --interactive; they toggle fullscreen, send input and capture the screen")
    user.SetProcessDPIAware()
    results = {}
    for host in ("wezterm", "laztty"):
        with tempfile.TemporaryDirectory(prefix="laztty-snap-") as temp:
            results[host] = check(host, args.binary.resolve(), Path(temp))
    for stage, expected in results["wezterm"].items():
        actual = results["laztty"][stage]
        assert actual == expected, (stage, expected, actual)
    reference = results["wezterm"]
    left, right = (reference[side]["visible"] for side in ("left", "right"))
    assert left[1] == right[1] and left[2] == right[0] and left[3] == right[3]
    assert reference["maximized"] == reference["backtomax"]
    assert reference["fullscreen"] == reference["snapreset"]
    assert reference["fullfrommax"] == reference["fullreset"]
