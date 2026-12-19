# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow==12.2.0", "psutil==7.2.2"]
# ///
"""Record real laztty client pixels for a repeatable cursor-motion demo."""

import ctypes as ct
import hashlib
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time

from PIL import Image, ImageChops, ImageDraw, ImageFont

from distribution_desktop.fixture import Console, cup, mark
from distribution_desktop.pane_input import session_server
from distribution_desktop.window import (
    PrivateWindow, check, enable_client_area_animations, input_desktop_name,
    set_thread_dpi,
)

CURSOR = (253, 63, 169)
RULER = (45, 196, 238)
START = (4, 4)
SHORT = (6, 8)
MOVES = [SHORT, START, SHORT, START, SHORT, START, SHORT, (9, 25), (6, 10)]
LABELS = ["Short diagonal: glide", "Long jump: land + trail", "Reverse long jump: land + trail"]
CAPTION = "Actual Windows render | motion slowed 5x"


def child(case):
    try:
        return child_run(case)
    except Exception:
        import traceback
        (case / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


def child_run(case):
    term = Console()
    term.send("\x1b[2J" + mark(0, 0, RULER, 2) +
              cup(1, 4) + "LAZTTY  /  CURSOR MOTION" +
              cup(11, 4) + "Same pane. No application plugin." +
              cup(*START) + "\x1b[2 q\x1b[?25h")
    deadline = time.monotonic() + 65
    for index, target in enumerate(MOVES):
        while not (case / f"move-{index}").exists():
            if time.monotonic() > deadline:
                return
            time.sleep(0.001)
        term.send(cup(*target))
    while not (case / "stop").exists() and time.monotonic() < deadline:
        time.sleep(0.05)


def exact_bounds(image, color):
    diff = ImageChops.difference(image, Image.new("RGB", image.size, color))
    r, g, b = diff.split()
    return ImageChops.lighter(ImageChops.lighter(r, g), b).point([255] + [0] * 255).getbbox()


def track(window, case, output, header, cells, index, source, dest):
    cw, ch = cells
    x0, y0 = header[:2]
    roi = (x0 + 2 * cw, y0 + 3 * ch, x0 + 29 * cw, y0 + 11 * ch)
    crop = (max(0, x0 - cw), max(0, y0 - ch), x0 + 33 * cw, y0 + 13 * ch)
    def coords(cell):
        row, col = cell
        return (x0 + col * cw - roi[0], y0 + row * ch - roi[1])
    start, target = coords(source), coords(dest)
    still = window.capture().convert("RGB")
    if (b := exact_bounds(still.crop(roi), CURSOR)) is None or b[:2] != start:
        raise RuntimeError(f"Cursor did not start at {start}: {b}")
    before = still.crop(crop)
    raw, states = [], []
    t0 = time.perf_counter()
    (case / f"move-{index}").touch()
    # Do the expensive pixel analysis after sampling; PrintWindow itself can
    # use most of a refresh interval on CI software graphics.
    while time.perf_counter() - t0 < 0.35:
        frame = window.capture()
        raw.append((time.perf_counter(), frame))
    samples = []
    for now, frame in raw:
        rgb = frame.convert("RGB")
        region = rgb.crop(roi)
        main = exact_bounds(region, CURSOR)
        samples.append((now, rgb.crop(crop), None if main is None else main[:2], region))
    if not samples or samples[-1][2] != target:
        raise RuntimeError(f"Cursor did not settle at {target}")
    after = samples[-1][3]
    for now, _, point, region in samples:
        trail_pixels = None
        if point == target:
            r, g, b = ImageChops.difference(region, after).split()
            changed = ImageChops.lighter(ImageChops.lighter(r, g), b).histogram()
            trail_pixels = region.width * region.height - changed[0]
        states.append([round((now - t0) * 1000, 2), point, trail_pixels])
    if index < len(MOVES) - 2:
        intermediate = [point for _, point, _ in states if point is not None and
                        min(start[0], target[0]) < point[0] < max(start[0], target[0])
                        and min(start[1], target[1]) < point[1] < max(start[1], target[1])]
        passed = bool(intermediate)
    else:
        positions = [point for _, point, _ in states if point is not None and point != start]
        passed = bool(positions and positions[0] == target
                      and any(px for _, _, px in states) and states[-1][2] == 0)
    before.save(output / f"move-{index}-before.png")
    samples[-1][1].save(output / f"move-{index}-after.png")
    unique = [(0.0, before)]
    for t, frame, _, _ in samples:
        if ImageChops.difference(frame, unique[-1][1]).getbbox() is not None:
            unique.append((t - t0, frame))
    return before, unique, {"source": source, "target": dest, "pixel_source": start,
                            "pixel_target": target, "passed": passed, "samples": states}


def replay(output, scenes):
    def label(frame, name):
        zoom = 2
        frame = frame.resize(tuple(n * zoom for n in frame.size), Image.Resampling.NEAREST)
        panel = Image.new("RGB", (frame.width + 24, frame.height + 64), "#0e1726")
        panel.paste(frame, (12, 53))
        draw = ImageDraw.Draw(panel)
        try:
            h = ImageFont.truetype("C:/Windows/Fonts/consolab.ttf", 19)
            mono = ImageFont.truetype("C:/Windows/Fonts/consola.ttf", 13)
        except OSError:
            h = mono = ImageFont.load_default()
        draw.text((12, 7), name, font=h, fill="#f5f7ff")
        draw.text((12, 32), CAPTION, font=mono, fill="#9db2cd")
        return panel
    frames, durations = [], []
    for label_text, (_, images, _) in zip(LABELS, scenes):
        for index, (t, frame) in enumerate(images):
            if index == 0:
                dt = 450
            elif index == len(images) - 1:
                dt = 650
            else:
                dt = round((images[index+1][0]-t)*5000/10)*10
                dt = max(10, min(180, dt))
            frames.append(label(frame, label_text))
            durations.append(dt)
    frames[0].save(output / "laztty-cursor-motion.gif", save_all=True,
                   append_images=frames[1:], duration=durations, loop=0, optimize=True)
    return len(frames), sum(durations)


def run(binary, case, output):
    launch = ", ".join(json.dumps(x) for x in [sys.executable, str(Path(__file__).resolve()), "--child", str(case)])
    (case / "laztty.lua").write_text(f"""local laztty = require 'laztty'
local config = laztty.config_builder()
config.default_prog = {{{launch}}}
config.font = laztty.font('Consolas')
config.font_size = 16
config.window_background_opacity = 1
config.default_cursor_style = 'SteadyBlock'
config.cursor_jump_trail = true
config.colors = {{background='#17283f',foreground='#efefef',cursor_bg='#fd3fa9',
    cursor_border='#fd3fa9'}}
return config
""", encoding="utf-8")
    check(set_thread_dpi(ct.c_void_p(-4)))
    initial_desktop = input_desktop_name()
    build = hashlib.sha256(binary.read_bytes()).hexdigest()
    with session_server(binary, case, output, build, "cursor-demo") as (_, desktop):
        return capture(binary, case, output, initial_desktop, desktop)


def capture(binary, case, output, initial_desktop, desktop):
    window = PrivateWindow(binary, case, output / "process.log", None, desktop_name=desktop)
    try:
        ruler = window.until(lambda: exact_bounds(window.capture().convert("RGB"), RULER), "ConPTY color ruler")
        # Stimulate the existing app focus handlers on this owned private-desktop
        # window only. The fixture writes CUP to ConPTY; no OS keyboard or mouse
        # focus is needed, and the input desktop remains untouched.
        window.message(0x0086, 1)
        window.message(0x0007)
        cw, ch = (ruler[2] - ruler[0]) // 2, ruler[3] - ruler[1]
        # Resizing can change frame placement; reacquire the ruler and caret.
        window.resize_client(42 * cw, 15 * ch)
        def stable():
            frame = window.capture().convert("RGB")
            rule, caret = exact_bounds(frame, RULER), exact_bounds(frame, CURSOR)
            if rule and caret and caret[:2] == (rule[0] + START[1] * cw, rule[1] + START[0] * ch):
                return rule
        ruler = window.until(stable, "steady cursor aligned to ruler")
        scenes, previous = [], START
        for i, target in enumerate(MOVES):
            scenes.append(track(window, case, output, ruler, (cw, ch), i, previous, target))
            previous = target
        short_attempts = scenes[:-2]
        chosen = next((scene for scene in short_attempts[::2] if scene[2]["passed"]),
                      next((scene for scene in short_attempts if scene[2]["passed"]), short_attempts[0]))
        chosen_scenes = [chosen] + scenes[-2:]
        metadata = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                    "cell_px": [cw, ch], "scenes": [scene[2] for scene in chosen_scenes],
                    "short_attempts": [scene[2]["passed"] for scene in short_attempts]}
        count, total = replay(output, chosen_scenes)
        metadata.update(gif_frames=count, gif_duration_ms=total)
        (output / "capture.json").write_text(json.dumps(metadata, indent=2), encoding="utf-8")
        return metadata
    finally:
        # Keep the fixture alive while the managed session helper checks the
        # live session and issues its standard terminal Close.
        code = window.close()
        print("GUI close status:", code, flush=True)
        if code != 0:
            raise RuntimeError(f"Cursor demo GUI close returned {code}")
        if input_desktop_name() != initial_desktop:
            raise RuntimeError("The input desktop unexpectedly changed")


def main():
    if sys.argv[1] == "--child":
        child(Path(sys.argv[2]))
        return 0
    binary, output = (Path(x).resolve() for x in sys.argv[1:])
    output.mkdir(exist_ok=False, parents=True)
    with TemporaryDirectory(prefix="laztty-gif-") as d, enable_client_area_animations():
        try:
            meta = run(binary, Path(d), output)
        except Exception:
            for source in (Path(d) / "child-error.txt", output / "process.log", output / "cursor-demo-server.log"):
                if source.is_file():
                    print(source.name, source.read_text(encoding="utf-8", errors="replace")[-4000:], flush=True)
            raise
    (output / "capture.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
    print(json.dumps(meta, indent=2))
    return 0 if all(row["passed"] for row in meta["scenes"]) else 1


if __name__ == "__main__":
    sys.exit(main())
