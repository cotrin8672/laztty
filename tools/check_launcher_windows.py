# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Verify launcher input isolation and the working directory in real terminal windows."""

import argparse
import ctypes
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import psutil
from win32_harness import (
    ROOT,
    activate,
    capture,
    chord,
    find_window,
    nushell_executable,
    type_keys,
    user,
    wait_file,
    wait_until,
    wezterm_start,
)


def check(host, binary, directory, out):
    folder = directory / "日本語 work"
    folder.mkdir()
    (directory / "setup.nu").write_text(
        "cd '日本語 work'; 'ready' | save -f ready", encoding="utf-8"
    )
    (folder / "parent.nu").write_text("'parent' | save -f confirmed")
    proof = directory / "cwd.txt"
    script = directory / "child.nu"
    script.write_text(f"$env.PWD | save -f '{proof.as_posix()}'", encoding="utf-8")
    cls = "LazttyLaunchCompare" if host == "wezterm" else "LazttyWindow"
    nu = nushell_executable()
    if host == "wezterm":
        args = wezterm_start(cls, directory, options=("--config", "default_prog={'nu','--no-history'}"))
    else:
        config = directory / "test.ts"
        config.write_text("import { action, config, keymap } from \"laztty\";\n"
                          "keymap.set(\"n\", \"<F8>\", action.newTab());\n"
                          "config({ script: { timeLimit: 1000 }, shell: { program: [\"nu\", \"--no-history\"] } });\n",
                          encoding="utf-8")
        args = [binary, "--config-file", str(config)]
    previous = user.GetForegroundWindow()
    proc = subprocess.Popen(
        [*args, "--", nu, "--no-history", "-e", "source setup.nu"], cwd=directory
    )
    owned = []
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, "parent terminal")
        activate(hwnd)
        wait_file(folder / "ready", "ready")
        time.sleep(0.5)
        type_keys(hwnd, "source parent.nu")

        if host == "laztty":
            chord(hwnd, 0x77)
            time.sleep(.6)
            type_keys(hwnd, f"source '{script.as_posix()}'")
            chord(hwnd, 0x0D)
            assert Path(wait_file(proof)).resolve() == folder.resolve()
            type_keys(hwnd, "exit")
            chord(hwnd, 0x0D)
            time.sleep(.4)
            chord(hwnd, 0x0D)
            assert wait_file(folder / "confirmed", "parent") == "parent"
            return

        def launcher():
            chord(hwnd, 0x11, 0x10, ord("T"))
            time.sleep(0.35)

        launcher()
        capture(hwnd).save(out / f"{host}.png")
        type_keys(hwnd, "/no match")
        chord(hwnd, 0x1B)
        time.sleep(0.2)
        launcher()
        type_keys(hwnd, "/nw wnd")
        capture(hwnd).save(out / f"{host}-filter.png")
        chord(hwnd, 0x0D)

        def new_window():
            found = find_window(proc.pid, cls)
            return found if found and found[0] != hwnd else None

        child, pid = wait_until(new_window, 10, "new shell window")
        if pid != proc.pid:
            owned.append(psutil.Process(pid))
        activate(hwnd)
        chord(hwnd, 0x0D)
        assert wait_file(folder / "confirmed", "parent") == "parent"
        type_keys(hwnd, "exit")
        chord(hwnd, 0x0D)
        wait_until(lambda: not user.IsWindow(hwnd), 6, "parent closed")
        activate(child)
        time.sleep(0.5)
        type_keys(child, f"source '{script.as_posix()}'")
        chord(child, 0x0D)
        location = Path(wait_file(proof))
        print(
            host,
            "new shell directory:",
            location,
            "parent input preserved, child survived closing parent",
            flush=True,
        )
        assert location.resolve() == folder.resolve()
        type_keys(child, "exit")
        chord(child, 0x0D)
        wait_until(lambda: not user.IsWindow(child), 6, "new window closed")
    finally:
        for p in [
            *reversed(owned),
            *([psutil.Process(proc.pid)] if proc.poll() is None else []),
        ]:
            if p.is_running():
                descendants = p.children(recursive=True)
                for child_proc in reversed(descendants):
                    try:
                        child_proc.terminate()
                    except psutil.NoSuchProcess:
                        pass
                try:
                    p.terminate()
                except psutil.NoSuchProcess:
                    pass
                psutil.wait_procs([*descendants, p], timeout=5)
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
    sys.stdout.reconfigure(encoding="utf-8")
    user.SetProcessDPIAware()
    out = ROOT / "target/measurements/launcher"
    out.mkdir(exist_ok=True, parents=True)
    for host in args.hosts:
        with tempfile.TemporaryDirectory(prefix="laztty-launch-") as tmp:
            check(host, args.binary.resolve(), Path(tmp), out)
