# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Check terminal colors against desktop pixels, including an unmodified editor theme."""
import argparse
import colorsys
import json
from collections import Counter
from pathlib import Path
import subprocess
import sys
import time

from win32_harness import (
    ROOT,
    capture,
    close,
    executable,
    find_window,
    place_on_screen,
    user,
    wait_until,
)

ANSI = [0x17191d, 0xcd5555, 0x75b66e, 0xd5b86b, 0x648dd4, 0xb080c7, 0x67b7bc, 0xc5c8cc,
        0x737780, 0xf07878, 0x9ad794, 0xf5d78a, 0x92b6f2, 0xd8a6e4, 0x97dde0, 0xf3f4f6]
TRUE = [(255, 125, 73), (117, 217, 190), (83, 151, 239), (191, 122, 243)]


def draw():
    def row(label, sgrs, width):
        return label.ljust(14) + "".join(f"\033[{s}m{' '*width}\033[0m" for s in sgrs)
    print("\033[2J\033[H\n   laztty   /   terminal colors\n", end="\r\n")
    print(row("   ANSI", range(40, 48), 6))
    print(row("   Bright", range(100, 108), 6))
    print()
    for band in range(6):
        print(row("   256" if band == 0 else "", (f"48;5;{16+band*36+i}" for i in range(36)), 2))
    print(row("   Grayscale", (f"48;5;{232+i}" for i in range(24)), 3))
    print()
    print(row("   RGB", (f"48;2;{r};{g};{b}" for r,g,b in TRUE), 12))
    print("\n   \033[38;2;117;217;190mfn\033[0m main() { \033[38;2;191;122;243mprintln!\033[0m("
          "\033[38;2;255;125;73m\"hello, terminal\"\033[0m); }", flush=True)
    time.sleep(30)


def get_screen(binary, child, check, destination):
    # Require sixteen distinct colors: the built-in theme intentionally repeats bright colors.
    palette = destination.with_name("palette.ts").resolve()
    def palette_object(values):
        names = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"]
        names += ["bright" + name[0].upper() + name[1:] for name in names]
        return json.dumps({name: f"#{value:06x}" for name, value in zip(names, values)})
    palette.write_text(
        'import { config } from "laztty";\n'
        'import { lazttyDark } from "laztty/themes";\n'
        f"config({{ script: {{ timeLimit: 1000 }}, theme: {{ ...lazttyDark, palette: {palette_object(ANSI)} }} }});\n",
        encoding="utf-8",
    )
    process = subprocess.Popen([str(binary), "--config-file", str(palette), "--background", "opaque",
                                "--", *child], cwd=ROOT)
    hwnd = None
    try:
        hwnd, _ = wait_until(lambda: find_window(process.pid, "LazttyWindow"), 15, "terminal window")
        place_on_screen(hwnd)
        def verified():
            image = capture(hwnd)
            return image if check(image) else None
        image = wait_until(verified, 10, str(destination.name))
        image.save(destination)
    finally:
        close(process, hwnd)


def run(binary, out):
    user.SetProcessDPIAware()
    out.mkdir(parents=True, exist_ok=True)
    indexed = [(r, g, b) for r in (0,95,135,175,215,255)
               for g in (0,95,135,175,215,255) for b in (0,95,135,175,215,255)]
    indexed += [(8+10*i,)*3 for i in range(24)]
    ansi = [(n >> 16, n >> 8 & 255, n & 255) for n in ANSI]
    def colors(image):
        pixels = Counter(image.get_flattened_data())
        return all(pixels[tone] >= 100 for tone in [*ansi, *indexed, *TRUE])
    get_screen(binary, [sys.executable, str(Path(__file__).resolve()), "--draw"], colors, out / "ansi.png")
    def highlighted(image):
        # Count ink colors in the upper code area; exclude title/status bars.
        region = image.crop((0, 0, image.width, image.height // 2))
        pixels = Counter(region.get_flattened_data())
        hues = {int(colorsys.rgb_to_hsv(*[v/255 for v in tone[:3]])[0]*12)
                for tone, n in pixels.items() if max(tone)-min(tone) > 48 and n > 15}
        return len(hues) >= 3
    get_screen(binary, [executable("nvim"), "--clean", "-n", "-i", "NONE", "-c", "set termguicolors number",
                        "-c", "syntax enable", "-c", "colorscheme lunaperche",
                        str(ROOT / "crates/laztty/src/options.rs")], highlighted, out / "neovim-rust.png")
    print("16 ANSI swatches, 240 extended colors and four exact RGB values found on screen. Neovim Rust syntax: >=3 hues.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--evidence", type=Path, default=ROOT / "target/measurements/color")
    parser.add_argument("--draw", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.draw:
        draw()
    else:
        run(args.binary.resolve(), args.evidence.resolve())
