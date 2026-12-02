# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise the installed Japanese IME against a temporary laztty/Neovim window."""
import argparse
import ctypes
from ctypes import wintypes
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from PIL import ImageGrab
from bench_windows import ROOT, activate, executable, find_window, wait_until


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


def run(binary, evidence):
    user.SetProcessDPIAware()
    previous_window = user.GetForegroundWindow()
    evidence.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="laztty-ime-") as tmp:
        root = Path(tmp)
        filename = root / "edit.txt"
        observed = root / "observed.txt"
        proc = subprocess.Popen([
            str(binary), "--no-config", "--", executable("nvim"), "--clean", "-i", "NONE", "-n",
            "-c", "autocmd TextChangedI * call writefile(getline(1, '$'), 'observed.txt')",
            "-c", "startinsert", filename.name,
        ], cwd=root)
        hwnd = ime = was_open = None
        try:
            hwnd, _ = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 10, "IME test HWND")
            activate(hwnd)
            time.sleep(.7)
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
            for c in "nihon":
                physical_key(hwnd, ord(c.upper()))
            time.sleep(.4)
            image(hwnd, evidence / "preedit.png")
            interim = observed.read_text(encoding="utf-8").strip() if observed.exists() else ""
            print("Neovim text before conversion", repr(interim), flush=True)
            if interim:
                raise RuntimeError(f"IME preedit already reached Neovim: {interim!r}")
            physical_key(hwnd, 0x20)
            time.sleep(.3)
            image(hwnd, evidence / "conversion.png")
            physical_key(hwnd, 0x20)
            time.sleep(.3)
            image(hwnd, evidence / "candidates.png")
            physical_key(hwnd, 0x0d)
            result = wait_until(lambda: observed.read_text(encoding="utf-8").strip() if observed.exists() else None,
                                5, "Neovim committed composition")
            print("Neovim committed", repr(result), flush=True)
            if not any("\u3040" <= c <= "\u9fff" for c in result):
                raise RuntimeError(f"Expected a Japanese conversion result, got {result!r}")
        finally:
            held_foreground = bool(hwnd and user.GetForegroundWindow() == hwnd)
            if hwnd and was_open is not None:
                if bool(user.SendMessageW(ime, 0x283, 0x5, 0)) != was_open:
                    if user.GetForegroundWindow() == hwnd:
                        physical_key(hwnd, 0x16 if was_open else 0x1a)
                    else:
                        user.SendMessageW(ime, 0x283, 0x6, int(was_open))
            if hwnd:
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
    args = parser.parse_args()
    run(args.binary.resolve(), args.evidence.resolve())
