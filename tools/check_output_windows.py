# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "mss"]
# ///
"""Check physical keyboard input and displayed frames during sustained PTY output."""
import argparse
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

BEFORE = (37, 118, 191)
AFTER = (200, 73, 122)
PHASES = [(45, 153, 80), (182, 111, 41), (121, 90, 174)]


def child(directory):
    import msvcrt
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    output = sys.stdout.buffer
    cols, rows = os.get_terminal_size()
    start = time.perf_counter()
    frames = 0
    received = False

    def marker(color):
        return ("\x1b[48;2;%d;%d;%dm    " % color).encode()
    try:
        output.write(b"\x1b[?1049h\x1b[?25l")
        while time.perf_counter() - start < 30:
            if msvcrt.kbhit() and msvcrt.getwch() == "x":
                (directory / "input-ns").write_text(str(time.perf_counter_ns()))
                received = True
            phase = PHASES[int((time.perf_counter() - start) * 6) % len(PHASES)]
            row = (f"{frames:07d}  実行中  /  " + "abcdefgh " * (cols // 10))[:cols - 8]
            body = "".join(f"\x1b[{y};1H\x1b[38;5;{16+(frames+y)%192}m{row}" for y in range(2, rows))
            output.write(b"\x1b[H" + marker(AFTER if received else BEFORE) + marker(phase)
                         + b"\x1b[0m" + body.encode() + b"\x1b[0m")
            output.flush()
            frames += 1
    except KeyboardInterrupt:
        (directory / "interrupted").write_text(str(frames))
    finally:
        output.write(b"\x1b[0m\x1b[?25h\x1b[?1049l")
        output.flush()


def check(kind, binary, directory):
    import mss
    from bench_windows import activate, executable, find_window, visible_client, wait_until
    from check_config_windows import close
    from check_daily_windows import chord
    from check_windows import wait_file

    cls = "LazttyWindow" if kind == "laztty" else "LazttyOutputCompare"
    host = ([binary] if kind == "laztty" else
            [executable("wezterm-gui"), "start", "--always-new-process", "--class", cls, "--cwd", str(directory)])
    run_child = f"^'{sys.executable}' '{Path(__file__).resolve()}' --child '{directory}'"
    (directory / "load.nu").write_text(run_child, encoding="utf-8")
    (directory / "proof.nu").write_text("'resumed' | save -f resumed")
    # Use the same shell executable for both GUIs. A PATH shim can itself
    # exit on Ctrl+C, independently of how quickly the GUI handles input.
    nu = subprocess.check_output([executable("nu"), "-n", "-c", "$nu.current-exe"], encoding="utf-8").strip()
    proc = subprocess.Popen([*host, "--", nu, "--no-history"], cwd=directory)
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, "Nushell HWND")
        activate(hwnd)
        wait_until(lambda: ctypes.windll.user32.IsZoomed(hwnd), 5, "daily maximized startup")
        def type_command(line):
            for c in line + "\r":
                vk = ctypes.windll.user32.VkKeyScanW(ord(c))
                assert 0 <= vk < 256, f"expected an unmodified key for {c!r}"
                chord(hwnd, vk, settle=.015)
        time.sleep(1)
        type_command("source load.nu")
        left, top, _, _ = visible_client(hwnd)
        with mss.MSS() as grabber:
            # The marker consists of two adjacent runs of four cells. Sample
            # a scanline and decode both colors without assuming a cell width.
            def state():
                line = grabber.grab(dict(left=left+2, top=top+6, width=140, height=1))
                first = line.pixel(0, 0)
                if first not in (BEFORE, AFTER):
                    return None
                for x in range(4, line.width, 2):
                    color = line.pixel(x, 0)
                    if color in PHASES:
                        return first, color
                return None
            wait_until(state, 8, "first live frame")
            for phase in PHASES:
                wait_until(lambda: state() == (BEFORE, phase), 3, "output advances before input")
            sent = time.perf_counter_ns()
            chord(hwnd, ord("X"), settle=0)
            wait_until(lambda: (state() or (None,))[0] == AFTER, 8, "input echoed during output")
            echoed_ms = (time.perf_counter_ns() - sent) / 1e6
            received_ms = (int((directory / "input-ns").read_text()) - sent) / 1e6
            for phase in PHASES:
                wait_until(lambda: state() == (AFTER, phase), 3, "output advances after input")
        chord(hwnd, 0x11, ord("C"))
        frames = int(wait_file(directory / "interrupted"))
        time.sleep(.4)
        type_command("source proof.nu")
        wait_file(directory / "resumed", "resumed")
        type_command("exit")
        assert proc.wait(5) == 0
        print(f"{kind}: {frames} child updates; key to child {received_ms:.1f} ms, key to display {echoed_ms:.1f} ms; Ctrl+C and Nushell recovery passed")
        return dict(host=kind, child_updates=frames, key_to_child_ms=received_ms, key_to_display_ms=echoed_ms)
    finally:
        close(proc, hwnd)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/laztty.exe"))
    parser.add_argument("--child", type=Path)
    parser.add_argument("--compare", action="store_true", help="also exercise the personal WezTerm profile")
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    if args.child:
        child(args.child)
    else:
        ctypes.windll.user32.SetProcessDPIAware()
        if args.rounds < 1:
            parser.error("rounds must be positive")
        hosts = ("wezterm", "laztty") if args.compare else ("laztty",)
        samples = []
        for trial in range(args.rounds):
            for kind in (hosts if trial % 2 == 0 else reversed(hosts)):
                with tempfile.TemporaryDirectory(prefix="laztty-output-") as tmp:
                    samples.append(check(kind, args.binary.resolve(), Path(tmp)))
        if args.json:
            args.json.parent.mkdir(exist_ok=True, parents=True)
            args.json.write_text(json.dumps(samples, indent=2) + "\n")
