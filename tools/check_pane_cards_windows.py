# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Verify and record Acrylic pane cards in a native window on a private desktop."""

import argparse
from bisect import bisect_right
import ctypes as ct
from ctypes import wintypes as wt
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time

import psutil
from PIL import Image, ImageDraw, ImageFont

from check_distribution_desktop import RUNTIME, bounds, loaded_runtime, sha256
from distribution_desktop import fixture
from distribution_desktop.window import (
    GuiThreadInfo, PrivateWindow, api, attach_thread, check, current_thread, gui_info,
    input_desktop_name, map_key, peek, post, set_focus, set_thread_desktop, set_thread_dpi, user32,
)


COLS, ROWS = 100, 30
MARKERS = ((25, 214, 181), (247, 178, 72), (144, 129, 252))
COMMANDS = ("git status --short", "cargo check --quiet", "cargo test --lib")
CONTENTS = (
    (" M src/window.rs", " M src/terminal.rs", "?? tests/panes.rs", "", "> git branch --show-current", "dev"),
    ("", "> rustc --version", "rustc 1.100.1", "", "> cargo --version", "cargo 1.100.1"),
    ("running 3 tests", "test pane_layout ... ok", "test scroll ... ok", "test glyphs ... ok", "", "3 passed"),
)
PHASES = ("launch", "left-split", "nested-down", "focus-right", "focus-upper", "focus-out")
TITLES = ("通常起動", "左へ分割", "左ペインを上下に分割", "右ペインへフォーカス移動",
          "左上ペインへフォーカス移動", "ウィンドウのフォーカス解除")
KEYS = ("", "F9", "F10", "Click", "Click", "")
DEFAULT_GLOW = "#8edbb4"
visible = api(user32, "IsWindowVisible", wt.BOOL, wt.HWND)
get_dwm_attribute = api(ct.WinDLL("dwmapi"), "DwmGetWindowAttribute", ct.c_long,
                        wt.HWND, wt.DWORD, ct.c_void_p, wt.DWORD)


def child(case):
    for pane in range(len(MARKERS)):
        try:
            (case / f"pty-{pane}").touch(exist_ok=False)
            break
        except FileExistsError:
            continue
    else:
        raise RuntimeError("Unexpected fourth terminal")
    console = fixture.Console()
    red, green, blue = MARKERS[pane]
    text = "\x1b[?25l\x1b[2J" + fixture.cup(1, 0)
    text += f"\x1b[48;2;{red};{green};{blue}m\x1b[38;2;22;24;26m >\x1b[0m {COMMANDS[pane]}"
    for row, line in enumerate(CONTENTS[pane], 3):
        text += fixture.cup(row, 1) + line
    console.send(text)
    previous = None
    end = time.monotonic() + 90
    while time.monotonic() < end:
        size = tuple(os.get_terminal_size())
        if previous != size:
            with (case / f"pty-{pane}").open("a", encoding="ascii") as stream:
                stream.write(json.dumps(size) + "\n")
            previous = size
        time.sleep(0.02)


def inactive(color):
    linear = [((v / 255 + 0.055) / 1.055) ** 2.4 if v > 10 else v / (255 * 12.92) for v in color]
    dimmed = [0.8 * (0.1 * max(linear) + 0.9 * v) for v in linear]
    return tuple(round(255 * (1.055 * v ** (1 / 2.4) - 0.055 if v > 0.0031308 else 12.92 * v))
                 for v in dimmed)


def marker(frame, pane):
    rgb = MARKERS[pane]
    return bounds(frame, rgb) or bounds(frame, inactive(rgb))


