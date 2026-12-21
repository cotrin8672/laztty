# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Record the same sequence in two private Windows desktops and render it in real time."""

import argparse
from bisect import bisect_right
import ctypes as ct
from functools import lru_cache
import json
import hashlib
from pathlib import Path
import math
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time

import psutil
from PIL import Image, ImageDraw, ImageFont

from check_distribution_desktop import RUNTIME, bounds, fixture, loaded_runtime, sha256
from distribution_desktop.window import (
    PrivateWindow, WM_MOUSEMOVE, WM_MOUSEWHEEL, check, client_to_screen, input_desktop_name,
    pack_point, post, set_thread_dpi, wt,
)


COLS, ROWS = 66, 18
DURATION_MS = 12700
LEFT, RIGHT = (75, 218, 178), (255, 193, 98)
STAGES = [
    (0, "ゆっくり読み進める", "左ペインで1目盛りずつ、間を空けて上へ"),
    (2670, "連続して回して止める", "左ペインで上へ6目盛り。最後の入力後の動きを比較"),
    (4010, "下へ戻す", "左ペインで下へ3目盛り"),
    (5360, "動いている途中で逆回転", "上へ3目盛りを続けて送り、すぐ下へ1目盛り"),
    (6550, "短い間隔で往復する", "左ペインで上・下を交互に4往復"),
    (7820, "細かく位置を合わせる", "1/6目盛りの入力を6回。少し下へ戻す"),
    (9190, "ポインターを隣へ移す", "右ペインの履歴だけを上へ回し、1目盛り戻す"),
    (10920, "元のペインに戻る", "左ペインで下へ3目盛り、間を空けてもう1目盛り"),
]
EVENTS = (
    [(t, 0, 120) for t in (650, 1290, 1930)]
    + [(2850 + i * 24, 0, 120) for i in range(6)]
    + [(4220 + i * 45, 0, -120) for i in range(3)]
    + [(5550 + i * 15, 0, d) for i, d in enumerate((120, 120, 120, -120))]
    + [(6730 + i * 64, 0, 120 if i % 2 == 0 else -120) for i in range(8)]
    + [(8010 + i * 38, 0, 20) for i in range(6)] + [(8590 + i * 45, 0, -20) for i in range(3)]
    + [(9250, 1, 0)] + [(9600 + i * 38, 1, 120) for i in range(4)] + [(10370, 1, -120)]
    + [(10980, 0, 0)] + [(11200 + i * 25, 0, -120) for i in range(3)] + [(11990, 0, -120)]
)


def child(case):
    terminal = fixture.Console()
    try:
        (case / "left-claimed").touch(exist_ok=False)
        pane = 0
    except FileExistsError:
        pane = 1
    color = (LEFT, RIGHT)[pane]
    terminal.send("\x1b[?25l\x1b[2J" + fixture.mark(0, 0, color, 3))
    names = (("input::keyboard", "render::cursor", "pty::resize", "session::layout",
              "font::fallback", "history::search", "image::clip", "view::focus"),
             ("core/history.rs", "host/panes.rs", "render/grid.rs", "host/pointer.rs",
              "ui/status.rs", "core/terminal.rs", "render/text.rs", "host/webview.rs"))[pane]
    deadline = time.monotonic() + 30
    while not (case / "write-logs").exists():
        if time.monotonic() > deadline:
            raise TimeoutError("The driver did not finish splitting the terminals")
        time.sleep(0.01)
    ansi = ";".join(map(str, color))
    lines = []
    for n in range(1, 181):
        label = names[(n - 1) % len(names)]
        if n % 8 == 1:
            title = "TEST RUN" if pane == 0 else "BUILD"
            bg = "45;70;94" if n == 169 else "36;52;69"
            line = f"\x1b[48;2;{bg}m\x1b[38;2;{ansi}m {n:03d}   {title:<10} #{(n - 1)//8 + 1:02d}   \x1b[0m"
        else:
            verb = "ok" if pane == 0 else "cc"
            line = f"\x1b[38;2;141;159;182m {n:03d}   \x1b[38;2;{ansi}m{verb}  \x1b[0m{label}"
        lines.append(line)
    terminal.send("\x1b[2J\x1b[H" + "\r\n".join(lines) + "\r\n" + fixture.mark(17, 0, color, 3))
    time.sleep(90)


