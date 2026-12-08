# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "mss>=10"]
# ///
"""Compare the same ConPTY workload in laztty and a fresh WezTerm GUI on Windows."""
import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
# HWND_TOPMOST is a signed pointer-sized pseudo-handle on 64-bit Windows.
ctypes.windll.user32.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
                                             ctypes.c_int, ctypes.c_int, wintypes.UINT]
READY = (41, 125, 197)
DONE = (191, 63, 121)
KEY_SAMPLES = 8


def wait_until(fn, seconds, description):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = fn()
        if value:
            return value
        time.sleep(0.004)
    raise RuntimeError(f"Timed out waiting for {description}")


def painted_marker(color, cols, rows):
    red, green, blue = color
    line = " " * (cols - 1)
    return (f"\033[48;2;{red};{green};{blue}m" +
            "".join(f"\033[{i};1H{line}" for i in range(1, rows + 1)) +
            "\033[0m\033[H").encode()


def workload(directory, lines):
    # Child output goes through the real console, including the host's ConPTY.
    import msvcrt
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    cols, rows = os.get_terminal_size(sys.stdout.fileno())
    output = sys.stdout.buffer
    ready = painted_marker(READY, cols, rows)
    done = painted_marker(DONE, cols, rows)
    output.write(ready)
    output.flush()
    (directory / "size").write_text(f"{cols}x{rows}")
    def wait_for_grid():
        nonlocal cols, rows, ready, done
        new_size = os.get_terminal_size(sys.stdout.fileno())
        if new_size != (cols, rows):
            cols, rows = new_size
            ready = painted_marker(READY, cols, rows)
            done = painted_marker(DONE, cols, rows)
            output.write(ready)
            output.flush()
            (directory / "size").write_text(f"{cols}x{rows}")
        return (directory / "go").exists()
    wait_until(wait_for_grid, 45, "parent")
    block = "".join(f"\033[38;5;{i % 216 + 16}m{i:04} C:\\src/a.rs  │ 日本語 │ abc0123456789\033[0m\r\n"
                    for i in range(100)).encode()
    start = time.perf_counter_ns()
    for _ in range(lines // 100):
        output.write(block)
    output.write(done)
    output.flush()
    (directory / "write.json").write_text(json.dumps([start, time.perf_counter_ns()]))
    for i in range(KEY_SAMPLES):
        wait_until(lambda: msvcrt.kbhit() or (directory / "finish").exists(), 30, "input")
        if (directory / "finish").exists():
            return
        pressed = msvcrt.getwch()
        if pressed != "x":
            (directory / "input-error").write_text(f"key={ord(pressed):#x}")
            raise RuntimeError("unexpected benchmark input")
        output.write(ready if i % 2 == 0 else done)
        output.flush()
    wait_until((directory / "finish").exists, 45, "finish")


def executable(name):
    path = Path(shutil.which(name) or name).resolve()
    shim = path.with_suffix(".shim")
    if shim.is_file():
        for line in shim.read_text(encoding="utf-8-sig").splitlines():
            if line.startswith("path = "):
                return line.partition("=")[2].strip().strip('"')
    return str(path)


def nushell_executable():
    return subprocess.check_output(
        [executable("nu"), "-n", "-c", "$nu.current-exe"], encoding="utf-8"
    ).strip()


def wezterm_start(window_class, cwd=None, options=(), binary=None):
    command = [binary or executable("wezterm-gui"), *options, "start", "--always-new-process", "--class", window_class]
    if cwd is not None:
        command.extend(["--cwd", str(cwd)])
    return command


def find_window(pid, window_class=None):
    import psutil
    try:
        processes = {pid, *(p.pid for p in psutil.Process(pid).children(recursive=True))}
    except psutil.NoSuchProcess:
        return None
    found = []
    user = ctypes.windll.user32

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def enum(hwnd, _):
        owner = wintypes.DWORD()
        user.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value in processes and user.IsWindowVisible(hwnd):
            name = ctypes.create_unicode_buffer(256)
            user.GetClassNameW(hwnd, name, len(name))
            if window_class and name.value != window_class:
                return True
            if name.value not in ("ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS") and user.GetWindowTextLengthW(hwnd):
                found.append((hwnd, owner.value))
        return True

    user.EnumWindows(enum, 0)
    return found[0] if found else None


def place_on_screen(hwnd):
    user = ctypes.windll.user32
    if not user.SetWindowPos(hwnd, -1, 40, 45, 0, 0, 0x0001 | 0x0010):
        raise ctypes.WinError()


def activate(hwnd):
    user = ctypes.windll.user32
    if user.GetForegroundWindow() != hwnd:
        user.SetForegroundWindow(hwnd)
    if user.GetForegroundWindow() != hwnd:
        user.SwitchToThisWindow(hwnd, True)
    if user.GetForegroundWindow() != hwnd:
        # When another terminal already owns foreground, Windows may ignore
        # activation from the test process's separate input queue.
        foreground = user.GetWindowThreadProcessId(user.GetForegroundWindow(), None)
        current = ctypes.windll.kernel32.GetCurrentThreadId()
        if foreground and user.AttachThreadInput(current, foreground, True):
            try:
                user.BringWindowToTop(hwnd)
                user.SetForegroundWindow(hwnd)
            finally:
                user.AttachThreadInput(current, foreground, False)
    wait_until(lambda: user.GetForegroundWindow() == hwnd, 3, "active test window")

def visible_client(hwnd):
    user = ctypes.windll.user32
    rect = wintypes.RECT()
    user.GetClientRect(hwnd, ctypes.byref(rect))
    origin = wintypes.POINT()
    user.ClientToScreen(hwnd, ctypes.byref(origin))
    for x, y in [(5,5),(rect.right-6,5),(5,rect.bottom-6),(rect.right//2,rect.bottom//2),
                 (rect.right-6,rect.bottom-6)]:
        point = wintypes.POINT(origin.x+x, origin.y+y)
        covering = user.GetAncestor(user.WindowFromPoint(point), 2)
        if covering != hwnd:
            name = ctypes.create_unicode_buffer(128)
            user.GetClassNameW(covering, name, len(name))
            raise RuntimeError(f"Test window occluded at ({point.x}, {point.y}) by {name.value!r}")
    return (origin.x, origin.y, origin.x+rect.right, origin.y+rect.bottom)


def capture(hwnd):
    from PIL import ImageGrab
    return ImageGrab.grab(bbox=visible_client(hwnd), all_screens=True)


def run_host(kind, binary, lines, directory, personal=False):
    import mss
    import psutil
    path = Path(directory)
    child = [sys.executable, str(Path(__file__).resolve()), "--child", str(path), "--lines", str(lines)]
    if personal and kind == "wezterm":
        command = [*wezterm_start("LazttyBenchWezTerm", binary=binary), "--"]
    elif personal:
        command = [binary, "--"]
    elif kind.startswith("wezterm"):
        options = ["--skip-config", "--config", "initial_cols=100", "--config", "initial_rows=30",
                    "--config", "enable_tab_bar=false", "--config", "window_close_confirmation='NeverPrompt'",
                    "--config", "font=wezterm.font('Cascadia Mono')", "--config", "font_size=12.0",
                    "--config", "window_decorations='RESIZE'"]
        if kind == "wezterm-acrylic":
            options += ["--config", "window_background_opacity=0.55", "--config", "win32_system_backdrop='Acrylic'"]
        command = wezterm_start("LazttyBenchWezTerm", binary=binary, options=options)
    else:
        command = [binary, "--no-config"]
        if kind != "laztty":
            command += ["--background", kind.removeprefix("laztty-")]
        command += ["--"]
    launched = time.perf_counter_ns()
    proc = subprocess.Popen([*command, *child], cwd=ROOT)
    try:
        window_class = "LazttyBenchWezTerm" if kind.startswith("wezterm") else "LazttyWindow"
        hwnd, owner = wait_until(lambda: find_window(proc.pid, window_class), 25, f"{kind} window")
        if personal:
            wait_until(lambda: ctypes.windll.user32.IsZoomed(hwnd), 8, f"{kind} maximized as configured")
        else:
            place_on_screen(hwnd)
        activate(hwnd)  # DWM can replace an inactive Acrylic backdrop with a solid color.
        gui = psutil.Process(owner)
        def unobscured_bounds():
            try:
                return visible_client(hwnd)
            except RuntimeError:
                # The native maximize animation can still be moving the visible frame.
                return None
        left, top, right, bottom = wait_until(unobscured_bounds, 4, "unobscured benchmark window")
        region = {"left": left + (right-left)//4, "top": (top+bottom)//2,
                  "width": (right-left)//2 + 1, "height": 1}
        grabber = mss.MSS()
        def marker(color):
            # Read a single desktop scanline after composition. PrintWindow can
            # omit DComp visuals. Avoid a full monitor readback for every poll.
            frame = grabber.grab(region)
            for x in (0, frame.width // 2, frame.width - 1):
                actual = frame.pixel(x, 0)
                if max(abs(a-b) for a,b in zip(color, actual)) > 8:
                    return None
            return time.perf_counter_ns()
        ready = wait_until(lambda: marker(READY), 25, f"{kind} initial pixels")
        size_file = path / "size"
        size = wait_until(lambda: size_file.read_text() if size_file.exists() else None, 3, "initial grid")
        if not personal and size != "100x30":
            cols, rows = map(int, size.split("x"))
            outer = wintypes.RECT()
            user = ctypes.windll.user32
            user.GetWindowRect(hwnd, ctypes.byref(outer))
            cell_w = round((right-left) / cols)
            cell_h = round((bottom-top) / rows)
            if not user.SetWindowPos(hwnd, -1, 40, 45, outer.right-outer.left+(100-cols)*cell_w,
                                      outer.bottom-outer.top+(30-rows)*cell_h, 0x0010):
                raise ctypes.WinError()
            wait_until(lambda: size_file.read_text() == "100x30", 5, f"{kind} normalize {size} to 100x30")
            wait_until(lambda: marker(READY), 5, "resized pixels")
            size = "100x30"
        t0 = gui.cpu_times()
        idle0 = time.perf_counter()
        time.sleep(1)
        t1 = gui.cpu_times()
        idle_time = time.perf_counter() - idle0
        rss = gui.memory_info().rss
        (path / "go").touch()
        visible = wait_until(lambda: marker(DONE), 45, f"{kind} final pixels")
        wait_until((path / "write.json").exists, 5, "child result")
        begin, end = json.loads((path / "write.json").read_text())
        t2 = gui.cpu_times()
        key_ms = []
        user = ctypes.windll.user32
        scan = user.MapVirtualKeyW(ord("X"), 0)
        for index in range(KEY_SAMPLES):
            # Post to the test HWND. No input is sent to the user's foreground application.
            sent = time.perf_counter_ns()
            if not user.PostMessageW(hwnd, 0x0100, ord("X"), 1 | scan << 16):
                raise ctypes.WinError()
            if not user.PostMessageW(hwnd, 0x0101, ord("X"), 1 | scan << 16 | 3 << 30):
                raise ctypes.WinError()
            try:
                got = wait_until(lambda: marker(READY if index % 2 == 0 else DONE), 5, "key to pixels")
            except RuntimeError as error:
                detail = (path / "input-error")
                raise RuntimeError(f"{kind} key {index+1}: {detail.read_text() if detail.exists() else 'no matching pixels'}, host exit={proc.poll()}") from error
            key_ms.append((got - sent) / 1e6)
        grabber.close()
        visible_client(hwnd)
        if ctypes.windll.user32.GetForegroundWindow() != hwnd:
            raise RuntimeError(f"{kind} lost foreground during measurement")
        return {"host": kind, "grid": size_file.read_text() if personal else size, "lines": lines,
                "startup_visible_ms": (ready-launched)/1e6, "write_ms": (end-begin)/1e6,
                "burst_visible_ms": (visible-begin)/1e6, "host_cpu_ms": 1000*(t2.user+t2.system-t1.user-t1.system),
                "idle_host_cpu_pct_of_one_core": 100*(t1.user+t1.system-t0.user-t0.system)/idle_time,
                "host_working_set_mib": rss/2**20, "key_visible_ms": statistics.median(key_ms),
                "key_samples_ms": key_ms}
    finally:
        (path / "finish").touch()
        (path / "go").touch(exist_ok=True)
        try:
            proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            proc.terminate()
            proc.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--interactive", action="store_true",
                        help="allow foreground/topmost test windows and desktop capture")
    parser.add_argument("--laztty", default=str(ROOT / "target/release/laztty.exe"))
    parser.add_argument("--wezterm", default="wezterm-gui")
    parser.add_argument("--hosts", nargs="+", choices=["laztty", "wezterm", "laztty-acrylic", "wezterm-acrylic", "laztty-transparent"],
                        default=["laztty", "wezterm"])
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--personal-profile", action="store_true",
                        help="use normal configured startup and maximized geometry on both hosts")
    parser.add_argument("--lines", type=int, default=10000)
    parser.add_argument("--json", type=Path)
    parser.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.child:
        return workload(args.child, args.lines)
    if not args.interactive:
        parser.error("desktop benchmark requires --interactive; it changes window focus and captures the screen")
    if args.lines < 100 or args.lines % 100 or args.rounds < 1:
        parser.error("rounds must be positive and lines a positive multiple of 100")
    if args.personal_profile and any(h not in ("laztty", "wezterm") for h in args.hosts):
        parser.error("--personal-profile uses each host's own backdrop; select laztty or wezterm")
    ctypes.windll.user32.SetProcessDPIAware()
    rows = []
    for i in range(args.rounds):
        for kind in args.hosts[::1 if i % 2 == 0 else -1]:
            with tempfile.TemporaryDirectory(prefix="laztty-bench-") as directory:
                binary = args.wezterm if kind.startswith("wezterm") else args.laztty
                row = run_host(kind, executable(binary), args.lines, directory, args.personal_profile)
                print(json.dumps(row), flush=True)
                rows.append(row)
    for kind in args.hosts:
        group = [r for r in rows if r["host"] == kind]
        print(kind, {k: round(statistics.median(r[k] for r in group), 2) for k in group[0]
                     if isinstance(group[0][k], float)})
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(rows, indent=2) + "\n")


if __name__ == "__main__":
    main()