def configure(case, focus_color, *, key_bindings=''):
    defaults_path = Path(__file__).resolve().parents[1] / "crates/laztty/src/config/defaults.json"
    defaults = json.loads(defaults_path.read_text(encoding="utf-8"))
    profile = {name: defaults[name] for name in ("font", "font_size", "window_background_opacity")}
    profile.update(foreground=defaults["colors"]["foreground"], background=defaults["colors"]["background"])
    command = [sys.executable, str(Path(__file__).resolve()), "--child", str(case)]
    arguments = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in command)
    glow = f", pane_focus_glow={json.dumps(focus_color)}" if focus_color else ""
    (case / "laztty.lua").write_text(f"""local laztty = require 'laztty'
local config = laztty.config_builder()
config.default_prog = {{{arguments}}}
config.win32_system_backdrop = 'Acrylic'
config.font = laztty.font({json.dumps(profile['font'])})
config.font_size = {profile['font_size']}
config.window_background_opacity = {profile['window_background_opacity']}
config.colors = {{foreground={json.dumps(profile['foreground'])}, background={json.dumps(profile['background'])}{glow}}}
laztty.keymap.set('n', '<F9>', laztty.action.split_pane({{direction='Left'}}))
laztty.keymap.set('n', '<F10>', laztty.action.split_pane({{direction='Down'}}))
{key_bindings}
return config
""", encoding="utf-8")
    return profile


def post_key(window, vk):
    window.require_owner()
    scan = check(map_key(vk, 0))
    check(post(window.hwnd, 0x0100, vk, 1 | (scan << 16)))
    check(post(window.hwnd, 0x0101, vk, 1 | (scan << 16) | (3 << 30)))


def capture(window, length, action=None):
    start = time.perf_counter()
    if action:
        action()
    frames = []
    while True:
        frame = window.capture()
        elapsed = time.perf_counter() - start
        if not frames or frame.tobytes() != frames[-1][1].tobytes():
            frames.append((round(elapsed * 1000), frame))
        if elapsed >= length:
            return frames


def release_focus(window):
    window.require_owner()
    errors = []

    def unfocus():
        try:
            check(set_thread_desktop(window.desktop))
            peek(ct.byref(wt.MSG()), None, 0, 0, 0)
            caller = current_thread()
            check(attach_thread(caller, window.thread_id, True))
            try:
                set_focus(None)
            finally:
                check(attach_thread(caller, window.thread_id, False))
            actual = GuiThreadInfo(ct.sizeof(GuiThreadInfo))
            check(gui_info(window.thread_id, ct.byref(actual)))
            if actual.focus == window.hwnd:
                raise RuntimeError("Focus stayed in the private Laztty window")
        except Exception as error:
            errors.append(error)

    thread = threading.Thread(target=unfocus, daemon=True)
    thread.start()
    thread.join(3)
    if thread.is_alive():
        raise RuntimeError("Timed out releasing focus on the private desktop")
    if errors:
        raise errors[0]


def select_pane(window, pane, image, cell):
    x, y, _, _ = marker(image, pane)
    cw, ch = cell
    window.click((x + 6 * cw, y + 3 * ch))


def active_markers(frame):
    return [pane for pane, color in enumerate(MARKERS) if bounds(frame, color)]


