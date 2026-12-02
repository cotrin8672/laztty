# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Compare the user's actual WezTerm config with ordinary laztty startup on this desktop."""
import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unicodedata

from bench_windows import ROOT, activate, executable, find_window, wait_until

user = ctypes.windll.user32
MARK = (187, 45, 113)
GLYPH_SAMPLES = {
    "prompt": "~/src/laztty",
    "latin": "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
    "digits": "0123456789/\\:;,.+-=",
    "japanese": "日本語入力端末設定状態確認英数字ひらがなカタカナ",
    "diagnostic": "error[E0382]: 値が移動しました (main.rs:42)",
}


def glyph_rows():
    for index, (label, sample) in enumerate(GLYPH_SAMPLES.items()):
        for reverse in (False, True):
            for bold in (False, True):
                row = 14 + index * 4 + 2 * reverse + bold
                yield row, label, sample, reverse, bold


def sample_width(text):
    return sum(2 if unicodedata.east_asian_width(c) in ("W", "F") else 1 for c in text)


def child(directory):
    import msvcrt
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    until = time.monotonic() + 30
    previous = None
    while time.monotonic() < until and not (directory / "stop").exists():
        size = tuple(os.get_terminal_size())
        if size != previous:
            previous = size
            content = ("\x1b[2J\x1b[H\x1b[1m~/src/laztty\x1b[0m  main\r\n"
                       "\x1b[3;3H\x1b[48;2;187;45;113m \x1b[0m"
                       "\x1b[5;1H日本語と端末  │  A日本語B  │  / \\  │  ┌────┐    "
                       "\x1b[7;1H" + "".join(f"\x1b[{30+i}mcolor{i}   " for i in range(8)) +
                       "\x1b[0m\x1b[9;1H\x1b[32m❯\x1b[0m nvim src/main.rs\x1b[11;1H")
            for row, _, sample, reverse, bold in glyph_rows():
                if row > size[1] or sample_width(sample) + 3 > size[0]:
                    continue
                fg, bg = (24, 240) if reverse else (240, 24)
                content += (f"\x1b[{row};1H\x1b[0;{1 if bold else 22};38;2;{fg};{fg};{fg};"
                            f"48;2;{bg};{bg};{bg}m {sample}  \x1b[0m")
            content += "\x1b[11;1H"
            sys.stdout.buffer.write(content.encode())
            sys.stdout.buffer.flush()
            (directory / "size").write_text(json.dumps(size))
        time.sleep(.05)


def window_rect(hwnd, client=False):
    rect = wintypes.RECT()
    if client:
        user.GetClientRect(hwnd, ctypes.byref(rect))
        pt = wintypes.POINT()
        user.ClientToScreen(hwnd, ctypes.byref(pt))
        return pt.x, pt.y, pt.x + rect.right, pt.y + rect.bottom
    user.GetWindowRect(hwnd, ctypes.byref(rect))
    return rect.left, rect.top, rect.right, rect.bottom


def backing_window():
    user.CreateWindowExW.restype = wintypes.HWND
    # Both Acrylic windows see the same solid backdrop, with no other desktop content.
    hwnd = user.CreateWindowExW(0x08000080, "STATIC", "", 0x90000004,
                                0, 0, user.GetSystemMetrics(0), user.GetSystemMetrics(1),
                                None, None, None, None)
    if not hwnd:
        raise ctypes.WinError()
    user.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x0013)
    return hwnd