def record(args):
    output, binary = args.output.resolve(), args.exe.resolve()
    output.mkdir(parents=True, exist_ok=False)
    check(set_thread_dpi(ct.c_void_p(-4)))
    desktop = input_desktop_name()
    binaries = {n: {"path": str(binary.parent / n), "sha256": sha256(binary.parent / n)} for n in RUNTIME}
    with TemporaryDirectory(prefix="laztty-wheel-show-") as directory:
        case = Path(directory)
        child_cmd = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in [sys.executable, str(Path(__file__).resolve()), "--child", str(case)])
        (case / "laztty.lua").write_text(f"""local laztty = require 'laztty'
local config = laztty.config_builder()
config.default_prog = {{{child_cmd}}}
config.font = laztty.font('Consolas')
config.font_size = 12
config.start_maximized = false
config.win32_system_backdrop = 'Disable'
config.window_background_opacity = 1
config.colors = {{background='#102033', foreground='#e6ecf4'}}
laztty.keymap.set('n', '<F9>', laztty.action.split_pane({{direction='Right'}}))
return config
""", encoding="utf-8")
        window = PrivateWindow(binary, case, output / "process.log", 0)
        try:
            window.focus_terminal()
            ruler = window.until(lambda: bounds(window.capture(), LEFT), "left pane ruler")
            cw, ch = (ruler[2] - ruler[0]) // 3, ruler[3] - ruler[1]
            window.resize_client(COLS * cw, ROWS * ch)
            window.key(0x78)
            split_x = (COLS // 2) * cw
            window.until(lambda: bounds(window.capture(), RIGHT) == (split_x, 0, split_x + 3 * cw, ch),
                         "settled right pane")
            (case / "write-logs").touch()
            window.until(lambda: bounds(window.capture(), RIGHT) is not None
                         and window.capture().getpixel((split_x + cw, (ROWS - 1) * ch + 1)) == RIGHT,
                         "numbered scrollback in both panes")
            points = [(14 * cw, 8 * ch), (split_x + 14 * cw, 8 * ch)]
            window.click(points[0])
            # Row 169 has a unique background. Wait for its independently
            # known final pixel position in each pane before scrolling the next.
            regions = [(0, 0, split_x - cw, ch * ROWS), (split_x, 0, COLS * cw, ch * ROWS)]

            def live_markers():
                image = window.capture()
                colors = []
                for region in regions:
                    pane = image.crop(region)
                    color = pane.getpixel((cw // 2, 5 * ch + ch // 2))
                    box = bounds(pane, color)
                    if not box or box[1::2] != (5 * ch, 6 * ch):
                        return None
                    colors.append(color)
                return colors

            colors = window.until(live_markers, "both sessions' live row 169")
            for i, point in enumerate(points):
                window.wheel(point, 120 * 4)
                def positioned():
                    box = bounds(window.capture().crop(regions[i]), colors[i])
                    return box and box[1::2] == (17 * ch, 18 * ch)
                window.until(positioned, f"12-row offset in pane {i+1}")
            window.message(WM_MOUSEMOVE, 0, pack_point(*points[0]))
            info = {"hwnd": window.hwnd, "cell": [cw, ch], "points": points, "size": window.size(),
                    "binaries": binaries, "runtime": loaded_runtime(window.pid, binaries)}
            capture_show(window, output, info)
        finally:
            children = psutil.Process(window.pid).children(recursive=True)
            window.close()
            psutil.wait_procs(children, timeout=5)
    if input_desktop_name() != desktop:
        raise RuntimeError("The input desktop changed during the recording")


def capture_show(window, output, info):
    screen_points = []
    for point in info["points"]:
        pt = wt.POINT(*point)
        check(client_to_screen(window.hwnd, ct.byref(pt)))
        screen_points.append(pack_point(pt.x, pt.y))
    stamps, errors = [], []
    start = time.perf_counter() + 0.08

    def drive():
        try:
            for ms, pane, delta in EVENTS:
                due = start + ms / 1000
                while (wait := due - time.perf_counter()) > 0:
                    time.sleep(min(wait, 0.003))
                window.require_owner()
                point = info["points"][pane]
                check(post(window.hwnd, WM_MOUSEMOVE, 0, pack_point(*point)))
                if delta:
                    check(post(window.hwnd, WM_MOUSEWHEEL, (delta & 0xffff) << 16, screen_points[pane]))
                stamps.append(round((time.perf_counter() - start) * 1000, 2))
        except Exception as exc:
            errors.append(exc)

    thread = threading.Thread(target=drive)
    thread.start()
    samples, frames = [], []
    previous = None
    try:
        while time.perf_counter() < start + DURATION_MS / 1000:
            image = window.capture()
            ms = round((time.perf_counter() - start) * 1000, 2)
            pixels = image.tobytes()
            if pixels != previous:
                frames.append(image)
                previous = pixels
            samples.append([ms, len(frames) - 1])
    finally:
        thread.join()
    if errors:
        raise errors[0]
    for idx, image in enumerate(frames):
        image.save(output / f"{idx:03}.png")
    if samples[-1][1] != next(idx for ms, idx in samples if ms >= DURATION_MS - 250):
        raise RuntimeError("The final display did not settle")
    info.update(events=EVENTS, posted_ms=stamps, samples=samples, unique_frames=len(frames),
                initial_image_sha256=hashlib.sha256(frames[0].tobytes()).hexdigest(),
                preroll_rows=[12, 12], final_stable_ms=round(samples[-1][0] - next(
                    ms for ms, idx in samples if idx == samples[-1][1]), 2))
    (output / "recording.json").write_text(json.dumps(info), encoding="utf-8")


def render(args):
    folders = [args.old.resolve(), args.new.resolve()]
    reports = [json.loads((f / "recording.json").read_text()) for f in folders]
    assert reports[0]["events"] == reports[1]["events"] and reports[0]["size"] == reports[1]["size"]
    if args.compare_renderers:
        # Glyph rasterization differs between renderers. The empty first cell
        # of each pane records the background of every row, including row 169.
        if reports[0]["cell"] != reports[1]["cell"] or any(r["preroll_rows"] != [12, 12] for r in reports):
            raise ValueError("Cell size or initial scroll offsets differ")
        cw, ch = reports[0]["cell"]
        columns = [cw // 2, (COLS // 2) * cw + cw // 2]
        markers = []
        for folder in folders:
            with Image.open(folder / "000.png") as frame:
                markers.append([[frame.getpixel((x, y)) for y in range(ROWS * ch)] for x in columns])
        if markers[0] != markers[1] or any(len(set(column)) < 3 for column in markers[0]):
            raise ValueError("Initial numbered history rows differ")
    elif reports[0]["initial_image_sha256"] != reports[1]["initial_image_sha256"]:
        raise ValueError("The two clips start on different visible terminal content")
    width, height = reports[0]["size"]
    wide, tall = 2 * width + 10, height + 126
    bold, text = ImageFont.truetype("YuGothB.ttc", 21), ImageFont.truetype("meiryo.ttc", 16)
    mono = ImageFont.truetype("consola.ttf", 16)
    timeline = [[s[0] for s in r["samples"]] for r in reports]
    # Preserve every observed change from either recording. A 60 fps re-sample
    # can drop a changed capture when two completions straddle a nominal tick.
    timestamps = {0, DURATION_MS, *range(0, DURATION_MS, 100), *(s[0] for s in STAGES)}
    for r in reports:
        previous = None
        for ms, idx in r["samples"]:
            if idx != previous and 0 < ms < DURATION_MS:
                timestamps.add(math.ceil(ms))
            previous = idx
        for post_ms in r["posted_ms"]:
            timestamps.update([math.ceil(post_ms), math.ceil(post_ms + 180)])
    ticks = sorted(timestamps)

    @lru_cache(maxsize=8)
    def shot(side, idx):
        with Image.open(folders[side] / f"{idx:03}.png") as frame:
            return frame.convert("RGB")

    output = args.mp4.resolve()
    with TemporaryDirectory(prefix="laztty-vfr-") as directory:
        case = Path(directory)
        concat = ["ffconcat version 1.0"]
        for index, ms in enumerate(ticks):
            stage = next(s for s in reversed(STAGES) if s[0] <= ms)
            canvas = Image.new("RGB", (wide, tall), "#121c2a")
            draw = ImageDraw.Draw(canvas)
            draw.text((12, 3), stage[1], font=bold, fill="#f1f5fa")
            draw.text((12, 32), stage[2], font=text, fill="#c4d0e2")
            for side, r in enumerate(reports):
                idx = r["samples"][max(0, bisect_right(timeline[side], ms) - 1)][1]
                dx = side * (width + 10)
                draw.text((dx + 12, 60), (args.left_label, args.right_label)[side], font=bold,
                          fill=("#c9d2de", "#82e4c1")[side])
                canvas.paste(shot(side, idx), (dx, 88))
                current = bisect_right(r["posted_ms"], ms) - 1
                pane = EVENTS[current][1] if current >= 0 else 0
                x, y = r["points"][pane]
                x, y = dx + x, 88 + y
                draw.polygon([(x, y), (x+4, y+18), (x+8, y+12), (x+15, y+12)],
                             fill="#f8fafc", outline="#1c2736", width=2)
                if current >= 0 and ms-r["posted_ms"][current] < 180 and EVENTS[current][2]:
                    delta = EVENTS[current][2]
                    draw.rounded_rectangle((x+16, y+12, x+76, y+36), radius=3, fill="#24384b")
                    draw.text((x+21, y+16), f"{delta:+d}", font=mono, fill="#eff6fa")
            draw.text((12, height+94), f"{ms/1000:4.1f} s   /   12.7 s", font=mono, fill="#b5c5d9")
            draw.text((220, height+92), "実時間・専用ウィンドウ録画　｜　ポインター印は実際の入力座標", font=text, fill="#b5c5d9")
            draw.rectangle((0, tall-4, int(wide*ms/DURATION_MS), tall), fill="#72d8b4")
            name = f"{index:04}.png"
            canvas.save(case / name, compress_level=1)
            concat.extend([f"file '{name}'", "option framerate 1000"])
            if index + 1 < len(ticks):
                concat.append(f"duration {(ticks[index + 1] - ms) / 1000:.3f}")
        (case / "frames.ffconcat").write_text("\n".join(concat) + "\n", encoding="ascii")
        subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-safe", "0", "-f", "concat",
                        "-i", "frames.ffconcat", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "fast",
                        "-crf", "17", "-pix_fmt", "yuv420p", "-enc_time_base", "1:1000", "-video_track_timescale",
                        "1000", "-movflags", "+faststart", str(output)], cwd=case, check=True)
    frames = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_frames",
                                      "-show_entries", "frame=best_effort_timestamp_time", "-of", "json", str(output)])
    encoded = [round(float(f["best_effort_timestamp_time"]) * 1000) for f in json.loads(frames)["frames"]]
    if encoded != ticks:
        raise RuntimeError("The encoded MP4 presentation timestamps differ from the capture timeline")
    output.with_suffix(".json").write_text(json.dumps({
        "source": [r["binaries"]["laztty.exe"]["sha256"] for r in reports],
        "recordings": [str(folder / "recording.json") for folder in folders],
        "initial_image_sha256": reports[0]["initial_image_sha256"],
        "capture": "PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT); capture completion, not GPU present time",
        "encoding": "VFR; all distinct captured images represented at their completion times rounded up to 1 ms",
        "timestamps_ms": encoded,
    }, indent=2), encoding="utf-8")
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", str(output),
                    "-filter_complex", "fps=25,split[a][b];[a]palettegen[p];[b][p]paletteuse=dither=none",
                    "-loop", "0", str(output.with_suffix(".gif"))], check=True)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--child":
        child(Path(sys.argv[2]))
        return
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    rec = sub.add_parser("capture")
    rec.add_argument("exe", type=Path)
    rec.add_argument("output", type=Path)
    compare = sub.add_parser("render")
    compare.add_argument("old", type=Path)
    compare.add_argument("new", type=Path)
    compare.add_argument("mp4", type=Path)
    compare.add_argument("--left-label", default="変更前")
    compare.add_argument("--right-label", default="変更後")
    compare.add_argument("--compare-renderers", action="store_true",
                         help="compare initial history markers across different glyph rasterizers")
    args = parser.parse_args()
    if args.action == "capture":
        record(args)
    else:
        render(args)


if __name__ == "__main__":
    main()
