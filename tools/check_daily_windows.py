# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise normal startup and everyday terminal operations with the installed shell/editor config."""
import argparse
import ctypes
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import psutil

from bench_windows import ROOT, activate, capture, executable, find_window, wait_until
from check_config_windows import close, style, WS_CAPTION, WS_THICKFRAME
from check_ime import Input, Keyboard, Payload
from check_windows import child_named, command, key, type_text, wait_file

user = ctypes.windll.user32


def chord(hwnd, *keys, settle=.12):
    if user.GetForegroundWindow() != hwnd:
        raise RuntimeError("Test window lost foreground")
    transitions = [(vk, 0) for vk in keys] + [(vk, 2) for vk in reversed(keys)]
    events = (Input * len(transitions))()
    for idx, (vk, flags) in enumerate(transitions):
        scan = user.MapVirtualKeyW(vk, 4)  # MAPVK_VK_TO_VSC_EX
        if scan >> 8 == 0xE0:
            flags |= 1  # KEYEVENTF_EXTENDEDKEY, e.g. the dedicated arrows
        events[idx] = Input(1, Payload(key=Keyboard(vk, scan & 255, flags, 0, 0)))
    if user.SendInput(len(events), events, ctypes.sizeof(Input)) != len(events):
        raise ctypes.WinError()
    time.sleep(settle)


def backdrop(hwnd):
    result = ctypes.c_int()
    hr = ctypes.windll.dwmapi.DwmGetWindowAttribute(hwnd, 38, ctypes.byref(result), ctypes.sizeof(result))
    if hr:
        raise RuntimeError(f"DwmGetWindowAttribute failed: {hr:#x}")
    return result.value


def status_strip(hwnd):
    frame = capture(hwnd).convert("RGB")
    y = frame.height
    while y and frame.getpixel((1, y - 1)) == (137, 180, 250):
        y -= 1
    assert y < frame.height, "bottom status line missing"
    return frame.crop((0, y, frame.width, frame.height))


def normal_launch(binary, cwd):
    proc = subprocess.Popen([binary], cwd=cwd)
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 15, "normal window")
        tree = psutil.Process(proc.pid)
        wait_until(lambda: child_named(tree, "nu.exe"), 12, "default Nushell")
        console_host = binary.parent / "OpenConsole.exe"
        if console_host.is_file():
            def uses_bundled_host():
                for child in tree.children(recursive=True):
                    try:
                        if child.name().lower() == "openconsole.exe" and Path(child.exe()).samefile(console_host):
                            return True
                    except (psutil.NoSuchProcess, FileNotFoundError):
                        pass
                return False
            wait_until(uses_bundled_host, 4, "the console host shipped alongside this executable")
        flags = style(hwnd)
        assert flags & WS_CAPTION != WS_CAPTION and flags & WS_THICKFRAME, hex(flags)
        assert user.IsZoomed(hwnd) and backdrop(hwnd) == 3, (user.IsZoomed(hwnd), backdrop(hwnd))
        print("No arguments: Nushell, maximized, captionless, resizable, native Acrylic", flush=True)
    finally:
        close(proc, hwnd)


