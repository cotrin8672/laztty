# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise the installed Japanese IME against a temporary laztty/Neovim window."""
import argparse
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from PIL import Image, ImageChops, ImageGrab
from bench_windows import ROOT, activate, executable, find_window, wait_until, wezterm_start


user = ctypes.windll.user32
imm = ctypes.windll.imm32
imm.ImmGetDefaultIMEWnd.restype = wintypes.HWND
user.GetForegroundWindow.restype = wintypes.HWND


class Keyboard(ctypes.Structure):
    _fields_ = [("vk", wintypes.WORD), ("scan", wintypes.WORD), ("flags", wintypes.DWORD),
                ("time", wintypes.DWORD), ("extra", ctypes.c_size_t)]


class Payload(ctypes.Union):
    _fields_ = [("key", Keyboard), ("mouse_size", ctypes.c_ubyte * (32 if ctypes.sizeof(ctypes.c_void_p) == 8 else 24))]


class Input(ctypes.Structure):
    _fields_ = [("kind", wintypes.DWORD), ("payload", Payload)]


def physical_key(hwnd, vk):
    if user.GetForegroundWindow() != hwnd:
        raise RuntimeError("Test HWND lost foreground; stopping input")
    scan = user.MapVirtualKeyW(vk, 0)
    events = (Input * 2)(*[Input(1, Payload(key=Keyboard(vk, scan, flags, 0, 0))) for flags in (0, 2)])
    if user.SendInput(2, events, ctypes.sizeof(Input)) != 2:
        raise ctypes.WinError()
    time.sleep(.08)


def image(hwnd, path):
    if user.GetForegroundWindow() != hwnd:
        raise RuntimeError("Test HWND lost foreground; stopping capture")
    rect = wintypes.RECT()
    user.GetClientRect(hwnd, ctypes.byref(rect))
    origin = wintypes.POINT()
    user.ClientToScreen(hwnd, ctypes.byref(origin))
    # Candidate and composition surfaces are separate native windows within this crop.
    ImageGrab.grab(bbox=(origin.x, origin.y, origin.x + min(rect.right, 600),
                         origin.y + min(rect.bottom, 290)), all_screens=True).save(path)


def monitor_pair(require_mixed=False):
    monitors = []
    callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HANDLE, wintypes.HDC,
                                  ctypes.POINTER(wintypes.RECT), wintypes.LPARAM)

    @callback
    def record(monitor, dc, rect, data):
        r = rect.contents
        x, y = wintypes.UINT(), wintypes.UINT()
        hr = ctypes.windll.shcore.GetDpiForMonitor(wintypes.HANDLE(monitor), 0, ctypes.byref(x), ctypes.byref(y))
        monitors.append(((r.left, r.top, r.right, r.bottom), x.value if hr == 0 else 0))
        return True

    if not user.EnumDisplayMonitors(None, None, record, 0):
        raise ctypes.WinError()
    if len(monitors) < 2 or any(not dpi for _, dpi in monitors):
        raise RuntimeError(f"Two displays with readable effective DPI required: {monitors}")
    first = next(m for m in monitors if m[0][:2] == (0, 0))
    second = max((m for m in monitors if m != first), key=lambda m: abs(m[1] - first[1]))
    if require_mixed and first[1] == second[1]:
        raise RuntimeError(f"Different monitor scaling required; attached effective DPI: {[dpi for _, dpi in monitors]}")
    return first, second


def move_to(hwnd, monitor):
    left, top, right, bottom = monitor
    if not user.SetWindowPos(hwnd, None, left + (right-left)//8, top + (bottom-top)//8,
                             0, 0, 0x15):  # NOSIZE | NOZORDER | NOACTIVATE
        raise ctypes.WinError()
    def arrived():
        r = wintypes.RECT()
        user.GetWindowRect(hwnd, ctypes.byref(r))
        return left <= (r.left + r.right)//2 < right and top <= (r.top + r.bottom)//2 < bottom
    wait_until(arrived, 3, "IME test window on destination monitor")
    time.sleep(.35)