def collect(binary, case, output, report, focus_color):
    report["terminal_profile"] = configure(case, focus_color)
    check(set_thread_dpi(ct.c_void_p(-4)))
    before = input_desktop_name()
    report["binaries"] = {name: {"path": str(binary.parent / name), "sha256": sha256(binary.parent / name)}
                          for name in RUNTIME}
    enabled = ct.c_int()
    check(ct.windll.user32.SystemParametersInfoW(0x1042, 0, ct.byref(enabled), 0))
    report["system_client_area_animation"] = bool(enabled.value)
    if not enabled.value:
        raise RuntimeError("Windows animation effects are disabled")
    start = time.perf_counter()
    window = PrivateWindow(binary, case, output / "process.log", 0)
    try:
        report.update(hwnd=window.hwnd, dpi=window.dpi(), private_desktop=window.desktop_name)
        raw_launch = []

        def first_terminal():
            if not visible(window.hwnd):
                return None
            frame = window.capture()
            raw_launch.append((round((time.perf_counter() - start) * 1000), frame))
            return frame if marker(frame, 0) else None

        window.until(first_terminal, "first Acrylic terminal frame")
        window.focus_terminal()
        window.message(0x0086, 1)  # WM_NCACTIVATE for the owned private window.
        window.message(0x0007)  # WM_SETFOCUS
        backdrop = ct.c_int()
        result = get_dwm_attribute(window.hwnd, 38, ct.byref(backdrop), ct.sizeof(backdrop))
        if result != 0 or backdrop.value != 3:  # DWMSBT_TRANSIENTWINDOW
            raise RuntimeError(f"Acrylic DWM attribute reports {backdrop.value}, HRESULT {result:#x}")
        report.update(client_px=list(window.size()), runtime=loaded_runtime(window.pid, report["binaries"]),
                      dwm_backdrop=backdrop.value, first_content_ms=raw_launch[-1][0])
        first = capture(window, 0.25)[-1][1]
        box = marker(first, 0)
        cw, ch = (box[2] - box[0]) // 2, box[3] - box[1]
        report["cell_px"] = [cw, ch]
        first_left = capture(window, 0.8, lambda: post_key(window, 0x78))  # F9
        left = window.until(lambda: settled(window, 1), "settled left pane")
        origin = marker(left, 1)
        window.click((origin[0] + 6 * cw, origin[1] + 3 * ch))
        first_down = capture(window, 0.8, lambda: post_key(window, 0x79))  # F10
        nested = window.until(lambda: settled(window, 2), "settled lower pane")

        def sizes():
            if not all((case / f"pty-{pane}").is_file() for pane in range(3)):
                return None
            grids = [[json.loads(row) for row in (case / f"pty-{pane}").read_text().splitlines()]
                     for pane in range(3)]
            return grids if all(grids) and [history[-1] for history in grids] == final_grids() else None

        report["pty_grids"] = window.until(sizes, "all ConPTY grid histories")
        first_visible = raw_launch[0][0]
        launch_frames = [(ms - first_visible, frame) for ms, frame in raw_launch]
        launch_frames.append((launch_frames[-1][0] + 1, first))
        frames, stable = [launch_frames, first_left, first_down], [first, left, nested]
        if not report["expect_rim"]:
            for pane in (0, 1):
                frames.append(capture(window, 0.45, lambda: select_pane(window, pane, nested, (cw, ch))))

                def newly_focused():
                    image = window.capture()
                    return image if active_markers(image) == [pane] else None

                stable.append(window.until(newly_focused, f"effective pane focus {pane}"))
            frames.append(capture(window, 0.45, lambda: release_focus(window)))
            stable.append(window.capture())
        return frames, stable
    finally:
        children = psutil.Process(window.pid).children(recursive=True) if psutil.pid_exists(window.pid) else []
        window.close()
        psutil.wait_procs(children, timeout=5)
        if input_desktop_name() != before:
            raise RuntimeError("The input desktop changed during the capture")


def settled(window, pane):
    frame = window.capture()
    return frame if all(marker(frame, i) for i in range(pane + 1)) else None


def final_grids():
    left, upper = (COLS - 1) // 2, (ROWS - 1) // 2
    return [[COLS - 1 - left, ROWS], [left, upper], [left, ROWS - 1 - upper]]


def spans(length, painted):
    edges = [i for i in range(length + 1)
             if (i < length and painted(i)) != (i > 0 and painted(i - 1))]
    return [(a, b) for a, b in zip(edges[::2], edges[1::2]) if b - a >= 3]


