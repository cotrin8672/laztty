# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Move the open Japanese IME candidate list at a live Nushell prompt between two displays."""
import argparse
import json
from pathlib import Path
import sys
import tempfile
import time

from PIL import ImageFilter, ImageGrab
from bench_windows import ROOT, executable, wait_until
from check_daily_windows import chord
from check_edit_keys_windows import type_words, window
from check_ime import color_bounds, imm, monitor_pair, move_to, physical_key, user
from check_windows import wait_file
from compare_windows import window_rect


def lower_corner(hwnd, display):
    rect, dpi = display
    move_to(hwnd, rect)
    left, top, right, bottom = window_rect(hwnd)
    # After the native DPI transition, anchor the resulting window to the corner.
    if not user.SetWindowPos(hwnd, None, rect[2] - (right-left) - 12,
                             rect[3] - (bottom-top) - 12, 0, 0, 0x15):
        raise ctypes.WinError()
    wait_until(lambda: user.GetDpiForWindow(hwnd) == dpi, 3, "destination window DPI")


def inspect(hwnd, path):
    assert user.GetForegroundWindow() == hwnd
    frame = ImageGrab.grab(bbox=window_rect(hwnd, True), all_screens=True).convert("RGB")
    frame.save(path)
    text = color_bounds(frame, (255, 189, 94), 3)
    assert text and text[1] > frame.height // 2, ("preedit missing from lower half", text, frame.size)
    # Only a large, near-white surface survives erosion. Ignore white glyphs
    # from the terminal and look near the composition's right-hand screen edge.
    scale = user.GetDpiForWindow(hwnd) / 96
    radius = round(420 * scale)
    offset = (max(0, text[0]-radius), max(0, text[1]-radius))
    region = frame.crop((*offset, frame.width, text[1]))
    white = region.convert("L").point(lambda v: 255 if v >= 249 else 0)
    popup = white.filter(ImageFilter.MinFilter(7)).getbbox()
    if popup and popup[2]-popup[0] >= 70 * scale and popup[3]-popup[1] >= 30 * scale:
        popup = tuple(v+offset[i % 2] for i, v in enumerate(popup))
        if popup[2] < text[0] or popup[0] > text[2] or text[1]-popup[3] > 40 * scale:
            popup = None
    else:
        popup = None
    return text, popup


def cancel_and_retype(hwnd, received):
    received.unlink()
    type_words(hwnd, "probe ")
    physical_key(hwnd, 0x16)
    for char in "tesuto":
        physical_key(hwnd, ord(char.upper()))
    physical_key(hwnd, 0x1b)
    for char in "nihonngo":
        physical_key(hwnd, ord(char.upper()))
    physical_key(hwnd, 0x76)  # F7 gives a deterministic result across IME dictionaries.
    physical_key(hwnd, 13)
    assert not received.exists()
    physical_key(hwnd, 0x1a)
    physical_key(hwnd, 13)
    actual = wait_file(received)
    assert actual == "ニホンゴ", actual
    print("Nushell received after cancellation:", actual, flush=True)


def check(host, binary, directory, displays, evidence):
    evidence.mkdir(parents=True, exist_ok=True)
    (directory / "setup.nu").write_text(
        "$env.PROMPT_COMMAND = {|| ''}\n$env.PROMPT_COMMAND_RIGHT = {|| ''}\n"
        "$env.PROMPT_INDICATOR = {|| '> '}\n"
        "def dims [] { term size | to json | save -f size.json; for i in 1..100 { print '.' } }\n"
        "def probe [word: string] { $word | save -f received }\n'ok' | save -f ready\n",
        encoding="utf-8",
    )
    with window(host, binary, directory, [executable("nu"), "--no-history", "-e", "source setup.nu"]) as hwnd:
        wait_file(directory / "ready", "ok")
        ime = imm.ImmGetDefaultIMEWnd(hwnd)
        if not ime or user.GetKeyboardLayout(user.GetWindowThreadProcessId(hwnd, None)) & 0xffff != 0x411:
            raise RuntimeError("Japanese input profile required")
        was_open = bool(user.SendMessageW(ime, 0x283, 5, 0))
        try:
            if was_open:
                physical_key(hwnd, 0x1a)
            user.ShowWindow(hwnd, 9)
            lower_corner(hwnd, displays[0])
            type_words(hwnd, "dims")
            physical_key(hwnd, 13)
            cols = json.loads(wait_file(directory / "size.json"))["columns"]
            prefix = "x" * max(1, cols-20)
            type_words(hwnd, "probe " + prefix)
            physical_key(hwnd, 0x16)
            for char in "nihon":
                physical_key(hwnd, ord(char.upper()))
            for _ in range(2):
                physical_key(hwnd, 0x20)
            time.sleep(.35)
            first, popup = inspect(hwnd, evidence / "source.png")
            print(host, "source", first, popup, flush=True)
            assert popup is not None, "candidate list missing before moving"
            for name, display in (("destination", displays[1]), ("returned", displays[0])):
                lower_corner(hwnd, display)
                time.sleep(.35)
                text, popup = inspect(hwnd, evidence / f"{name}.png")
                print(host, name, "DPI", user.GetDpiForWindow(hwnd), "preedit", text, "popup", popup, flush=True)
                if host == "laztty":
                    assert popup is not None, f"candidate list missing {name}"
                if display[1] != displays[0][1]:
                    width_change = (text[2]-text[0]) - (first[2]-first[0])
                    assert width_change * (display[1]-displays[0][1]) > 0, (first, text)
                if name == "returned":
                    assert text == first, (first, text)
            physical_key(hwnd, 13)  # commit composition into the unfinished command
            assert not (directory / "received").exists()
            physical_key(hwnd, 0x1a)
            type_words(hwnd, "end")
            physical_key(hwnd, 13)
            value = wait_file(directory / "received")
            assert value.startswith(prefix) and value.endswith("end"), value
            converted = value[len(prefix):-3]
            assert 1 <= len(converted) <= 3 and all('\u3040' <= c <= '\u9fff' for c in converted), converted
            print(host, "committed argument", repr(converted), flush=True)
            cancel_and_retype(hwnd, directory / "received")
        finally:
            if user.GetForegroundWindow() == hwnd:
                physical_key(hwnd, 0x1b)
                chord(hwnd, 0x11, ord("C"))
            if bool(user.SendMessageW(ime, 0x283, 5, 0)) != was_open:
                user.SendMessageW(ime, 0x283, 6, int(was_open))
            if user.GetForegroundWindow() == hwnd:
                chord(hwnd, 0x11, ord("D"))
                wait_until(lambda: not user.IsWindow(hwnd), 6, "test shell exit")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--evidence", type=Path, default=ROOT / "target/measurements/shell-ime")
    parser.add_argument("--require-mixed-dpi", action="store_true")
    args = parser.parse_args()
    user.SetProcessDpiAwarenessContext(-4)
    try:
        displays = monitor_pair(args.require_mixed_dpi)
    except RuntimeError as error:
        parser.exit(2, f"{error}\n")
    print("Displays", displays, flush=True)
    for host in ("wezterm", "laztty"):
        with tempfile.TemporaryDirectory(prefix="laztty-shell-ime-") as tmp:
            check(host, args.binary.resolve(), Path(tmp), displays, args.evidence.resolve() / host)