def color_bounds(rgb, color, tolerance=0):
    delta = ImageChops.difference(rgb, Image.new("RGB", rgb.size, color))
    r, g, b = delta.split()
    return ImageChops.lighter(ImageChops.lighter(r, g), b).point(
        lambda v: 255 if v <= tolerance else 0).getbbox()


def ruler(rgb):
    marker = color_bounds(rgb, (34, 118, 178))
    assert marker and (marker[2]-marker[0]) % 4 == 0, ("missing four-cell ruler", marker)
    return (marker[2]-marker[0])//4, marker[3]-marker[1], marker[0], marker[1]


def editor_value(server_file, expression):
    query = subprocess.run([executable("nvim"), "--headless", "--server", server_file.read_text().strip(),
                            "--remote-expr", expression], check=True, capture_output=True,
                           encoding="utf-8", timeout=5)
    return (query.stdout + query.stderr).strip()


def geometry(hwnd, server_file):
    rect = wintypes.RECT()
    user.GetClientRect(hwnd, ctypes.byref(rect))
    return rect.right, rect.bottom, editor_value(server_file, 'printf("%dx%d", &columns, &lines)')


def inspect_composition(path, position=(9, 4)):
    with Image.open(path) as shot:
        rgb = shot.convert("RGB")
    cw, ch, left, top = ruler(rgb)
    col, line = position
    x, y = left + (col-1)*cw, top + (line-1)*ch
    row = rgb.crop((0, y, rgb.width, y+ch))
    text = color_bounds(row, (255, 189, 94), 5)
    assert text and text[0] == x, (path, "composition misplaced", text, x, y)
    # Look for the light candidate list under the active clause.
    area = rgb.crop((max(0, x-45), y+ch-2, min(rgb.width, x+240), rgb.height))
    popup = color_bounds(area, (255, 255, 255), 3)
    visible = bool(popup and popup[1] <= 8 and popup[2]-popup[0] >= 80 and popup[3]-popup[1] >= 50)
    return (cw, ch, x, y), visible


def check_clauses(hwnd, server_file, evidence, wezterm):
    for char in "kyouhatennkigaiidesu":
        physical_key(hwnd, ord(char.upper()))

    def candidate(name):
        # Opening the list may take a second Space, depending on IME settings.
        for _ in range(2):
            physical_key(hwnd, 0x20)
            time.sleep(.3)
            path = evidence / f"clause-{name}.png"
            image(hwnd, path)
            with Image.open(path) as shot:
                rgb = shot.convert("RGB")
            cw, ch, left, top = ruler(rgb)
            popup = color_bounds(rgb.crop((0, top+4*ch, rgb.width, rgb.height)), (255, 255, 255), 3)
            if popup and popup[2]-popup[0] >= 80 and popup[3]-popup[1] >= 50:
                return popup[0]
        raise AssertionError(f"Missing candidate list for {name}")

    first = candidate("first")
    physical_key(hwnd, 0x27)  # next clause
    time.sleep(.3)
    path = evidence / "clause-next.png"
    image(hwnd, path)
    with Image.open(path) as shot:
        rgb = shot.convert("RGB")
    cw, ch, left, top = ruler(rgb)
    row = rgb.crop((0, top+3*ch, rgb.width, top+4*ch))
    clause_bg = color_bounds(row, (255, 189, 94), 5)
    assert clause_bg and clause_bg[0] == left + 8*cw
    second = candidate("second")
    assert editor_value(server_file, "getline('.')") == "input >"
    if not wezterm:
        # The bottom of the composing row carries a continuous dark underline.
        # The offset between reading and target must match the popup displacement.
        dark = [x for x in range(clause_bg[0], clause_bg[2]) if max(row.getpixel((x,ch-1))) < 70]
        assert len(dark) >= cw and dark == list(range(dark[0], dark[-1]+1)), dark
        offset = dark[0] - clause_bg[0]
        assert offset >= cw and abs((second - first) - offset) <= 2, (first, second, offset)
    physical_key(hwnd, 13)
    line = editor_value(server_file, "getline('.')")
    assert line.startswith("input > ") and line.endswith("です") and line.count("です") == 1, line
    print("First and second candidate list x:", first, second, "committed:", repr(line), flush=True)