def scan(frame, fixed, axis, gap, contrast=5):
    def has_plate(i):
        color = frame.getpixel((i, fixed) if axis == 0 else (fixed, i))
        return max(abs(a - b) for a, b in zip(color, gap)) >= contrast

    return spans(frame.size[axis], has_plate)


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def validate(frames, stable, report, output):
    first, left, nested = stable[:3]
    cw, ch = report["cell_px"]
    dpi = report["dpi"]
    inset = (14 * dpi + 48) // 96
    initial = marker(first, 0)
    left_origin = marker(left, 1)
    top_origin = marker(nested, 1)
    bottom_origin = marker(nested, 2)
    right_origin = marker(left, 0)
    x, y = initial[0], initial[1] - ch
    left_cols, upper_rows = (COLS - 1) // 2, (ROWS - 1) // 2
    require(abs(x - inset) <= 1 and abs(y - inset) <= 1,
            f"Expected {inset} px outer content inset; got {(x, y)}")
    require(left_origin == top_origin == initial and marker(nested, 0) == right_origin,
            "Nesting moved an existing pane's content")
    right_x = x + (left_cols + 1) * cw
    bottom_y = y + (upper_rows + 2) * ch
    require(right_origin[:2] == (right_x, initial[1]) and bottom_origin[:2] == (x, bottom_y),
            f"PTY markers disagree with the settled grid: right {right_origin}, lower {bottom_origin}")

    blank_row = y + (ROWS - 2) * ch
    blank_left = x + (left_cols * cw * 3) // 5
    blank_right = right_x + (COLS - left_cols - 3) * cw
    all_plates = []
    revised = not (report["expect_rim"] or report["uniform_glow"])
    for phase, image in enumerate(stable[:3]):
        gap = image.getpixel((0, 0))
        horizontal = scan(image, blank_row, 0, gap)
        cols = [blank_left] if phase == 0 else [blank_left, blank_right]
        vertical = [scan(image, col, 1, gap) for col in cols]
        require(len(horizontal) == len(cols) and [len(spans) for spans in vertical] ==
                ([2, 1] if phase == 2 else [1] * len(cols)),
                f"Card or gutter missing in {PHASES[phase]}: x={horizontal}, y={vertical}, backdrop={gap}")
        rects = [(a, t, b, d) for (a, b), column in zip(horizontal, vertical) for t, d in column]
        radius = max(3, ((10 if revised else 8) * dpi + 48) // 96)
        for l, t, r, b in rects:
            for a, c, sx, sy in ((l, t, 1, 1), (r - 1, t, -1, 1),
                                 (l, b - 1, 1, -1), (r - 1, b - 1, -1, -1)):
                def plate(dx, dy):
                    px = image.getpixel((a + sx * dx, c + sy * dy))
                    return max(abs(v - g) for v, g in zip(px, gap)) >= 5

                require(not plate(0, 0) and plate(radius, radius),
                        f"Square or missing corner in {PHASES[phase]} at {(a, c)}")
        all_plates.append({"backdrop": gap, "cards_px": rects,
                           "face_rgb": [image.getpixel(((l + r) // 2, b - 2 * ch)) for l, _, r, b in rects],
                           "gap_x_px": None if phase == 0 else horizontal[1][0] - horizontal[0][1],
                           "gap_y_px": vertical[0][1][0] - vertical[0][0][1] if phase == 2 else None})
    report["settled"] = all_plates
    exterior = (8 * dpi + 48) // 96
    if revised:
        within = (exterior, exterior, first.width - exterior, first.height - exterior)
        for phase in all_plates:
            l, t, r, b = zip(*phase["cards_px"])
            actual = (min(l), min(t), max(r), max(b))
            require(actual == within, f"Expected {exterior} px exterior clearance: {actual}")
    gap_size = (6 * dpi + 48) // 96
    for phase in all_plates[1:]:
        require(phase["gap_x_px"] == gap_size, f"Expected a {gap_size} px horizontal gutter: {phase}")
    require(all_plates[2]["gap_y_px"] == gap_size,
            f"Expected a {gap_size} px vertical gutter: {all_plates[2]}")

    initial_glyph = glyph(first, initial, cw, ch)
    require(initial_glyph is not None, "The original command has no visible ink")
    left_motion, nested_motion = [], []
    left_height, lower_width = [], []
    final_left = all_plates[1]["cards_px"][0]
    final_lower = all_plates[2]["cards_px"][1]
    for ms, image in frames[1]:
        original = marker(image, 0)
        require(original is not None and original[1:] == (initial[1], original[0] + 2 * cw, initial[3])
                and glyph(image, original, cw, ch) == initial_glyph,
                f"Original text and cell marker disagree in left split at {ms} ms")
        if not x < original[0] < right_x:
            continue
        gutter = image.getpixel((0, 0))
        cross = scan(image, y + ROWS * ch // 2, 0, gutter)
        if len(cross) == 2:
            require(0 < cross[1][0] - cross[0][1] <= cw and 0 <= original[0] - cross[1][0] <= inset,
                    f"Original content disagrees with moving card and gutter at {ms} ms")
            vertical = scan(image, sum(cross[0]) // 2, 1, gutter)
            if len(vertical) == 1:
                top, bottom = vertical[0]
                if final_left[1] < top < bottom < final_left[3]:
                    left_height.append((ms, bottom - top))
            left_motion.append((ms, original[0]))
    sibling = (right_x, y, first.width - inset, first.height - inset)
    baseline_right = left.crop(sibling).tobytes()
    require(nested.crop(sibling).tobytes() == baseline_right, "Nested split changed the settled sibling pixels")
    final_gap_y = final_lower[1]
    for ms, image in frames[2]:
        require(image.crop(sibling).tobytes() == baseline_right,
                f"Nested split changed the sibling pixels at {ms} ms")
        require(marker(image, 1) == left_origin, f"Nested split moved upper-left content at {ms} ms")
        gutter = image.getpixel((0, 0))
        column = scan(image, blank_left, 1, gutter)
        if len(column) != 2 or column[1][0] <= final_gap_y:
            continue
        lower = marker(image, 2)
        if lower:
            require(abs((lower[1] - bottom_y) - (column[1][0] - final_gap_y)) <= 2,
                    f"Nested content disagrees with moving card at {ms} ms")
        cross = scan(image, sum(column[1]) // 2, 0, gutter)
        if len(cross) == 2 and final_lower[0] < cross[0][0] < cross[0][1] < final_lower[2]:
            lower_width.append((ms, cross[0][1] - cross[0][0]))
        nested_motion.append((ms, column[1][0]))
    require(left_height and lower_width, "Opening cards did not grow on both axes")
    halfway = ((x + right_x) / 2, (final_left[3] + final_gap_y) / 2)
    for phase, motion, samples, center in zip(PHASES[1:3], (left_motion, nested_motion), frames[1:3], halfway):
        require(len({value for _, value in motion}) >= 2,
                f"{phase} has fewer than two distinct intermediate positions: {motion}")
        midpoint, _ = min(motion, key=lambda sample: abs(sample[1] - center))
        next(image for ms, image in samples if ms == midpoint).save(output / f"{phase}-middle.png")
    require(all(a[1] <= b[1] for a, b in zip(left_motion, left_motion[1:])) and
            all(a[1] >= b[1] for a, b in zip(nested_motion, nested_motion[1:])),
            "A split card reversed direction before settling")
    report["left_motion_ms_px"] = left_motion
    report["nested_motion_ms_px"] = nested_motion
    report["opening_cross_axis_ms_px"] = {"left_height": left_height, "lower_width": lower_width}
    report["unchanged_sibling"] = {"rect_px": sibling, "unique_frames": len(frames[2])}
    if report["expect_rim"]:
        for image, phase in zip(stable, all_plates):
            rims = [rim_deltas(image, rect) for rect in phase["cards_px"]]
            phase["rim_lightening_rgb"] = rims
            require(all(delta > 3 for rim in rims for delta in rim), f"Historical rim missing: {rims}")
    else:
        validate_focus(frames, stable, report)


def glyph(frame, ruler, cw, ch):
    x, y = ruler[:2]
    ink = frame.crop((x + 3 * cw, y, x + 25 * cw, y + ch)).convert("L")
    return ink.point(lambda value: 255 if value > 155 else 0).getbbox()


def rim_deltas(frame, rect):
    left, top, right, bottom = rect
    x, y = (left + right) // 2, (top + bottom) // 2
    # Compare straight edges to nearby blank interior pixels, away from corner AA.
    references = (((x, top), (x, top + 3)), ((right - 1, y), (right - 4, y)),
                  ((x, bottom - 1), (x, bottom - 4)), ((left, y), (left + 3, y)))
    return [max((a - b for a, b in zip(frame.getpixel(edge), frame.getpixel(inside))), key=abs)
            for edge, inside in references]


def edge_profile(image, rect, ch, band, dpi):
    left, top, right, bottom = rect
    # The centre column and the last two terminal rows are blank in each pane.
    x, y = (left + right) // 2, bottom - 2 * ch
    upper = top + (12 * dpi + 48) // 96
    sides = (((x, top), (0, 1)), ((right - 1, y), (-1, 0)),
             ((x, bottom - 1), (0, -1)), ((left, y), (1, 0)),
             ((right - 1, upper), (-1, 0)), ((left, upper), (1, 0)))
    profiles = []
    for (sx, sy), (dx, dy) in sides:
        baseline = image.getpixel((sx + (band + 4) * dx, sy + (band + 4) * dy))
        profiles.append([tuple(a - b for a, b in zip(image.getpixel((sx + n * dx, sy + n * dy)), baseline))
                         for n in range(band + 1)])
    return profiles


def check_glow(image, phase, panes, active, ch, band, color, uniform, dpi):
    profiles = {pane: edge_profile(image, rect, ch, band, dpi) for pane, rect in panes.items()}
    hues = [(low, high) for low in range(3) for high in range(3) if color[high] - color[low] >= 30]
    for pane, sides in profiles.items():
        peaks = []
        for side in sides:
            flat = lambda rgb: all(abs(channel) <= 1 for channel in rgb)
            if pane != active:
                require(all(flat(rgb) for rgb in side), f"Inactive pane {pane} in {phase} has a lit edge: {side}")
                continue
            brightest = [max(rgb) for rgb in side]
            peaks.append(brightest[0])
            if uniform:
                require(2 <= brightest[0] <= 24 and flat(side[-1]) and
                        all(a >= b for a, b in zip(brightest, brightest[1:])) and 0 < brightest[1] < brightest[0],
                        f"Focused pane {pane} in {phase} lacks a soft inward falloff: {side}")
            else:
                require(1 <= brightest[0] <= 24 and flat(side[-1]) and
                        all(a >= b for a, b in zip(brightest, brightest[1:])),
                        f"Focused pane {pane} in {phase} lacks its narrow inward highlight: {side}")
        if pane == active:
            require(all(sides[0][0][high] > sides[0][0][low] for low, high in hues),
                    f"Focused pane {pane} in {phase} does not match its configured tint: {sides[0][0]}")
            if not uniform:
                require(peaks[0] > max(peaks[1:4]) and peaks[4] > peaks[1] and peaks[5] > peaks[3],
                        f"Focused pane {pane} in {phase} has no brighter top: {peaks}")
    return profiles


def validate_focus(frames, stable, report):
    cards = [phase["cards_px"] for phase in report["settled"]]
    final = dict(zip((1, 2, 0), cards[2]))
    placements = [dict(zip(ids, rects)) for ids, rects in zip(((0,), (1, 0)), cards[:2])] + [final] * 4
    expected = (0, 1, 2, 0, 1, None)
    ch = report["cell_px"][1]
    dpi = report["dpi"]
    uniform = report["uniform_glow"]
    band = ((4 if uniform else 2) * dpi + 48) // 96
    color = bytes.fromhex(report["focus_glow_color"][1:])
    states = {}
    for phase, image, panes, active in zip(PHASES, stable, placements, expected):
        if active is not None:
            require(active_markers(image) == [active], f"The expected PTY does not have focus in {phase}")
        states[phase] = {"focused_pane": active,
                         "side_profiles_rgb": check_glow(image, phase, panes, active, ch, band, color, uniform, dpi)}
    for index in (3, 4):
        observed = []
        for ms, image in frames[index]:
            markers = active_markers(image)
            require(len(markers) == 1 and markers[0] in expected[index - 1:index + 1],
                    f"Unexpected active PTY in {PHASES[index]} at {ms} ms: {markers}")
            check_glow(image, f"{PHASES[index]} at {ms} ms", final, markers[0], ch, band, color, uniform, dpi)
            observed.append([ms, markers[0]])
        require(any(pane == expected[index] for _, pane in observed), f"No transferred glow in {PHASES[index]}")
        states[PHASES[index]]["capture_active_ms"] = observed
    report["focus_glow_states"] = states


def phase_timeline(frames, stable, phase):
    samples = frames[phase]
    previous = stable[phase - 1] if phase else samples[0][1]
    return [(0, previous), *samples, (max(samples[-1][0] + 30, 460), stable[phase])]


def film_frames(batch, compare, titles=TITLES, keys=KEYS):
    if compare:
        for phase in range(len(batch[0][1])):
            timelines = [phase_timeline(frames, stable, phase) for _, frames, stable in batch]
            times = [[ms for ms, _ in timeline] for timeline in timelines]
            ticks = sorted(set(times[0] + times[1]))
            for ms, stop in zip(ticks, ticks[1:] + [ticks[-1] + 850]):
                images = [timeline[bisect_right(stamps, ms) - 1][1] for timeline, stamps in zip(timelines, times)]
                yield titles[phase], keys[phase], stop - ms, images
        return
    for label, frames, stable in batch:
        for phase in range(len(frames)):
            timeline = phase_timeline(frames, stable, phase)
            title = f"{label}　{titles[phase]}" if label else titles[phase]
            end_times = [tick for tick, _ in timeline[1:]] + [timeline[-1][0] + 850]
            for (ms, image), stop in zip(timeline, end_times):
                if stop > ms:
                    yield title, keys[phase], stop - ms, [image]


def encode(batch, output, font_label, *, titles=TITLES, keys=KEYS, still_phase=None,
           video_name="pane-cards.mp4", still_name="focus-comparison.png"):
    width, height = batch[-1][2][0].size
    compare = len(batch) == 2 and len(batch[0][1]) == len(batch[1][1])
    comparisons = 2 if compare else 1
    top = 88 if compare else 64
    canvas_size = ((width * comparisons + 48 + 16 * (comparisons - 1) + 1) // 2 * 2,
                   (height + top + 48 + 1) // 2 * 2)
    japanese = ImageFont.truetype("YuGothB.ttc", 23)
    key_font = ImageFont.truetype("consola.ttf", 16)
    target = output.resolve() / video_name

    def compose(title, key, images):
        canvas = Image.new("RGB", canvas_size, "#172332")
        draw = ImageDraw.Draw(canvas)
        draw.text((24, 17), title, fill="#eff6ff", font=japanese)
        if key:
            draw.text((canvas_size[0] - 24, 24), key, fill="#8fdbc9", font=key_font, anchor="ra")
        for side, image in enumerate(images):
            x = 24 + side * (width + 16)
            if compare:
                draw.text((x, 51), batch[side][0], fill="#c4d3e6", font=japanese)
            canvas.paste(image, (x, top))
        draw.text((24, height + top + 12), font_label, fill="#aebfd4", font=key_font)
        return canvas

    if compare:
        phase = min(PHASES.index("focus-right") if still_phase is None else still_phase, len(batch[0][2]) - 1)
        images = [stable[phase] for _, _, stable in batch]
        compose(titles[phase], keys[phase], images).save(output / still_name)
    timestamps = []
    video_ms = 0
    with TemporaryDirectory(prefix="laztty-card-video-") as directory:
        work = Path(directory)
        concat = ["ffconcat version 1.0"]
        for index, (title, key, ms, images) in enumerate(film_frames(batch, compare, titles, keys)):
            name = f"{index:04}.png"
            compose(title, key, images).save(work / name, compress_level=1)
            concat.extend([f"file '{name}'", "option framerate 1000", f"duration {ms / 1000:.3f}"])
            timestamps.append(video_ms)
            video_ms += ms
        concat.extend([f"file '{name}'", "option framerate 1000"])
        (work / "frames.ffconcat").write_text("\n".join(concat) + "\n", encoding="ascii")
        subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "concat", "-safe", "0",
                        "-i", "frames.ffconcat", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "fast",
                        "-crf", "16", "-bf", "0", "-pix_fmt", "yuv420p", "-enc_time_base", "1:1000", "-video_track_timescale",
                        "1000", "-movflags", "+faststart", str(target)], cwd=work, check=True)
    encoded = subprocess.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_frames",
                                       "-show_entries", "frame=best_effort_timestamp_time:format=duration",
                                       "-of", "json", str(target)])
    info = json.loads(encoded)
    actual = [round(float(frame["best_effort_timestamp_time"]) * 1000) for frame in info["frames"]]
    duration = round(float(info["format"]["duration"]) * 1000)
    require(actual == timestamps + [video_ms] and video_ms <= duration <= video_ms + 1,
            "The MP4 timeline dropped or retimed captured frames")
    return {"path": str(target), "sha256": sha256(target), "duration_ms": duration, "timestamps_ms": actual}


def prior_recording(folder, current):
    path = folder / "result.json"
    prior = json.loads(path.read_text(encoding="utf-8"))
    require(prior["passed"], "The reference needs a passing native card recording")
    require(all(prior.get(key) == current[key] for key in ("terminal_profile", "dpi", "client_px", "cell_px")),
            "The prior recording used different terminal colors, font or physical dimensions")
    frame = lambda path: Image.open(path).convert("RGB")
    phases = [phase for phase in PHASES if phase in prior["capture_times_ms"]]
    stable = [frame(folder / f"{phase}.png") for phase in phases]
    frames = [[(ms, frame(folder / phase / f"{ms:04}.png")) for ms in prior["capture_times_ms"][phase]]
              for phase in phases]
    current["comparison_before"] = {"report": str(path), "sha256": prior["binaries"]["laztty.exe"]["sha256"]}
    return ("変更前", frames, stable)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--child":
        child(Path(sys.argv[2]))
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path, help="laztty.exe beside its bundled ConPTY and OpenConsole")
    parser.add_argument("output", type=Path, help="new directory for PNGs, MP4 and results")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--rimmed", action="store_true", help="verify the historical outline baseline")
    mode.add_argument("--uniform-glow", action="store_true", help="verify the previous uniform pane glow")
    parser.add_argument("--before", type=Path, help="compare to a previously verified native card recording")
    parser.add_argument("--focus-color", help="override pane_focus_glow with a six-digit #rrggbb color")
    args = parser.parse_args()
    if args.focus_color:
        try:
            valid_color = args.focus_color.startswith("#") and len(args.focus_color) == 7 and len(bytes.fromhex(args.focus_color[1:])) == 3
        except ValueError:
            valid_color = False
        if not valid_color:
            parser.error("--focus-color must be #rrggbb")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {"passed": False, "expect_rim": args.rimmed, "uniform_glow": args.uniform_glow,
              "focus_glow_color": None if args.rimmed else args.focus_color or DEFAULT_GLOW,
              "capture": "PrintWindow client pixels on owned private desktop"}
    try:
        with TemporaryDirectory(prefix="laztty-card-check-") as directory:
            frames, stable = collect(args.exe.resolve(), Path(directory), output, report, args.focus_color)
        for phase, image, samples in zip(PHASES, stable, frames):
            image.save(output / f"{phase}.png")
            archive = output / phase
            archive.mkdir()
            for ms, sample in samples:
                sample.save(archive / f"{ms:04}.png", compress_level=1)
        report["capture_times_ms"] = {phase: [ms for ms, _ in samples] for phase, samples in zip(PHASES, frames)}
        validate(frames, stable, report, output)
        batch = [(("変更後" if args.before else ""), frames, stable)]
        if args.before:
            batch.insert(0, prior_recording(args.before.resolve(), report))
        profile = report["terminal_profile"]
        label = f"{profile['font']}  /  {profile['font_size']} pt"
        report.update(video=encode(batch, output, label), passed=True)
    finally:
        (output / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
