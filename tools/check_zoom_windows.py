# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Compare cell pixels and Neovim's grid through successive font-size changes."""

import argparse
import ctypes
import json
import subprocess
import tempfile
import time
from pathlib import Path

from bench_windows import ROOT, activate, capture, executable, find_window, wait_until
from check_daily_windows import chord
from check_ime import geometry, ruler

user = ctypes.windll.user32
OPERATIONS = (
    ["start"]
    + ["increase"] * 8
    + ["decrease"] * 13
    + ["reset", "increase", "reload", "reset"]
)
SHORTCUTS = {
    "increase": (0x11, 0x6B),
    "decrease": (0x11, 0x6D),
    "reset": (0x11, ord("0")),
    "reload": (0x11, 0x10, ord("R")),
}


def measure(host, binary, directory):
    server = directory / "server"
    setup = directory / "init.vim"
    setup.write_text(
        "set termguicolors\ncall setline(1, ['    ', 'zoom'])\n"
        "highlight ZoomRuler guibg=#2276b2\ncall matchaddpos('ZoomRuler', [[1,1,4]])\n"
        "normal! 2G\ncall writefile([v:servername], 'server')\n"
    )
    cls = "WezFontZoomCompare" if host == "wezterm" else "LazttyWindow"
    args = (
        [
            executable("wezterm-gui"),
            "start",
            "--always-new-process",
            "--class",
            cls,
            "--cwd",
            str(directory),
        ]
        if host == "wezterm"
        else [binary]
    )
    previous = user.GetForegroundWindow()
    proc = subprocess.Popen(
        [*args, "--", executable("nvim"), "--clean", "-n", "-i", "NONE", "-S", setup],
        cwd=directory,
    )
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, cls)
        activate(hwnd)
        wait_until(server.exists, 10, "Neovim server")
        wait_until(lambda: user.IsZoomed(hwnd), 5, "maximized window")
        time.sleep(0.5)
        samples = []
        for operation in OPERATIONS:
            if operation in SHORTCUTS:
                chord(
                    hwnd,
                    *SHORTCUTS[operation],
                    settle=0.6 if operation == "reload" else 0.22,
                )
            shot = capture(hwnd).convert("RGB").crop((0, 0, 200, 100))
            cw, ch, x, y = ruler(shot)
            width, height, grid = geometry(hwnd, server)
            sample = [cw, ch, x, y, width, height, grid]
            samples.append(sample)
            print(host, operation, sample, flush=True)
        return samples
    finally:
        if server.exists():
            subprocess.run(
                [
                    executable("nvim"),
                    "--headless",
                    "--server",
                    server.read_text().strip(),
                    "--remote-send",
                    "<Esc>:qa!<CR>",
                ],
                check=False,
                timeout=5,
                capture_output=True,
            )
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.terminate()
            proc.wait(5)
        if previous and user.IsWindow(previous):
            user.SetForegroundWindow(previous)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=ROOT / "target/windows-x64/daily/laztty.exe"
    )
    parser.add_argument(
        "--hosts",
        nargs="+",
        choices=["wezterm", "laztty"],
        default=["wezterm", "laztty"],
    )
    args = parser.parse_args()
    user.SetProcessDpiAwarenessContext(-4)
    out = ROOT / "target/measurements/font-zoom"
    out.mkdir(parents=True, exist_ok=True)
    results = {}
    for host in args.hosts:
        with tempfile.TemporaryDirectory(prefix="laztty-zoom-") as t:
            results[host] = measure(host, args.binary.resolve(), Path(t))
        samples = results[host]
        (out / f"{host}.json").write_text(json.dumps(samples))
        assert samples[8][0] > samples[0][0] > samples[-5][0], (
            "font size did not change"
        )
        assert samples[:9] == samples[8:17][::-1], "zoom did not retrace its steps"
        reset, enlarged, reloaded, final = samples[-4:]
        assert reset == final == samples[0] and enlarged == reloaded == samples[1]
    if len(results) == 2:
        assert results["wezterm"] == results["laztty"], (
            "terminal zoom measurements differ"
        )