def run(binary, evidence, personal=False, wezterm=False, displays=None, resize=False, clauses=False):
    previous_window = user.GetForegroundWindow()
    evidence.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="laztty-ime-") as tmp:
        root = Path(tmp)
        filename = root / "edit.txt"
        prefix = "input > " + ("abcdefgh " * 4 if resize else "")
        filename.write_text("    \n\n\n" + prefix + "\n", encoding="utf-8")
        observed = root / "observed.txt"
        window_class = "LazttyImeCompare" if wezterm else "LazttyWindow"
        host = (wezterm_start(window_class)
                if wezterm else [str(binary)])
        if resize or (displays and not wezterm):
            if wezterm:
                profile = root / "profile.lua"
                source = next(p for p in [
                    Path(os.environ.get("WEZTERM_CONFIG_FILE", "")),
                    Path.home() / ".wezterm.lua", Path.home() / ".config/wezterm/wezterm.lua",
                ] if p.is_file())
                folder = source.parent.as_posix()
                settings = (f"package.path = [[{folder}/?.lua;{folder}/?/init.lua;]] .. package.path\n"
                            f"local config = dofile([[{source.as_posix()}]])\n")
                profile.write_text(settings + "return config\n", encoding="utf-8")
                host[1:1] = ["--config-file", str(profile)]
            else:
                profile = root / "profile.lua"
                settings = "local config = {font = 'UDEV Gothic 35NFLG', font_size = 11, colors = {cursor_bg = '#ffbd5e'}}\n"
                profile.write_text(settings + "return config\n", encoding="utf-8")
                host += ["--config-file", str(profile)]
        elif not wezterm and not personal:
            host += ["--no-config"]
        setup = root / "setup.vim"
        server_file = root / "server.txt"
        output_path = observed.as_posix().replace("'", "''")
        server_path = server_file.as_posix().replace("'", "''")
        setup.write_text(f"call writefile([v:servername], '{server_path}')\n"
                         f"autocmd TextChangedI * call writefile([getline('.')], '{output_path}')\n"
                         "set termguicolors\nhighlight ImeRuler guibg=#2276b2\n"
                         "call matchaddpos('ImeRuler', [[1, 1, 4]])\n"
                         "normal! G$\nstartinsert!\n", encoding="utf-8")
        proc = subprocess.Popen([*host, "--", executable("nvim"), "--clean", "-i", "NONE", "-n",
                                 "-S", setup, filename], cwd=root)
        hwnd = ime = was_open = None
        try:
            hwnd, _ = wait_until(lambda: find_window(proc.pid, window_class), 10, "IME test HWND")
            activate(hwnd)
            time.sleep(.7)
            if resize:
                user.ShowWindow(hwnd, 9)
                assert user.SetWindowPos(hwnd, -1, 50, 70, 740, 420, 0x0010)
                time.sleep(.4)
            if displays:
                from check_daily_windows import chord
                (first, first_dpi), (second, second_dpi) = displays
                user.ShowWindow(hwnd, 9)  # SW_RESTORE
                move_to(hwnd, first)
                unzoomed = geometry(hwnd, server_file)
                image(hwnd, evidence / "before-zoom.png")
                with Image.open(evidence / "before-zoom.png") as shot:
                    initial_cell = ruler(shot.convert("RGB"))[:2]
                if wezterm:
                    chord(hwnd, 0x11, 0x6b)  # Ctrl+numpad plus
                else:
                    profile.write_text(settings + "config.font_size = 12\nreturn config\n", encoding="utf-8")
                    wait_until(lambda: geometry(hwnd, server_file)[2] != unzoomed[2], 6, "font size reload")
                time.sleep(.3)
                zoomed = geometry(hwnd, server_file)
                print("Zoom in restored window", unzoomed, "->", zoomed, flush=True)
                start_dpi = user.GetDpiForWindow(hwnd)
                assert start_dpi == first_dpi
            ime = imm.ImmGetDefaultIMEWnd(hwnd)
            thread = user.GetWindowThreadProcessId(hwnd, None)
            layout = user.GetKeyboardLayout(thread) & 0xffff
            if not ime or layout != 0x411:
                raise RuntimeError(f"Japanese input profile required (layout {layout:#x}, IME {ime})")
            was_open = bool(user.SendMessageW(ime, 0x283, 0x5, 0))
            if not was_open:
                physical_key(hwnd, 0x16)  # VK_IME_ON
            time.sleep(.25)
            print("Japanese input layout, IME open before/during", was_open,
                  bool(user.SendMessageW(ime, 0x283, 0x5, 0)), flush=True)
            image(hwnd, evidence / "before.png")
            if clauses:
                check_clauses(hwnd, server_file, evidence, wezterm)
                return
            for c in "nihon":
                physical_key(hwnd, ord(c.upper()))
            time.sleep(.4)
            image(hwnd, evidence / "preedit.png")
            if personal:
                original, _ = inspect_composition(evidence / "preedit.png", (len(prefix) + 1, 4))
                if displays:
                    assert original[0] > initial_cell[0] and original[1] > initial_cell[1], (initial_cell, original)
                print("Cell and composition origin", original, flush=True)
            interim = observed.read_text(encoding="utf-8").strip() if observed.exists() else ""
            print("Neovim text before conversion", repr(interim), flush=True)
            if interim not in ("", prefix.strip()):
                raise RuntimeError(f"IME preedit already reached Neovim: {interim!r}")
            physical_key(hwnd, 0x20)
            time.sleep(.3)
            image(hwnd, evidence / "conversion.png")
            physical_key(hwnd, 0x20)
            time.sleep(.3)
            image(hwnd, evidence / "candidates.png")
            if resize:
                # Query Neovim's visible insertion point after the line has reflowed.
                def position():
                    value = editor_value(server_file, 'printf("%d %d", screencol(), screenrow())')
                    return tuple(map(int, value.split()))
                assert inspect_composition(evidence / "candidates.png", position())[1]
                assert user.SetWindowPos(hwnd, None, 0, 0, 310, 420, 0x0016)
                wait_until(lambda: position()[1] > 4, 5, "wrapped insertion point")
                resized_points = []
                for name in ("resized", "zoomed"):
                    if name == "zoomed":
                        # A conversion window consumes Ctrl+numpad-plus. Reload the
                        # test window's own profile without sending a key to the IME.
                        profile.write_text(settings + "config.font_size = 14\nreturn config\n", encoding="utf-8")
                        wait_until(lambda: geometry(hwnd, server_file)[2] != wrapped_grid,
                                   6, "font size reload")
                    time.sleep(.5)
                    image(hwnd, evidence / f"{name}.png")
                    cell = position()
                    point, popup = inspect_composition(evidence / f"{name}.png", cell)
                    print(name, cell, point, "candidate visible:", popup, flush=True)
                    assert editor_value(server_file, "getline('.')") == prefix.strip()
                    assert popup, name
                    resized_points.append((cell, point))
                    if name == "zoomed":
                        assert point[:2] != original[:2], "zoom did not change cell size"
                    else:
                        wrapped_grid = geometry(hwnd, server_file)[2]
            if displays:
                assert inspect_composition(evidence / "candidates.png")[1], "candidate list missing before move"
                move_to(hwnd, second)
                image(hwnd, evidence / "moved-candidates.png")
                moved, visible = inspect_composition(evidence / "moved-candidates.png")
                if not wezterm:
                    assert visible, "candidate list missing below composition after move"
                end_dpi = user.GetDpiForWindow(hwnd)
                assert end_dpi == second_dpi
                if start_dpi == end_dpi:
                    assert moved == original, (moved, original)
                else:
                    direction = 1 if end_dpi > start_dpi else -1
                    assert (moved[1] - original[1]) * direction > 0, (original, moved)
                print("Monitor move", start_dpi, end_dpi, moved, "candidate list at cursor:", visible, flush=True)
            physical_key(hwnd, 0x0d)
            result = wait_until(lambda: observed.read_text(encoding="utf-8").strip() if observed.exists() else None,
                                5, "Neovim committed composition")
            print("Neovim committed", repr(result), flush=True)
            if not result.startswith(prefix) or not 1 <= len(result.removeprefix(prefix)) <= 4:
                raise RuntimeError(f"Unexpected IME insertion: {result!r}")
            if not any("\u3040" <= c <= "\u9fff" for c in result):
                raise RuntimeError(f"Expected a Japanese conversion result, got {result!r}")
            physical_key(hwnd, ord("K"))
            physical_key(hwnd, ord("A"))
            physical_key(hwnd, 0x1b)
            time.sleep(.2)
            assert editor_value(server_file, "getline('.')") == result, "canceled IME text reached Neovim"
            physical_key(hwnd, ord("K"))
            physical_key(hwnd, ord("A"))
            physical_key(hwnd, 0x0d)
            final_line = editor_value(server_file, "getline('.')")
            assert final_line.startswith(result) and len(final_line) == len(result) + 1, final_line
            print("Cancellation then a one-character commit passed", flush=True)
            if displays:
                return unzoomed, zoomed, original, moved
            if resize:
                return resized_points
        finally:
            held_foreground = bool(hwnd and user.GetForegroundWindow() == hwnd)
            if hwnd and was_open is not None:
                if bool(user.SendMessageW(ime, 0x283, 0x5, 0)) != was_open:
                    if user.GetForegroundWindow() == hwnd:
                        physical_key(hwnd, 0x16 if was_open else 0x1a)
                    else:
                        user.SendMessageW(ime, 0x283, 0x6, int(was_open))
            if server_file.exists():
                subprocess.run([executable("nvim"), "--headless", "--server", server_file.read_text().strip(),
                                "--remote-send", "<Esc>:qa!<CR>"], capture_output=True, timeout=5)
            elif hwnd:
                user.PostMessageW(hwnd, 0x10, 0, 0)
            try:
                proc.wait(5)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(5)
            if held_foreground and previous_window and user.IsWindow(previous_window):
                user.SetForegroundWindow(previous_window)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--evidence", type=Path, default=ROOT / "target/measurements/ime")
    parser.add_argument("--compare", action="store_true", help="compare both personal profiles")
    scenario = parser.add_mutually_exclusive_group()
    scenario.add_argument("--move-monitors", action="store_true",
                        help="zoom and move the open candidate list between two displays")
    scenario.add_argument("--resize", action="store_true", help="rewrap the line and zoom during conversion")
    scenario.add_argument("--clauses", action="store_true", help="switch conversion clauses and verify the candidate position")
    parser.add_argument("--require-mixed-dpi", action="store_true",
                        help="require different display scales for the monitor move")
    args = parser.parse_args()
    user.SetProcessDpiAwarenessContext(-4)  # PER_MONITOR_AWARE_V2
    displays = None
    if args.require_mixed_dpi and not args.move_monitors:
        parser.error("--require-mixed-dpi requires --move-monitors")
    if args.move_monitors:
        try:
            displays = monitor_pair(args.require_mixed_dpi)
        except RuntimeError as error:
            parser.exit(2, f"{error}\n")
    if args.compare:
        results = {}
        for host in ("wezterm", "laztty"):
            results[host] = run(args.binary.resolve(), args.evidence.resolve() / host,
                                True, host == "wezterm", displays, args.resize, args.clauses)
        if args.move_monitors or args.resize:
            assert results["wezterm"] == results["laztty"], results
    else:
        run(args.binary.resolve(), args.evidence.resolve(), personal=args.move_monitors or args.resize or args.clauses,
            displays=displays, resize=args.resize, clauses=args.clauses)
