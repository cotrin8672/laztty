# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Compare diagnostic underline shapes and colors on the two terminal windows."""

import argparse
import ctypes
import sys
import tempfile
import time
from pathlib import Path

from bench_windows import ROOT, capture, executable, wait_until
from check_daily_windows import chord
from check_edit_keys_windows import window
from check_windows import wait_file

BG = (13, 17, 23)
INK = (255, 64, 128)
EVIDENCE = ROOT / "target/measurements/underlines"


def draw():
    kernel = ctypes.windll.kernel32
    handle = kernel.GetStdHandle(-11)
    mode = ctypes.c_ulong()
    assert kernel.GetConsoleMode(handle, ctypes.byref(mode))
    assert kernel.SetConsoleMode(handle, mode.value | 4)
    sys.stdout.write("\x1b[2J\x1b[H\x1b[?25l")
    for style in range(1, 6):
        sys.stdout.write(
            f"\x1b[{style};1H\x1b[48;2;13;17;23;38;2;192;192;192;58:2::255:64:128;4:{style}m"
            + " " * 20
            + "|\x1b[0m"
        )
    sys.stdout.flush()
    input()


def masks(image):
    # Detect the explicit background to measure in physical pixels at the current font size.
    x = 20
    y0 = next(y for y in range(80) if image.getpixel((x, y)) == BG)
    # A solid underline also spans the whole row. Find the end of all five colored bands.
    bottom = (
        max(
            y
            for y in range(y0, y0 + 180)
            if any(image.getpixel((i, y)) == BG for i in range(9, 110))
        )
        + 1
    )
    height = round((bottom - y0) / 5)
    rows = []
    for style in range(5):
        pattern = []
        for y in range(y0 + height * style, y0 + height * (style + 1)):
            line = ""
            for i in range(9, 81):
                r, g, b = image.getpixel((i, y))[:3]
                line += "#" if r - g > 35 and b - g > 8 else "."
            pattern.append(line)
        rows.append(pattern)
    return rows


def place(hwnd):
    user = ctypes.windll.user32
    user.ShowWindow(hwnd, 9)
    assert user.SetWindowPos(hwnd, -1, 40, 45, 730, 500, 0x0010)
    time.sleep(0.3)


def run(host, binary, tmp):
    with window(host, binary, tmp, [sys.executable, __file__, "--draw"]) as hwnd:
        place(hwnd)

        def ready():
            im = capture(hwnd).convert("RGB")
            return im if BG in im.crop((0, 0, 140, 160)).get_flattened_data() else None

        try:
            image = wait_until(ready, 10, "underline bands")
            image.crop((0, 0, 200, 140)).save(EVIDENCE / f"{host}.png")
            rows = masks(image)
        finally:
            chord(hwnd, 13)
        for name, pattern in zip(
            ("single", "double", "curly", "dotted", "dashed"), rows
        ):
            print(host, name, *[s[:32] for s in pattern if "#" in s], flush=True)
    assert (
        all("#" in "".join(row) for row in rows) and len(set(map(tuple, rows))) == 5
    ), host
    return rows


def editor(host, binary, tmp):
    script = tmp / "diagnostic.lua"
    script.write_text(
        """
vim.opt.termguicolors = true
vim.opt.number = false
vim.opt.relativenumber = false
vim.opt.signcolumn = 'no'
vim.api.nvim_buf_set_lines(0, 0, -1, false, {'ordinary text', '日本語 diagnostic range', 'ordinary text'})
vim.diagnostic.config({underline=true, signs=false, virtual_text=false, virtual_lines=false})
vim.api.nvim_set_hl(0, 'DiagnosticUnderlineError', {undercurl=true, sp='#ff4080'})
vim.diagnostic.set(vim.api.nvim_create_namespace('laztty-check'), 0, {
  {lnum=1, col=0, end_lnum=1, end_col=#'日本語 diagnostic', severity=vim.diagnostic.severity.ERROR, message='example'},
})
vim.keymap.set('n', '<F7>', '<cmd>qa!<cr>')
vim.fn.writefile({'ok'}, 'ready')
""",
        encoding="utf-8",
    )
    with window(
        host, binary, tmp, [executable("nvim"), "-n", "-i", "NONE", "-S", script]
    ) as hwnd:
        wait_file(tmp / "ready", "ok")
        place(hwnd)

        def diagnostic():
            im = capture(hwnd).convert("RGB").crop((0, 0, 360, 130))
            colored = [
                (x, y)
                for y in range(im.height)
                for x in range(im.width)
                if im.getpixel((x, y)) == INK
            ]
            if len(colored) < 15:
                return None
            return im, colored

        try:
            im, points = wait_until(diagnostic, 10, "Neovim diagnostic underline color")
            im.save(EVIDENCE / f"{host}-nvim.png")
            print(
                host,
                "Neovim underline",
                min(x for x, y in points),
                max(x for x, y in points),
                sorted({y for x, y in points}),
                flush=True,
            )
        finally:
            chord(hwnd, 0x76)
            time.sleep(0.4)
    top = min(y for _, y in points)
    return [(x, y - top) for x, y in points]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--draw", action="store_true")
    parser.add_argument(
        "--hosts",
        nargs="+",
        choices=["wezterm", "laztty"],
        default=["wezterm", "laztty"],
    )
    parser.add_argument(
        "--binary", type=Path, default=ROOT / "target/windows-x64/daily/laztty.exe"
    )
    args = parser.parse_args()
    if args.draw:
        draw()
    else:
        ctypes.windll.user32.SetProcessDpiAwarenessContext(-4)
        EVIDENCE.mkdir(parents=True, exist_ok=True)
        results = {}
        for host in args.hosts:
            with tempfile.TemporaryDirectory() as temp:
                results[host] = (
                    run(host, args.binary.resolve(), Path(temp)),
                    editor(host, args.binary.resolve(), Path(temp)),
                )
        if len(results) == 2:
            assert results["wezterm"] == results["laztty"], (
                "underline masks or diagnostic range differ"
            )