def run(kind, output, profile, binary):
    from PIL import ImageChops, ImageGrab
    with tempfile.TemporaryDirectory(prefix="laztty-compare-") as tmp:
        directory = Path(tmp)
        workload = [sys.executable, str(Path(__file__).resolve()), "--child", directory]
        if kind == "wezterm":
            command = [executable("wezterm-gui"), "start", "--always-new-process", "--class", "LazttyCompare", "--"]
            window_class = "LazttyCompare"
        else:
            options = ["--config-file", str(profile.resolve())] if profile else []
            command = [str(binary), *options, "--"]
            window_class = "LazttyWindow"
        backing = backing_window()
        proc = subprocess.Popen([*command, *workload], cwd=ROOT)
        try:
            hwnd, _ = wait_until(lambda: find_window(proc.pid, window_class), 15, f"{kind} HWND")
            wait_until(lambda: (directory / "size").exists(), 15, "PTY fixture")
            activate(hwnd)
            time.sleep(.8)
            initial_outer = window_rect(hwnd)
            initially_maximized = bool(user.IsZoomed(hwnd))
            user.ShowWindow(hwnd, 3)
            user.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x0013)
            activate(hwnd)
            time.sleep(.8)
            bounds = window_rect(hwnd, True)
            image = ImageGrab.grab(bounds, all_screens=True).convert("RGB")
            channels = image.split()
            masks = [band.point([255 if abs(n-v) <= 1 else 0 for n in range(256)])
                     for band, v in zip(channels, MARK)]
            marker = ImageChops.multiply(ImageChops.multiply(*masks[:2]), masks[2]).getbbox()
            if not marker:
                image.save(output / f"{kind}-failure.png")
                raise AssertionError(f"{kind} marker missing")
            w, h = marker[2]-marker[0], marker[3]-marker[1]
            result = dict(initially_maximized=initially_maximized, initial_outer=initial_outer,
                          maximized_client=bounds, grid=json.loads((directory / "size").read_text()),
                          cell_px=[w, h], grid_origin_px=[marker[0]-2*w, marker[1]-2*h])
            ox, oy = result["grid_origin_px"]
            coverage = {}
            for row, label, sample, reverse, bold in glyph_rows():
                cells = sample_width(sample)
                if row > result["grid"][1] or cells + 3 > result["grid"][0]:
                    continue
                left, top = ox + w, oy + (row - 1) * h
                region = image.crop((left, top, left + cells*w, top + h)).convert("L")
                fg, bg = (24, 240) if reverse else (240, 24)
                # The blank cell before the sample verifies the explicit opaque background.
                actual_bg = image.getpixel((ox + w//2, top + h//2))
                assert max(abs(channel - bg) for channel in actual_bg) <= 1, (row, actual_bg)
                hist = region.histogram()
                ink = sum(count * (value - bg) / (fg - bg) for value, count in enumerate(hist))
                coverage[f"{label}-{'dark' if reverse else 'light'}-{'bold' if bold else 'regular'}"] = round(ink, 2)
            result["glyph_coverage_px"] = coverage
            image.save(output / f"{kind}.png")
            print(kind, json.dumps(result), flush=True)
            return result
        finally:
            (directory / "stop").touch()
            try:
                proc.wait(8)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(5)
            user.DestroyWindow(backing)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--child", type=Path)
    parser.add_argument("--laztty-config", type=Path, help="use an explicit profile for diagnosis")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/personal")
    args = parser.parse_args()
    if args.child:
        child(args.child)
    else:
        from PIL import Image, ImageDraw
        user.SetProcessDPIAware()
        args.out.mkdir(parents=True, exist_ok=True)
        results = {kind: run(kind, args.out, args.laztty_config, args.binary.resolve())
                   for kind in ("wezterm", "laztty")}
        (args.out / "result.json").write_text(json.dumps(results, indent=2) + "\n")
        sheet = Image.new("RGB", (760, 480), "#18212b")
        draw = ImageDraw.Draw(sheet)
        for i, kind in enumerate(results):
            y = i * 240
            draw.text((8, y + 5), "WezTerm" if i == 0 else "laztty", fill="white")
            with Image.open(args.out / f"{kind}.png") as source:
                sheet.paste(source.crop((0, 0, 760, 216)), (0, y + 24))
        sheet.save(args.out / "comparison.png")
        # Show the same bold rows at native resolution. Use the measured grid
        # origin for each host so a pixel of window padding isn't a glyph shift.
        cells = [tuple(result["cell_px"]) for result in results.values()]
        if cells[0] == cells[1] and all(len(r["glyph_coverage_px"]) == len(GLYPH_SAMPLES)*4 for r in results.values()):
            w, h = cells[0]
            rows = [(row, sample_width(sample)) for row, _, sample, reverse, bold in glyph_rows() if bold and not reverse]
            width = (max(count for _, count in rows) + 2) * w
            samples = Image.new("RGB", (width * 2, 24 + h * len(rows)), (24, 24, 24))
            draw = ImageDraw.Draw(samples)
            for i, (host, result) in enumerate(results.items()):
                draw.text((i * width + w, 4), host, fill="white")
                ox, oy = result["grid_origin_px"]
                with Image.open(args.out / f"{host}.png") as source:
                    for j, (row, count) in enumerate(rows):
                        y = oy + (row - 1) * h
                        samples.paste(source.crop((ox, y, ox + (count+2)*w, y + h)), (i * width, 24 + j*h))
            samples.save(args.out / "bold-comparison.png")
