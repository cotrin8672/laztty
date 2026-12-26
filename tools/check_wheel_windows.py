# /// script
# requires-python = ">=3.11"
# dependencies = ["psutil>=6"]
# ///
"""Compare wheel input in an actual Neovim window on both Windows terminals."""
import argparse
import ctypes
from ctypes import wintypes
from pathlib import Path
import subprocess
import tempfile
import time

from win32_harness import (
    ROOT,
    activate,
    executable,
    find_window,
    wait_until,
    wezterm_start,
)


def measure(host, command, window_class, directory):
    nvim = executable("nvim")
    lines = directory / "lines.txt"
    lines.write_text("\n".join(map(str, range(1, 301))) + "\n")
    server_file = directory / "server.txt"
    setup = directory / "setup.vim"
    server_path = server_file.as_posix().replace("'", "''")
    setup.write_text(f"set mouse=\nnormal! 120Gzz\ncall writefile([v:servername], '{server_path}')\n",
                     encoding="utf-8")
    args = [nvim, "-u", "NONE", "-i", "NONE", "-n", "-S", setup, lines]
    if host == "laztty auxiliary enabled":
        config = directory / "auxiliary.ts"
        config.write_text('import { config } from "laztty";\n'
                          'config({ script: { timeLimit: 1000 }, mouse: { reportUnmodifiedAuxiliaryButtons: true } });\n',
                          encoding="utf-8")
        command = [*command, "--config-file", str(config)]
    proc = subprocess.Popen([*command, "--", *args], cwd=directory)
    rpc = []
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, window_class), 15, host)
        activate(hwnd)
        wait_until(lambda: server_file.exists() and server_file.stat().st_size, 10, "Neovim startup")
        rpc = [nvim, "--headless", "--server", server_file.read_text().strip()]

        def expr(expression):
            result = subprocess.run([*rpc, "--remote-expr", expression], check=True,
                                    capture_output=True, text=True, timeout=5)
            return (result.stdout + result.stderr).strip()

        user = ctypes.windll.user32
        point = wintypes.POINT(80, 80)
        user.ClientToScreen(hwnd, ctypes.byref(point))

        def wheel(delta, flags=0):
            if not user.PostMessageW(hwnd, 0x020a, ((delta & 0xffff) << 16) | flags,
                                     ((point.y & 0xffff) << 16) | (point.x & 0xffff)):
                raise ctypes.WinError()
            time.sleep(.18)
            return int(expr("line('.')"))

        time.sleep(.4)
        rows = [int(expr("line('.')")), wheel(-120), wheel(120)]
        print(f"{host} cursor rows (start, down, up): {rows}", flush=True)
        # Windows can deliver a single detent across multiple messages.
        if host == "laztty":
            assert [wheel(-60), wheel(-60), wheel(120), wheel(-120, 4)] == [120, 123, 120, 120]
        expr("execute('set mouse=a')")
        expr("execute('nnoremap <ScrollWheelDown> 7j')")
        time.sleep(.15)
        reported = wheel(-120)
        assert reported == 127, f"{host}: expected mapped mouse event, cursor at {reported}"
        expected = reported
        for name, down, up, mask, distance in [
                ("MiddleMouse", 0x207, 0x208, 0x10, 9),
                ("RightMouse", 0x204, 0x205, 0x02, 11),
                ("LeftMouse", 0x201, 0x202, 0x01, 5)]:
            expr(f"execute('nnoremap <{name}> {distance}j')")
            user.PostMessageW(hwnd, down, mask, (80 << 16) | 80)
            user.PostMessageW(hwnd, up, 0, (80 << 16) | 80)
            time.sleep(.15)
            pos = int(expr("line('.')"))
            if name == "LeftMouse" or host == "laztty auxiliary enabled":
                expected += distance
            assert pos == expected, f"{host} {name}: expected {expected}, got {pos}"
        if host.startswith("laztty"):
            # laztty reads Ctrl from wParam; this targets only its window and
            # does not change desktop keyboard state. WezTerm is not compared
            # here because its modifier sampling may use keyboard state.
            expr("execute('nnoremap <C-LeftMouse> 3j')")
            time.sleep(user.GetDoubleClickTime()/1000 + .05)
            for message, flags in ((0x201, 0x09), (0x202, 0x08)):
                if not user.PostMessageW(hwnd, message, flags, (100 << 16) | 100):
                    raise ctypes.WinError()
            wait_until(lambda: int(expr("line('.')")) == expected + 3, 3, f"{host} Ctrl+left click")
            expected += 3
        print(f"{host} mouse mappings passed, final cursor row {expected}", flush=True)
        return rows
    finally:
        if rpc:
            subprocess.run([*rpc, "--remote-send", "<Esc>:qa!<CR>"], capture_output=True, timeout=5)
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.terminate()
            proc.wait(5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    args = parser.parse_args()
    ctypes.windll.user32.SetProcessDPIAware()
    hosts = [
        ("WezTerm", wezterm_start('LazttyWheelCompare'), "LazttyWheelCompare"),
        ("laztty", [args.binary.resolve()], "LazttyWindow"),
        ("laztty --no-config", [args.binary.resolve(), "--no-config"], "LazttyWindow"),
        ("laztty auxiliary enabled", [args.binary.resolve()], "LazttyWindow"),
    ]
    results = []
    for host, command, window_class in hosts:
        with tempfile.TemporaryDirectory() as tmp:
            results.append(measure(host, command, window_class, Path(tmp)))
    assert results[0][1] > results[0][0] and results[0][2] == results[0][0], results
    assert all(rows == results[0] for rows in results), results
