# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Verify native window styles and Lua configuration against the shipping executable."""
import argparse
import ctypes
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from bench_windows import ROOT, find_window, place_on_screen, wait_until
from check_windows import command, key, wait_file

user = ctypes.windll.user32
WS_CAPTION = 0x00C00000
WS_THICKFRAME = 0x00040000


def style(hwnd):
    return user.GetWindowLongW(hwnd, -16)


def smoke_window(binary, directory):
    # An isolated empty config directory exercises the normal first-run default.
    import os
    env = dict(os.environ, XDG_CONFIG_HOME=str(directory))
    proc = subprocess.Popen([str(binary), "--", "cmd.exe", "/d", "/q"], env=env, cwd=directory)
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 15, "default window")
        place_on_screen(hwnd)
        # Winit implements the captionless frame via WM_NCCALCSIZE. Windows
        # may retain WS_CAPTION in GWL_STYLE even with no visible title bar.
        user.ShowWindow(hwnd, 9)  # inspect the restored, resizable window
        from ctypes import wintypes
        outer = wintypes.RECT()
        origin = wintypes.POINT(0, 0)
        user.GetWindowRect(hwnd, ctypes.byref(outer))
        user.ClientToScreen(hwnd, ctypes.byref(origin))
        flags = style(hwnd)
        if origin.y - outer.top > user.GetSystemMetrics(4) // 2 or not flags & WS_THICKFRAME:
            raise RuntimeError(f"expected a captionless resize frame, top={origin.y - outer.top}, style={flags:#x}")
        for cmd, predicate, name in [
            (0xF030, lambda: user.IsZoomed(hwnd), "maximize"),
            (0xF120, lambda: not user.IsZoomed(hwnd) and not user.IsIconic(hwnd), "restore"),
            (0xF020, lambda: user.IsIconic(hwnd), "minimize"),
            (0xF120, lambda: not user.IsIconic(hwnd), "restore from taskbar"),
        ]:
            if not user.PostMessageW(hwnd, 0x112, cmd, 0):
                raise ctypes.WinError()
            wait_until(predicate, 4, name)
        command(hwnd, "echo ok> window.txt")
        wait_file(directory / "window.txt", "ok")
        command(hwnd, "exit")
        if proc.wait(5):
            raise RuntimeError("default terminal exited unsuccessfully")
        print(f"Default HWND {flags:#x}: caption absent, resizable, maximize/restore/minimize/restore passed")
    finally:
        close(proc, hwnd)


def close(proc, hwnd):
    if proc.poll() is None and hwnd:
        user.PostMessageW(hwnd, 0x10, 0, 0)
    try:
        proc.wait(4)
    except subprocess.TimeoutExpired:
        proc.terminate()
        proc.wait(5)


def configured_window(binary, directory):
    import os
    from check_daily_windows import chord
    from bench_windows import activate

    config = directory / "laztty/laztty.lua"
    config.parent.mkdir(exist_ok=True)
    guide = ROOT / "guide/docs/config"
    def examples(page):
        import re
        return re.findall(r"```lua\n(.*?)```", (guide / page).read_text(encoding="utf-8"), re.S)

    first, = examples("index.md")
    keymap = examples("keys.md")[0]
    source = first.replace("return config", "\n".join(examples("appearance.md")) + "\nreturn config")
    config.write_text(source, encoding="utf-8")
    proc = subprocess.Popen([str(binary)], cwd=directory, env=dict(os.environ, XDG_CONFIG_HOME=str(directory)))
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 20, "Lua window")
        activate(hwnd)
        def state(name):
            command(hwnd, "{ pid: $nu.pid, width: (term size).columns } | to json -r | save -f " + name)
            import json
            return json.loads(wait_file(directory / name))
        import psutil
        from check_windows import child_named
        wait_until(lambda: child_named(psutil.Process(proc.pid), "nu.exe"), 10, "configured shell")
        time.sleep(.6)
        original = state("initial.json")
        chord(hwnd, 0x11, 0x10, ord("T"))
        assert state("unbound.json") == original
        source = source.replace("return config", keymap[keymap.index("local act"):])
        config.write_text(source, encoding="utf-8")
        time.sleep(.75)
        chord(hwnd, 0x11, 0x10, ord("T"))
        time.sleep(.75)
        tab = state("tab.json")
        assert tab["pid"] != original["pid"] and tab["width"] == original["width"]
        config.write_text("return {", encoding="utf-8")
        time.sleep(.75)
        key(hwnd, 0x77)
        time.sleep(.75)
        pane = state("split.json")
        assert pane["pid"] != tab["pid"] and pane["width"] < tab["width"]
        replacement = config.with_suffix(".tmp")
        replacement.write_text(source.replace("config.font_size = 13.5", "config.font_size = 20"), encoding="utf-8")
        replacement.replace(config)
        key(hwnd, 0x78)
        time.sleep(.75)
        resized = state("resized.json")
        assert resized["pid"] == pane["pid"] and resized["width"] < pane["width"]
        print("Guide examples, unbound keys, tab, split, error recovery and reload passed")
    finally:
        close(proc, hwnd)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    args = parser.parse_args()
    user.SetProcessDPIAware()
    with tempfile.TemporaryDirectory(prefix="laztty-window-") as tmp:
        root = Path(tmp)
        smoke_window(args.binary.resolve(), root)
        configured_window(args.binary.resolve(), root)
