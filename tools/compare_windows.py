# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Compare terminal clients on an explicitly opted-in interactive Windows desktop.

No backdrop is installed. Transparent client areas retain the desktop's current
composition; numerical glyph/icon comparisons use the fixture's opaque cells.
"""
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

from bench_windows import ROOT, activate, executable, find_window, visible_client, wait_until

user = ctypes.windll.user32
MARK = (187, 45, 113)
PROMPT_ICONS = {"windows": "󰖳", "folder": "󰉋", "github": "", "branch": ""}
GLYPH_SAMPLES = {
    "prompt": "~/src/laztty",
    "latin": "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
    "digits": "0123456789/\\:;,.+-=",
    "japanese": "日本語入力端末設定状態確認英数字ひらがなカタカナ",
    "diagnostic": "error[E0382]: 値が移動しました (main.rs:42)",
    "kanji": "編集保存検索履歴表示選択削除画面移動終了",
    "kana": "あいうえおっゃゅょアカサタナッャュョー",
}


def glyph_rows():
    for index, (label, sample) in enumerate(GLYPH_SAMPLES.items()):
        for reverse in (False, True):
            for bold in (False, True):
                row = 14 + index * 4 + 2 * reverse + bold
                yield row, label, sample, reverse, bold


def sample_width(text):
    return sum(2 if unicodedata.east_asian_width(c) in ("W", "F") else 1 for c in text)


def glyph_errors(output, results):
    from PIL import Image, ImageChops, ImageStat
    ref, current = results["wezterm"], results["laztty"]
    if ref["cell_px"] != current["cell_px"]:
        return {}
    w, h = ref["cell_px"]
    errors = {}
    with Image.open(output / "wezterm.png") as wezterm, Image.open(output / "laztty.png") as laztty:
        for row, label, sample, reverse, bold in glyph_rows():
            key = f"{label}-{'dark' if reverse else 'light'}-{'bold' if bold else 'regular'}"
            if not all(key in host["glyph_coverage_px"] for host in (ref, current)):
                continue
            tiles = []
            for host, image in ((ref, wezterm), (current, laztty)):
                x, y = host["grid_origin_px"]
                left, top = x + w, y + (row - 1) * h
                tiles.append(image.crop((left, top, left + sample_width(sample)*w, top+h)).convert("L"))
            diff = ImageChops.difference(*tiles)
            errors[key] = round(ImageStat.Stat(diff).mean[0] / 216, 6)
    return errors


def icon_errors(output, results):
    """Compare both cells of each icon, including the part painted under the next letter."""
    from PIL import Image, ImageChops, ImageStat
    ref, current = results["wezterm"], results["laztty"]
    if ref["cell_px"] != current["cell_px"] or not all(
        "windows-overhang-px" in host.get("prompt_icon_ink", {}) for host in (ref, current)
    ):
        return {}
    w, h = ref["cell_px"]
    errors = {}
    with Image.open(output / "wezterm.png") as reference, Image.open(output / "laztty.png") as actual:
        for index, name in enumerate(PROMPT_ICONS):
            for label, column, row in (("space", 1, 11), ("adjacent", 4, 12)):
                tiles = []
                for image, host in ((reference, ref), (actual, current)):
                    ox, oy = host["grid_origin_px"]
                    x, y = ox + (8 * index + column) * w, oy + row * h
                    tiles.append(image.crop((x, y, x + 2*w, y + h)).convert("RGB"))
                means = ImageStat.Stat(ImageChops.difference(*tiles)).mean
                errors[f"{name}-{label}"] = round(sum(means) / (3 * 255), 6)
    return errors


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
            if size[1] >= 12 and size[0] >= len(PROMPT_ICONS)*8:
                # One free cell, followed by the same icon immediately beside X.
                content += ("\x1b[12;1H\x1b[38;2;240;240;240;48;2;24;24;24m"
                            + "".join(f" {glyph} X{glyph}X  " for glyph in PROMPT_ICONS.values()) + "\x1b[0m")
                if size[1] >= 13:
                    # White icon, including any overhang, beside a blue letter
                    # on a red cell. The first X is the isolated control.
                    icon = "\x1b[38;2;240;240;240;48;2;24;24;24m"
                    label = "\x1b[38;2;32;128;255;48;2;120;32;32mX"
                    content += "\x1b[13;1H" + "".join(
                        f"{icon} {glyph} {label}{icon}{glyph}{label}{icon}  " for glyph in PROMPT_ICONS.values()
                    ) + "\x1b[0m"
                    if size[0] > len(PROMPT_ICONS)*8:
                        content += f"\x1b[13;{size[0]}H{icon}{PROMPT_ICONS['windows']}\x1b[0m"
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


def unobscured_client(hwnd):
    """Reject a capture if any visible top-level window overlaps its client."""
    if user.GetForegroundWindow() != hwnd:
        raise RuntimeError("Comparison window lost foreground before capture")
    bounds = visible_client(hwnd)
    blockers = []
    found = False

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def visit(other, _):
        nonlocal found
        if other == hwnd:
            found = True
            return False
        if not user.IsWindowVisible(other) or user.IsIconic(other):
            return True
        cloaked = wintypes.DWORD()
        if not ctypes.windll.dwmapi.DwmGetWindowAttribute(other, 14, ctypes.byref(cloaked), 4) and cloaked.value:
            return True
        left, top, right, bottom = window_rect(other)
        if max(left, bounds[0]) < min(right, bounds[2]) and max(top, bounds[1]) < min(bottom, bounds[3]):
            blockers.append(other)
        return True

    # EnumWindows enumerates top-level windows in Z order; stop at our host.
    user.EnumWindows(visit, 0)
    if not found or blockers:
        raise RuntimeError("Comparison client is obscured; no screenshot saved")
    return bounds


def capture_client(hwnd):
    from PIL import ImageGrab
    activate(hwnd)
    time.sleep(.3)
    bounds = unobscured_client(hwnd)
    image = ImageGrab.grab(bbox=bounds, all_screens=True).convert("RGB")
    if unobscured_client(hwnd) != bounds:
        raise RuntimeError("Comparison window moved during capture; no screenshot saved")
    return image


def compose_clients(images):
    """Join only client pixels; any padding is a generated solid color."""
    from PIL import Image
    sheet = Image.new("RGB", (sum(image.width for image in images), max(image.height for image in images)), "#18212b")
    x = 0
    for image in images:
        sheet.paste(image, (x, 0))
        x += image.width
    return sheet


def run(kind, output, profile, binary, points=None):
    from PIL import ImageChops
    with tempfile.TemporaryDirectory(prefix="laztty-compare-") as tmp:
        directory = Path(tmp)
        workload = [sys.executable, str(Path(__file__).resolve()), "--child", directory]
        if kind == "wezterm":
            options = ["--config", f"font_size={points}"] if points else []
            command = [executable("wezterm-gui"), *options, "start", "--always-new-process", "--class", "LazttyCompare",
                       "--cwd", str(ROOT), "--"]
            window_class = "LazttyCompare"
        else:
            options = ["--config-file", str(profile.resolve())] if profile else []
            if points:
                options += ["--font-size", str(points)]
            command = [str(binary), *options, "--"]
            window_class = "LazttyWindow"
        proc = subprocess.Popen([*command, *workload], cwd=ROOT)
        try:
            hwnd, _ = wait_until(lambda: find_window(proc.pid, window_class), 15, f"{kind} HWND")
            wait_until(lambda: (directory / "size").exists(), 15, "PTY fixture")
            activate(hwnd)
            time.sleep(.8)
            initial_outer = window_rect(hwnd)
            initially_maximized = bool(user.IsZoomed(hwnd))
            user.ShowWindow(hwnd, 3)
            activate(hwnd)
            time.sleep(.8)
            image = capture_client(hwnd)
            bounds = window_rect(hwnd, True)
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
                          cell_px=[w, h], grid_origin_px=[marker[0]-2*w, marker[1]-2*h],
                          desktop_backdrop="uncontrolled", quantitative_scope="opaque fixture cells")
            result["backdrop_rgb"] = image.getpixel((image.width // 2, image.height // 2))
            for name, attribute in (("dark_frame", 20), ("system_backdrop", 38)):
                value = ctypes.c_int()
                if not ctypes.windll.dwmapi.DwmGetWindowAttribute(hwnd, attribute, ctypes.byref(value), 4):
                    result[name] = value.value
            ox, oy = result["grid_origin_px"]
            if result["grid"][1] >= 12 and result["grid"][0] >= len(PROMPT_ICONS)*8:
                y = oy + 11*h
                icons = {}
                for i, name in enumerate(PROMPT_ICONS):
                    for case, col, span in (("space", 1, 2), ("adjacent", 4, 1)):
                        x = ox + (8*i + col)*w
                        hist = image.crop((x, y, x + span*w, y+h)).convert("L").histogram()
                        icons[f"{name}-{case}"] = round(sum(n*(v-24)/216 for v,n in enumerate(hist)), 2)
                    def tile(col, top):
                        x = ox + (8*i + col)*w
                        return image.crop((x, top, x+w, top+h))
                    for top in (y, y+h) if result["grid"][1] >= 13 else (y,):
                        assert tile(1, top).tobytes() == tile(4, top).tobytes(), f"{name} changed shape beside X"
                    if result["grid"][1] >= 13:
                        control, neighbor = tile(3, y+h), tile(5, y+h)
                        # Fully covered blue pixels in X must survive the white icon below it.
                        blue = (32, 128, 255)
                        pairs = [(control.getpixel((x, v)), neighbor.getpixel((x, v)))
                                 for v in range(h) for x in range(w)]
                        if any(a == blue for a, _ in pairs):
                            assert all(b == blue for a, b in pairs if a == blue)
                        else:
                            # A small X may have only antialiased pixels. Its blue minus
                            # green measures coverage on both the red and gray underlay.
                            assert max(a[2] - a[1] for a, _ in pairs) > 64
                            assert all(abs((a[2] - a[1]) - (b[2] - b[1])) <= 2 for a, b in pairs)
                        icons[f"{name}-overhang-px"] = sum(a != b for a, b in pairs)
                if result["grid"][1] >= 13 and result["grid"][0] > len(PROMPT_ICONS)*8:
                    last = ox + (result["grid"][0]-1)*w
                    assert image.crop((last,y+h,last+w,y+2*h)).tobytes() == image.crop(
                        (ox+w,y+h,ox+2*w,y+2*h)).tobytes(), "last-column icon changed shape"
                result["prompt_icon_ink"] = icons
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


def side_by_side(binary, output):
    """Capture each restored shell while active, then join only their clients."""
    from contextlib import ExitStack

    def finish(proc, hwnd):
        if proc.poll() is not None:
            return
        try:
            user.PostMessageW(hwnd, 0x10, 0, 0)
            proc.wait(4)
        except (RuntimeError, subprocess.TimeoutExpired):
            # Only the test shell and its host belong to this invocation.
            import psutil
            for child in psutil.Process(proc.pid).children(recursive=True):
                try:
                    if child.name().lower() == "nu.exe":
                        child.terminate()
                except psutil.NoSuchProcess:
                    pass
            user.PostMessageW(hwnd, 0x10, 0, 0)
            try:
                proc.wait(3)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(3)

    with tempfile.TemporaryDirectory(prefix="laztty-pair-") as tmp, ExitStack() as stack:
        directory = Path(tmp)
        windows = []
        for kind, cls in (("wezterm", "LazttyPair"), ("laztty", "LazttyWindow")):
            host = ([executable("wezterm-gui"), "start", "--always-new-process", "--class", cls, "--cwd", str(ROOT)]
                    if kind == "wezterm" else [str(binary)])
            size = directory / (kind + ".json")
            gate = directory / "go"
            script = (f"while not ('{gate}' | path exists) {{ sleep 50ms }}; "
                      "clear; print (ls crates | select name type | table); "
                      f"term size | to json | save -f '{size}'")
            proc = subprocess.Popen([*host, "--", "nu", "--no-history", "-e", script], cwd=ROOT)
            try:
                hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, "comparison window")
            except Exception:
                proc.terminate()
                proc.wait(4)
                raise
            stack.callback(finish, proc, hwnd)
            wait_until(lambda: user.IsZoomed(hwnd), 6, "maximized startup")
            user.PostMessageW(hwnd, 0x112, 0xF120, 0)
            wait_until(lambda: not user.IsZoomed(hwnd), 4, "restored shell")
            windows.append((hwnd, size))
        x = 32
        for hwnd, _ in windows:
            # Keep the last shell active while positioning both windows.
            if not user.SetWindowPos(hwnd, 0, x, 120, 0, 0, 0x51):
                raise ctypes.WinError()
            time.sleep(.3)
            wait_until(lambda: abs(window_rect(hwnd)[0] - x) <= 1, 3, "position restored shell")
            x = window_rect(hwnd)[2] + 12
        if x > user.GetSystemMetrics(0):
            raise RuntimeError("Restored windows do not fit side by side on this monitor")
        gate.touch()
        grids = [wait_until(lambda: f.read_text() if f.is_file() else None, 8, "Nushell grid") for _, f in windows]
        assert json.loads(grids[0]) == json.loads(grids[1]), grids
        print("Live client positions", [window_rect(hwnd, True) for hwnd, _ in windows], flush=True)
        images = [capture_client(hwnd) for hwnd, _ in windows]
        assert images[0].size == images[1].size
        compose_clients(images).save(output / "daily-side-by-side.png")
        print("Live Nushell pair:", json.loads(grids[0]), images[0].size, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--child", type=Path)
    parser.add_argument("--interactive", action="store_true", help="allow launching, activating, maximizing/moving terminals and capturing their clients on this desktop; transparent areas may include desktop content")
    parser.add_argument("--dry-run", action="store_true", help="describe the capture plan without launching windows, changing focus, or capturing pixels")
    parser.add_argument("--side-by-side", action="store_true", help="also capture two restored interactive Nushell windows")
    parser.add_argument("--laztty-config", type=Path, help="use an explicit profile for diagnosis")
    parser.add_argument("--font-size", type=float, help="compare both profiles at this point size")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/personal")
    args = parser.parse_args()
    if args.child:
        child(args.child)
    else:
        if args.dry_run:
            print(json.dumps(dict(hosts=["wezterm", "laztty"], side_by_side=args.side_by_side,
                                  capture="individual foreground clients only", desktop_backdrop="uncontrolled",
                                  quantitative_scope="opaque fixture cells", interactive_required=True), indent=2))
            sys.exit(0)
        if not args.interactive:
            parser.error("--interactive is required to launch/move/focus terminal windows and capture their clients; use --dry-run to inspect the plan safely")
        from PIL import Image, ImageDraw
        user.SetProcessDPIAware()
        args.out.mkdir(parents=True, exist_ok=True)
        if args.side_by_side:
            side_by_side(args.binary.resolve(), args.out)
        results = {kind: run(kind, args.out, args.laztty_config, args.binary.resolve(), args.font_size)
                   for kind in ("wezterm", "laztty")}
        results["laztty"]["glyph_mean_absolute_error"] = glyph_errors(args.out, results)
        results["laztty"]["icon_mean_absolute_error"] = icon_errors(args.out, results)
        (args.out / "result.json").write_text(json.dumps(results, indent=2) + "\n")
        sheet = Image.new("RGB", (760, 480), "#18212b")
        draw = ImageDraw.Draw(sheet)
        for i, kind in enumerate(results):
            y = i * 240
            draw.text((8, y + 5), "WezTerm" if i == 0 else "laztty", fill="white")
            with Image.open(args.out / f"{kind}.png") as source:
                sheet.paste(source.crop((0, 0, 760, 216)), (0, y + 24))
        sheet.save(args.out / "comparison.png")
        # Both edges at native resolution. Omit only the empty center of the status line.
        status = Image.new("RGB", (740, 96), "#18212b")
        draw = ImageDraw.Draw(status)
        for i, kind in enumerate(results):
            y = i * 48
            draw.text((8, y + 2), "WezTerm" if i == 0 else "laztty", fill="white")
            with Image.open(args.out / f"{kind}.png") as source:
                width, height = source.size
                status.paste(source.crop((0, height - 27, 552, height)), (0, y + 19))
                status.paste(source.crop((width - 184, height - 27, width, height)), (556, y + 19))
        status.save(args.out / "status-comparison.png")
        # Show the same bold rows at native resolution. Use the measured grid
        # origin for each host so a pixel of window padding isn't a glyph shift.
        cells = [tuple(result["cell_px"]) for result in results.values()]
        if cells[0] == cells[1] and all("windows-overhang-px" in r.get("prompt_icon_ink", {}) for r in results.values()):
            w, h = cells[0]
            width = len(PROMPT_ICONS) * 8 * w
            icons = Image.new("RGB", (2 * width, 2 * (18 + 4*h)), "#18212b")
            draw = ImageDraw.Draw(icons)
            for index, (host, result) in enumerate(results.items()):
                ox, oy = result["grid_origin_px"]
                top = index * (18 + 4*h)
                draw.text((6, top + 2), "WezTerm" if host == "wezterm" else "laztty", fill="white")
                with Image.open(args.out / f"{host}.png") as source:
                    strip = source.crop((ox, oy + 11*h, ox + width, oy + 13*h))
                    icons.paste(strip.resize((2*width, 4*h), Image.Resampling.NEAREST), (0, top+18))
            icons.save(args.out / "prompt-icons.png")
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
