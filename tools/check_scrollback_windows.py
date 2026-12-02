# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Read numbered lines from the visible desktop during scrolling, output and history clearing."""

import argparse
import ctypes
import sys
import tempfile
import time
from itertools import groupby
from pathlib import Path

from bench_windows import ROOT, capture, executable, wait_until
from check_daily_windows import chord
from check_edit_keys_windows import type_words, window
from check_windows import wait_file


def output(first, last):
    for i in range(first, last + 1):
        print(f"\x1b[48;2;139;{32 + i // 128};{32 + i % 128}m      \x1b[0m row {i}")
    sys.stdout.flush()


def child():
    output(1, 300)
    Path("ready").touch()
    wait_until(Path("more").exists, 30, "parent read history")
    output(301, 400)
    Path("written").touch()
    wait_until(Path("finish").exists, 30, "parent checked new output")


def visible_rows(hwnd):
    image = capture(hwnd).convert("RGB")
    strip = (image.getpixel((4, y)) for y in range(image.height))
    return tuple(
        (g - 32) * 128 + b - 32
        for (r, g, b), _ in groupby(strip)
        if r == 139 and 32 <= g <= 35 and 32 <= b < 160
    )


def wait_rows(hwnd, predicate, description):
    def read():
        rows = visible_rows(hwnd)
        if rows and predicate(rows):
            return rows

    return wait_until(read, 5, description)


def check(host, binary, directory):
    python = Path(sys.executable).as_posix().replace("'", "''")
    script = Path(__file__).resolve().as_posix().replace("'", "''")
    nvim = Path(executable("nvim")).as_posix().replace("'", "''")
    (directory / "edit.vim").write_text(
        "call setline(1, 'retained')\n"
        "nnoremap <C-K> :call writefile(['leak'], 'leaked')<CR>\n"
        "nnoremap <C-S-K> :call writefile(['leak'], 'leaked')<CR>\n"
        "autocmd VimEnter * call writefile(['ok'], 'editor')\n",
        encoding="utf-8",
    )
    (directory / "run.nu").write_text(
        f"def probe [] {{ 'ok' | save -f executed }}\n"
        f"def refill [] {{ ^'{python}' '{script}' --refill }}\n"
        f"def edit [] {{ ^'{nvim}' --clean -n -i NONE -S edit.vim saved.txt; 'ok' | save -f closed }}\n"
        f"^'{python}' '{script}' --child\n"
        "'ok' | save -f prompt\n",
        encoding="utf-8",
    )
    with window(
        host,
        binary,
        directory,
        [executable("nu"), "--no-history", "-e", "source run.nu"],
    ) as hwnd:
        wait_until((directory / "ready").exists, 12, "initial output")
        bottom = wait_rows(hwnd, lambda rows: rows[-1] == 300, "row 300 painted")
        chord(hwnd, 0x10, 0x21)
        past = wait_rows(hwnd, lambda rows: rows[-1] < bottom[-1], "PageUp")
        (directory / "more").touch()
        wait_until((directory / "written").exists, 5, "new output")
        time.sleep(0.4)
        assert visible_rows(hwnd) == past, "new output displaced the lines being read"
        (directory / "finish").touch()
        wait_file(directory / "prompt", "ok")
        time.sleep(0.4)
        assert visible_rows(hwnd) == past, "return to shell displaced scrollback"
        chord(hwnd, 0x11, 0x10, ord("F"))
        time.sleep(0.3)
        opening = visible_rows(hwnd)
        type_words(hwnd, "row 50")
        match_rows = wait_rows(hwnd, lambda rows: 50 in rows, "older search match")
        chord(hwnd, 27)
        closed = visible_rows(hwnd)
        assert closed[0] == match_rows[0] and opening[0] == past[0]
        type_words(hwnd, "p")
        live = wait_rows(
            hwnd, lambda rows: rows[-1] == 400, "typing returned to the prompt"
        )
        chord(hwnd, 8)
        chord(hwnd, 0x11, 0x10, ord("F"))
        reopened = wait_rows(
            hwnd, lambda rows: 50 in rows, "last search reopened from prompt"
        )
        chord(hwnd, 0x11, ord("U"))
        type_words(hwnd, "nohitsneedle")
        time.sleep(0.4)
        missing = visible_rows(hwnd)
        chord(hwnd, 27)
        print(
            host,
            "search opened",
            opening[:1],
            "found",
            match_rows[:1],
            "escaped",
            closed[:1],
            "reopened",
            reopened[:1],
            "no match",
            missing[:1],
            flush=True,
        )
        assert visible_rows(hwnd) == live and missing[0] == live[0]
        type_words(hwnd, "pr")
        chord(hwnd, 0x10, 0x21)
        before_clear = visible_rows(hwnd)
        chord(hwnd, 0x11, 0x10, ord("K"))
        after_clear = visible_rows(hwnd)
        chord(hwnd, 0x10, 0x21)
        after_page = visible_rows(hwnd)
        print(
            host,
            "PageUp",
            bottom[0],
            "->",
            past[0],
            "after output",
            past[0],
            "typed",
            live[0],
            "clear",
            before_clear[:1],
            after_clear[:1],
            after_page[:1],
            flush=True,
        )
        type_words(hwnd, "obe")
        chord(hwnd, 13)
        wait_file(directory / "executed", "ok")
        assert before_clear != live and after_clear == after_page == live
        type_words(hwnd, "refill")
        chord(hwnd, 13)
        wait_rows(hwnd, lambda rows: rows[-1] == 200, "new output painted after clear")
        type_words(hwnd, "edit")
        chord(hwnd, 13)
        wait_file(directory / "editor", "ok")
        chord(hwnd, 0x11, 0x10, ord("K"))
        chord(hwnd, 0x10, ord("A"))
        type_words(hwnd, "x")
        chord(hwnd, 27)
        chord(hwnd, 0x10, ord("Z"))
        chord(hwnd, 0x10, ord("Z"))
        wait_file(directory / "closed", "ok")
        assert wait_file(directory / "saved.txt") == "retainedx"
        assert not (directory / "leaked").exists()
        bottom_after_editor = visible_rows(hwnd)
        chord(hwnd, 0x10, 0x21)
        past_after_editor = visible_rows(hwnd)
        assert past_after_editor[0] < bottom_after_editor[0]
        print(
            host,
            "after editor",
            bottom_after_editor[:1],
            past_after_editor[:1],
            flush=True,
        )
        if host == "laztty":
            chord(hwnd, 0x11, 0x10, ord("P"))
            type_words(hwnd, "clear scrollback")
            chord(hwnd, 13)
            wait_rows(
                hwnd,
                lambda rows: rows == bottom_after_editor,
                "palette cleared history",
            )
            chord(hwnd, 0x10, 0x21)
            assert visible_rows(hwnd) == bottom_after_editor
        type_words(hwnd, "exit")
        chord(hwnd, 13)
    return (
        bottom[0] - past[0],
        50 - match_rows[0],
        50 - reopened[0],
        bottom_after_editor[0] - past_after_editor[0],
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--child", action="store_true")
    parser.add_argument("--refill", action="store_true")
    parser.add_argument(
        "--binary", type=Path, default=ROOT / "target/windows-x64/daily/laztty.exe"
    )
    args = parser.parse_args()
    if args.child:
        child()
    elif args.refill:
        output(1, 200)
    else:
        ctypes.windll.user32.SetProcessDpiAwarenessContext(-4)
        distances = []
        for host in ("wezterm", "laztty"):
            with tempfile.TemporaryDirectory() as directory:
                distances.append(check(host, args.binary.resolve(), Path(directory)))
        assert distances[0] == distances[1], distances