def mouse_selection(binary, cwd):
    script = (
        "import json, os, signal, sys, time\n"
        "from pathlib import Path\n"
        "signal.signal(signal.SIGINT, lambda *_: Path('signal').touch())\n"
        "for n in range(180): print('\\x1b[48;2;33;111;177m        \\x1b[0m  history', n)\n"
        "sys.stdout.flush(); time.sleep(.2)\n"
        "sys.stdout.write('\\x1b[2J\\x1b[8;1Halpha beta gamma\\x1b[?25l'); sys.stdout.flush()\n"
        "Path('grid.json').write_text(json.dumps(tuple(os.get_terminal_size())))\n"
        "time.sleep(30)"
    )
    proc = subprocess.Popen([binary, "--", sys.executable, "-c", script], cwd=cwd)
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 15, "selection window")
        activate(hwnd)
        cols, rows = json.loads(wait_file(cwd / "grid.json"))
        initial = capture(hwnd)
        cw, ch = initial.width // cols, initial.height // rows
        def history_visible():
            image = capture(hwnd)
            return any(image.getpixel((3, pos))[:3] == (33, 111, 177) for pos in range(1, image.height, ch))
        assert not history_visible()
        origin = ctypes.wintypes.POINT(cw * 3, ch * 3)
        user.ClientToScreen(hwnd, ctypes.byref(origin))
        point = (origin.y << 16) | (origin.x & 0xffff)
        user.PostMessageW(hwnd, 0x20a, 120 << 16, point)
        wait_until(history_visible, 3, "wheel scrolls into history")
        chord(hwnd, 0x10, 0x22)  # Shift+PageDown
        wait_until(lambda: not history_visible(), 3, "return to the newest screen")
        y = 7 * ch + 2
        def click(col):
            loc = (y + ch // 3) << 16 | (col * cw + cw // 2)
            user.PostMessageW(hwnd, 0x201, 1, loc)
            user.PostMessageW(hwnd, 0x202, 0, loc)
            time.sleep(.035)
        def selected(cols):
            pixels = capture(hwnd)
            return all(pixels.getpixel((col * cw + 1, y))[:3] == (60, 64, 72) for col in cols)
        # Hold the clipboard across both copy-on-release and explicit Ctrl+C.
        wait_until(lambda: user.OpenClipboard(None), 2, "temporary clipboard lock")
        try:
            click(7)
            click(7)
            wait_until(lambda: selected(range(6, 10)), 2, "double-click selects beta")
            assert not selected([4]) and not selected([12])
            click(7)
            wait_until(lambda: selected([0, 5, 9, 15]), 2, "triple-click selects logical line")
            chord(hwnd, 0x11, ord("C"))
            time.sleep(.15)
            assert not (cwd / "signal").exists(), "Ctrl+C interrupted despite a selection"
        finally:
            user.CloseClipboard()
        click(28)
        chord(hwnd, 0x11, ord("C"))
        wait_until((cwd / "signal").exists, 4, "Ctrl+C without selection reaches console child")
        print("Wheel history, PageDown, double-click word, triple-click line, selection-dependent Ctrl+C passed", flush=True)
    finally:
        close(proc, hwnd)


def interactive(binary, cwd, output):
    # Load the normal shell and editor init files. Avoid polluting Nushell history or Neovim ShaDa.
    proc = subprocess.Popen([binary, "--", "nu", "--no-history"], cwd=cwd)
    hwnd = None
    try:
        tree = psutil.Process(proc.pid)
        hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 15, "daily window")
        activate(hwnd)
        wait_until(lambda: child_named(tree, "nu.exe"), 12, "interactive Nushell")
        time.sleep(1.4)
        command(hwnd, "'ready' | save -f ready.txt")
        wait_file(cwd / "ready.txt", "ready")

        # Check the rendered directory, independent of the native window title.
        previous = status_strip(hwnd)
        directory = cwd / "端末"
        directory.mkdir()
        command(hwnd, "cd 端末")
        command(hwnd, "pwd | save -f here.txt")
        assert Path(wait_file(directory / "here.txt").strip()) == directory
        def tab_pixels():
            strip = status_strip(hwnd)
            return strip.crop((0, 0, strip.width // 2, strip.height)).tobytes()
        original = previous.crop((0, 0, previous.width // 2, previous.height)).tobytes()
        wait_until(lambda: tab_pixels() != original, 3, "status line shows the new directory")
        command(hwnd, f"cd '{cwd}'")
        wait_until(lambda: tab_pixels() == original, 4, "status line restores the initial directory")

        def grid(file):
            command(hwnd, f"term size | to json | save -f {file}")
            result = json.loads(wait_file(cwd / file))
            return result["columns"], result["rows"]
        initial = grid("initial.json")
        type_text(hwnd, "'pending command' | save -f palette-cancel.txt")
        chord(hwnd, 0x11, 0x10, ord("P"))
        type_text(hwnd, "日本語")
        key(hwnd, 0x1b)
        key(hwnd, 0x0d)
        wait_file(cwd / "palette-cancel.txt", "pending command")
        chord(hwnd, 0x11, 0x10, ord("P"))
        type_text(hwnd, "font size")
        key(hwnd, 0x28)
        key(hwnd, 0x0d)
        smaller_font = grid("palette-font.json")
        assert smaller_font[0] > initial[0], (initial, smaller_font)
        chord(hwnd, 0x11, ord("0"))
        assert grid("palette-reset.json") == initial
        print("Palette preserved the pending Nu command and applied the filtered font action", flush=True)
        chord(hwnd, 0x11, 0x6b)  # Ctrl+numpad plus
        bigger = grid("bigger.json")
        assert bigger[0] < initial[0] and bigger[1] < initial[1], (initial, bigger)
        chord(hwnd, 0x11, ord("0"))
        assert grid("reset.json") == initial
        print("Font size and reset; PTY grid", initial, "->", bigger, "->", initial, flush=True)
        chord(hwnd, 0x11, 0x10, ord("B"))
        wait_until(lambda: backdrop(hwnd) != 3, 3, "Acrylic off")
        chord(hwnd, 0x11, 0x10, ord("B"))
        wait_until(lambda: backdrop(hwnd) == 3, 3, "Acrylic on")
        chord(hwnd, 0x11, 0x10, ord("N"))
        wait_until(lambda: not style(hwnd) & WS_THICKFRAME, 3, "fullscreen")
        chord(hwnd, 0x11, 0x10, ord("N"))
        wait_until(lambda: style(hwnd) & WS_THICKFRAME and user.IsZoomed(hwnd), 3, "restore from fullscreen")
        print("Acrylic toggle and fullscreen restore passed", flush=True)

        (cwd / "daily.txt").write_text("first line\n", encoding="utf-8")
        command(hwnd, "nvim daily.txt")
        wait_until(lambda: child_named(tree, "nvim.exe"), 15, "configured Neovim")
        time.sleep(1.4)
        key(hwnd, 0x1b)
        command(hwnd, ":set shadafile=NONE noswapfile")
        command(hwnd, ":call writefile([string(len(getscriptinfo())), $MYVIMRC, v:servername], 'nvim-init.txt')")
        loaded = wait_file(cwd / "nvim-init.txt").splitlines()
        assert int(loaded[0]) > 0 and len(loaded) > 2 and loaded[1] and loaded[2], loaded
        server = loaded[2]
        def editor_icon():
            strip = status_strip(hwnd)
            return any(g > r + 18 and g > b + 30 for _, (r, g, b) in strip.getcolors(strip.width * strip.height))
        wait_until(editor_icon, 3, "green Neovim process icon")
        command(hwnd, ":set mouse=a")
        command(hwnd, ":nnoremap <buffer> <LeftMouse> <Cmd>call writefile(['hit'], 'status-click.txt', 'a')<CR>")
        def click_at(x, y):
            for msg, state in ((0x201, 1), (0x202, 0)):
                user.PostMessageW(hwnd, msg, state, (y << 16) | x)
        clicks = cwd / "status-click.txt"
        click_at(45, 45)
        wait_file(clicks, "hit")
        height = capture(hwnd).height
        click_at(45, height - status_strip(hwnd).height // 2)
        click_at(115, 65)
        wait_until(lambda: len(clicks.read_text().splitlines()) >= 2, 3, "next editor click")
        assert clicks.read_text().splitlines() == ["hit", "hit"], "status click reached Neovim"
        type_text(hwnd, "Go日本語 /\\  ┌────┐  café ")
        chord(hwnd, 0x11, 0x10, ord("P"))
        capture(hwnd).save(output / "command-palette.png")
        type_text(hwnd, "acrylic")
        time.sleep(.15)
        palette = capture(hwnd)
        x = palette.width // 2
        y = next(y for y in range(10, 90) if palette.getpixel((x, y))[:3] == (214, 214, 214))
        user.PostMessageW(hwnd, 0x201, 1, (y << 16) | x)
        user.PostMessageW(hwnd, 0x202, 0, (y << 16) | x)
        wait_until(lambda: backdrop(hwnd) != 3, 3, "palette mouse action inside Neovim")
        chord(hwnd, 0x11, 0x10, ord("B"))
        wait_until(lambda: backdrop(hwnd) == 3, 3, "restore Acrylic")
        # Completion plugins install buffer-local chords on the first InsertEnter.
        # Install the fixture in the live insert buffer after that initialization.
        # The RPC channel only prepares and reads mappings. SendInput delivers the chords.
        for lhs, marker, physical in [
                ("<M-x>", "ALT_OK", (0x12, ord("X"))),
                ("<C-Space>", "CTRL_OK", (0x11, 0x20))]:
            expr = (f"execute('inoremap <buffer> {lhs} {marker}') "
                    f".. mode(1) .. ':' .. maparg('{lhs}', 'i')")
            check = subprocess.run(
                [executable("nvim"), "--headless", "--server", server, "--remote-expr", expr],
                capture_output=True, text=True, encoding="utf-8", timeout=6, check=True)
            # Neovim releases have written --remote-expr output to either stream.
            receipt = (check.stdout + check.stderr).strip()
            assert receipt == f"i:{marker}", receipt
            chord(hwnd, *physical)
        key(hwnd, 0x1b)
        capture(hwnd).save(output / "configured-neovim.png")
        command(hwnd, ":wq")
        wait_until(lambda: not child_named(tree, "nvim.exe"), 8, "configured Neovim exited")
        saved = wait_file(cwd / "daily.txt")
        assert "日本語 /\\  ┌────┐  café ALT_OKCTRL_OK" in saved and "acrylic" not in saved, repr(saved)
        command(hwnd, "'back in nu' | save -f resumed.txt")
        wait_file(cwd / "resumed.txt", "back in nu")
        wait_until(lambda: not editor_icon(), 3, "shell process icon after editor exit")
        print("Status line followed Nushell cd and Neovim entry/exit; footer click stayed outside the PTY", flush=True)
        print("Configured Neovim loaded", loaded[0], "scripts; Japanese, Alt+X, Ctrl+Space and save passed", flush=True)
        command(hwnd, "sleep 30sec")
        time.sleep(.5)
        chord(hwnd, 0x11, ord("C"))
        if not user.IsWindow(hwnd):
            raise RuntimeError(f"Ctrl+C closed the window; host exit={proc.poll()}")
        command(hwnd, "'interrupted' | save -f interrupt.txt")
        wait_file(cwd / "interrupt.txt", "interrupted")
        print("Ctrl+C interrupted a running Nushell command; following command ran", flush=True)
        type_text(hwnd, "'pending")
        def close_confirmation(button_id):
            chord(hwnd, 0x11, ord("Q"))
            chord(hwnd, ord("X"))
            def owned_button():
                dialog = user.GetLastActivePopup(hwnd)
                if dialog != hwnd and user.GetWindow(dialog, 4) == hwnd:
                    return user.GetDlgItem(dialog, button_id)
            button = wait_until(owned_button, 4, "leader close confirmation")
            user.PostMessageW(button, 0xF5, 0, 0)  # BM_CLICK
        close_confirmation(7)  # IDNO
        wait_until(lambda: user.IsWindowEnabled(hwnd), 4, "resume after cancelling")
        activate(hwnd)
        chord(hwnd, 0x11, ord("Q"))
        chord(hwnd, ord("Z"))  # Unbound sequence is consumed.
        chord(hwnd, 0x11, ord("Q"))
        time.sleep(1.1)
        chord(hwnd, ord("X"))  # After the deadline the shell receives a normal x.
        command(hwnd, "' | save -f leader.txt")
        assert wait_file(cwd / "leader.txt") == "pendingx"
        close_confirmation(6)  # IDYES
        assert proc.wait(8) == 0
        print("Leader close, cancel, pending command, unbound key, timeout and confirmed exit passed", flush=True)
    except Exception:
        if hwnd and user.IsWindow(hwnd):
            capture(hwnd).save(output / "failure.png")
        raise
    finally:
        close(proc, hwnd)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--interactive", action="store_true",
                        help="allow fullscreen, foreground input and desktop capture")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/daily")
    args = parser.parse_args()
    if not args.interactive:
        parser.error("desktop checks require --interactive; they toggle fullscreen, send input and capture the screen")
    user.SetProcessDPIAware()
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="laztty-daily-", ignore_cleanup_errors=True) as tmp:
        normal_launch(args.binary.resolve(), Path(tmp))
        interactive(args.binary.resolve(), Path(tmp), args.out)
        mouse_selection(args.binary.resolve(), Path(tmp))
