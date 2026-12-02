# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Verify native window styles and the startup Lua API against the shipping executable."""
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
        flags = style(hwnd)
        if flags & WS_CAPTION == WS_CAPTION or not flags & WS_THICKFRAME:
            raise RuntimeError(f"expected a resizable captionless default, style={flags:#x}")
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


def lua_window(binary, directory):
    config = directory / "custom.lua"
    config.write_text(r"""local l = require('laztty')
local c = l.config_builder()
c.font = l.font('Cascadia Mono')
c.font_size = 14
c.window_decorations = 'RESIZE'
c.window_background_opacity = 0.55
c.win32_system_backdrop = 'Acrylic'
c.default_prog = {'cmd.exe', '/d', '/q', '/k', 'echo from-lua> lua-shell.txt'}
c.keys = {
  {key = 'F8', action = l.action.SendString("echo before> binding-a.txt\r")},
  {key = 'F9', action = l.action.CloseCurrentPane{confirm=false}},
  {key = 'F10', action = l.action.CloseCurrentPane{confirm=true}},
}
return c
""", encoding="utf-8")
    proc = subprocess.Popen([str(binary), "--config-file", str(config), "--decorations", "full"], cwd=directory)
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 15, "configured window")
        place_on_screen(hwnd)
        wait_file(directory / "lua-shell.txt", "from-lua")
        if style(hwnd) & WS_CAPTION != WS_CAPTION:
            raise RuntimeError("--decorations full failed to override the Lua config")
        material = ctypes.c_int()
        hr = ctypes.windll.dwmapi.DwmGetWindowAttribute(hwnd, 38, ctypes.byref(material), ctypes.sizeof(material))
        if hr or material.value != 3:
            raise RuntimeError(f"expected desktop Acrylic, hr={hr:#x} material={material.value}")
        source = config.read_text(encoding="utf-8")
        def terminal_rows(name):
            query = f"import os; from pathlib import Path; Path('{name}').write_text(str(os.get_terminal_size().lines))"
            command(hwnd, f'"{sys.executable}" -c "{query}"')
            return int(wait_file(directory / name))
        original_rows = terminal_rows("initial.rows")
        key(hwnd, 0x77)
        wait_file(directory / "binding-a.txt", "before")

        # The app must keep usable settings across a partial save and reload
        # a subsequent atomic replacement without restarting the child shell.
        config.write_text("return {font_size = ", encoding="utf-8")
        time.sleep(.4)
        (directory / "binding-a.txt").unlink()
        key(hwnd, 0x77)
        wait_file(directory / "binding-a.txt", "before")
        replacement = config.with_suffix(".tmp")
        replacement.write_text(source.replace("before> binding-a", "after> binding-b")
                               .replace("'Acrylic'", "'Disable'")
                               .replace("return c", "c.show_status_line = true\nreturn c"), encoding="utf-8")
        replacement.replace(config)

        def material_changed():
            hr = ctypes.windll.dwmapi.DwmGetWindowAttribute(hwnd, 38, ctypes.byref(material), ctypes.sizeof(material))
            return hr == 0 and material.value != 3
        wait_until(material_changed, 5, "live reload of window backdrop")
        assert terminal_rows("with-status.rows") < original_rows, "status line did not resize the PTY"
        if style(hwnd) & WS_CAPTION != WS_CAPTION:
            raise RuntimeError("CLI decoration override lost on reload")
        key(hwnd, 0x79)  # VK_F10
        def cancel_button():
            dialog = user.GetLastActivePopup(hwnd)
            if dialog != hwnd and user.GetWindow(dialog, 4) == hwnd:  # GW_OWNER
                return user.GetDlgItem(dialog, 7)  # IDNO
        no = wait_until(cancel_button, 5, "close confirmation")
        user.PostMessageW(no, 0xF5, 0, 0)  # BM_CLICK
        wait_until(lambda: user.IsWindowEnabled(hwnd), 5, "cancel close")
        key(hwnd, 0x77)
        wait_file(directory / "binding-b.txt", "after")
        config.write_text(source, encoding="utf-8")
        wait_until(lambda: not material_changed(), 5, "restore original profile")
        assert terminal_rows("restored.rows") == original_rows, "hiding the status line lost rows"
        key(hwnd, 0x78)  # VK_F9
        if proc.wait(timeout=5):
            raise RuntimeError("Lua close action returned unsuccessful exit status")
        print("Lua shell, Acrylic, CLI override, close cancellation, key bindings and live config recovery passed")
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
        lua_window(args.binary.resolve(), root)
