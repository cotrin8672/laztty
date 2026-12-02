# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise an actual laztty HWND, Nushell, Neovim, fzf and ordinary CLI commands."""
import argparse
import ctypes
from ctypes import wintypes
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import psutil

from bench_windows import ROOT, capture, executable, find_window, place_on_screen, wait_until

user = ctypes.windll.user32


def key(hwnd, vk):
    scan = user.MapVirtualKeyW(vk, 0)
    for msg, flags in ((0x100, 0), (0x101, 3 << 30)):
        if not user.PostMessageW(hwnd, msg, vk, 1 | scan << 16 | flags):
            raise ctypes.WinError()


def type_text(hwnd, text):
    encoded = text.encode("utf-16-le")
    for pos in range(0, len(encoded), 2):
        if not user.PostMessageW(hwnd, 0x102, int.from_bytes(encoded[pos:pos + 2], "little"), 1):
            raise ctypes.WinError()


def command(hwnd, text):
    type_text(hwnd, text)
    key(hwnd, 13)


def wait_file(path, expected=None):
    def read():
        if path.exists():
            text = path.read_text(encoding="utf-8-sig", errors="replace").strip()
            if text and (expected is None or expected in text):
                return text
        return None
    return wait_until(read, 10, f"{path.name} containing {expected!r}")


def child_named(root, name):
    return any(p.name().lower() == name for p in root.children(recursive=True) if p.is_running())


def run(binary, evidence):
    evidence.mkdir(parents=True, exist_ok=True)
    ctypes.windll.user32.SetProcessDPIAware()
    with tempfile.TemporaryDirectory(prefix="laztty-gui-", ignore_cleanup_errors=True) as tmp:
        cwd = Path(tmp)
        (cwd / "fixture.txt").write_text("alpha\nunique_match /\\ 日本語\nomega\n", encoding="utf-8")
        proc = subprocess.Popen([str(binary), "--no-config", "--", executable("nu"), "-n", "--no-history"], cwd=cwd)
        hwnd = None
        try:
            hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 20, "laztty window")
            place_on_screen(hwnd)
            shell = psutil.Process(proc.pid)
            wait_until(lambda: child_named(shell, "nu.exe"), 10, "Nushell")
            time.sleep(0.6)
            command(hwnd, "rg -n unique_match fixture.txt | save -f rg.txt")
            print("Nushell / ripgrep:", wait_file(cwd / "rg.txt", "2:unique_match"), flush=True)
            command(hwnd, "git --version | save -f git.txt")
            print("Git:", wait_file(cwd / "git.txt", "git version"), flush=True)
            command(hwnd, "bat --plain --paging=never fixture.txt | save -f bat.txt")
            print("bat:", wait_file(cwd / "bat.txt", "日本語"), flush=True)
            command(hwnd, "nvim --clean -i NONE edit.txt")
            wait_until(lambda: child_named(shell, "nvim.exe"), 10, "Neovim")
            time.sleep(0.7)
            type_text(hwnd, "iLaztty /\\  ┌────┐ 日本語 café")
            key(hwnd, 27)
            command(hwnd, ":call writefile([printf('%dx%d', &columns, &lines)], 'before.txt')")
            before = wait_file(cwd / "before.txt")
            rect = wintypes.RECT()
            if not user.GetWindowRect(hwnd, ctypes.byref(rect)):
                raise RuntimeError(f"Test window disappeared; pid={proc.pid}, exit={proc.poll()}")
            old_size = (rect.right-rect.left, rect.bottom-rect.top)
            if not user.SetWindowPos(hwnd, -1, 40, 45, old_size[0]+96, old_size[1]+50, 0x0010):
                raise ctypes.WinError()
            time.sleep(0.8)
            user.GetWindowRect(hwnd, ctypes.byref(rect))
            print("HWND resize:", old_size, "->", (rect.right-rect.left, rect.bottom-rect.top), flush=True)
            command(hwnd, ":call writefile([printf('%dx%d', &columns, &lines)], 'after.txt')")
            after = wait_file(cwd / "after.txt")
            if before == after:
                raise RuntimeError(f"Neovim failed to resize ({before} -> {after})")
            capture(hwnd).save(evidence / "neovim.png")
            command(hwnd, ":wq")
            print("Neovim edit, resize, return:", before, "->", after,
                  wait_file(cwd / "edit.txt", "日本語 café"), flush=True)
            wait_until(lambda: not child_named(shell, "nvim.exe"), 5, "Neovim exit")
            command(hwnd, "open --raw fixture.txt | fzf | save -f pick.txt")
            wait_until(lambda: child_named(shell, "fzf.exe"), 10, "fzf")
            time.sleep(0.5)
            type_text(hwnd, "omega")
            time.sleep(0.12)
            key(hwnd, 13)
            if wait_file(cwd / "pick.txt") != "omega":
                raise RuntimeError("unexpected fzf result")
            print("fzf query / Enter: omega", flush=True)
            symbols = "CLI-OK  /\\  日本語  ┌────┐   END"
            command(hwnd, f"'{symbols}' | save -f typed.txt")
            typed = wait_file(cwd / "typed.txt", "END")
            if typed != symbols:
                raise RuntimeError(f"Unicode input changed between HWND and Nushell: {typed!r} != {symbols!r}")
            command(hwnd, "open --raw typed.txt")
            time.sleep(0.2)
            capture(hwnd).save(evidence / "shell.png")
            print("Nushell Unicode input and output:", symbols, flush=True)
            command(hwnd, "exit")
            if proc.wait(timeout=6):
                raise RuntimeError("nonzero host exit status")
        except Exception:
            if hwnd and user.IsWindow(hwnd):
                try:
                    capture(hwnd).save(evidence / "failure.png")
                except (RuntimeError, OSError):
                    pass
            raise
        finally:
            if proc.poll() is None and hwnd:
                user.PostMessageW(hwnd, 0x10, 0, 0)
            try:
                proc.wait(4)
            except subprocess.TimeoutExpired:
                proc.terminate()


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--evidence", type=Path, default=ROOT / "target/measurements/gui")
    args = parser.parse_args()
    run(args.binary.resolve(), args.evidence.resolve())
