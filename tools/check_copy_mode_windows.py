# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise keyboard selection in the personal WezTerm and laztty windows."""

import argparse
import ctypes
import sys
import tempfile
from pathlib import Path

from bench_windows import capture, wait_until
from check_daily_windows import chord
from check_edit_keys_windows import type_words, window
from check_windows import wait_file


def child():
    for number in range(100):
        print(f"\x1b[48;2;33;111;177m{' ' * 24}\x1b[0m {number}")
    # Leave more than a viewport of plain rows between the marker and the prompt.
    # A startup maximize can pull history back into view after the screen clear.
    for number in range(100, 200):
        print(f"output row {number}")
    print("\x1b[2J\x1b[H", end="", flush=True)
    Path("ready").touch()
    Path("received").write_text(input(), encoding="utf-8")


def check(host, binary, directory):
    with window(host, binary, directory, [sys.executable, __file__, "--child"]) as hwnd:
        wait_until((directory / "ready").exists, 8, "console child ready")

        def pixels(color):
            image = capture(hwnd).convert("RGB")
            region = image.crop((0, 40, min(image.width, 340), image.height // 2))
            return sum(count for count, rgb in region.getcolors(region.width * region.height) if rgb == color)

        marker = (33, 111, 177)
        selection = (60, 64, 72)
        type_words(hwnd, "start")
        for cancel in (True, False):
            wait_until(lambda: pixels(marker) < 300, 4, "newest screen")
            chord(hwnd, 0x11, 0x10, ord("X"))
            chord(hwnd, ord("G"))
            wait_until(lambda: pixels(marker) > 3000, 3, "history marker")
            chord(hwnd, 0x28)
            chord(hwnd, 0x28)
            chord(hwnd, 0x24)  # Home
            unselected = pixels(selection)
            chord(hwnd, 0x10, ord("V"))
            chord(hwnd, 0x28)
            wait_until(lambda: pixels(selection) > unselected + 500, 3, "line selection")
            if cancel:
                chord(hwnd, 0x1b)
            else:
                # Exercise the yank binding while reserving the user's clipboard.
                user = ctypes.windll.user32
                wait_until(lambda: user.OpenClipboard(None), 3, "temporary clipboard lock")
                try:
                    chord(hwnd, ord("Y"))
                    wait_until(lambda: pixels(marker) < 300, 3, "yank returns to prompt")
                finally:
                    user.CloseClipboard()
            wait_until(lambda: pixels(marker) < 300, 3, "return to newest screen")
        type_words(hwnd, "end")
        chord(hwnd, 13)
        assert wait_file(directory / "received") == "startend"
        print(f"{host}: history, line selection, cancel, yank and resumed input passed", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--child", action="store_true")
    parser.add_argument("--binary", type=Path)
    args = parser.parse_args()
    if args.child:
        child()
    else:
        if not args.binary:
            parser.error("--binary is required")
        for host in ("wezterm", "laztty"):
            with tempfile.TemporaryDirectory() as temp:
                check(host, args.binary.resolve(), Path(temp))
