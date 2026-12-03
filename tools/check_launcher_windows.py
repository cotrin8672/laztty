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
from bench_windows import ROOT, activate, capture, executable, find_window, wait_until
from check_daily_windows import chord
from check_windows import wait_file

user = ctypes.windll.user32


def type_keys(hwnd, text):
    for char in text:
        key = user.VkKeyScanW(ord(char))
        assert key != -1
        mods = [vk for i, vk in enumerate([0x10, 0x11, 0x12]) if (key >> 8) & (1 << i)]
        chord(hwnd, *mods, key & 255, settle=0.018)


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
    nu = subprocess.check_output(
        [executable("nu"), "-n", "-c", "$nu.current-exe"], encoding="utf-8"
    ).strip()
    if host == "wezterm":
        args = [
            executable("wezterm-gui"),
            "--config",
            "default_prog={'nu','--no-history'}",
            "start",
            "--always-new-process",
            "--class",
            cls,
            "--cwd",
            str(directory),
        ]
    else:
        profile = (ROOT / "examples/laztty.ts").read_text(encoding="utf-8")
        config = directory / "test.ts"
        config.write_text(
            profile + """
opt.default_prog = ['nu', '--no-history']
keymap.set('<F8>', action.ShowLauncher())
opt.launch_menu = [{ label: 'Command Prompt', args: ['cmd.exe', '/d'] }]
""", encoding="utf-8",
        )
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

        def launcher():
            if host == "wezterm":
                chord(hwnd, 0x11, 0x10, ord("T"))
            else:
                chord(hwnd, 0x77)  # F8 in this fixture's launch-menu configuration.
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
        if host == "laztty":
            chord(child, 0x77)
            time.sleep(0.2)
            type_keys(child, "1")
            grand, grand_pid = wait_until(
                lambda: f if (f := find_window(pid, cls)) and f[0] != child else None,
                10,
                "configured shell",
            )
            owned.append(psutil.Process(grand_pid))
            activate(grand)
            time.sleep(0.4)
            type_keys(grand, "echo ok>menu.txt")
            chord(grand, 0x0D)
            assert wait_file(folder / "menu.txt") == "ok"
            type_keys(grand, "exit")
            chord(grand, 0x0D)
            wait_until(lambda: not user.IsWindow(grand), 5, "configured shell closed")
            activate(child)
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
