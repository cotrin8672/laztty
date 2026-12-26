# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Capture typing and pane-split motion in an owned native window on a private desktop."""

import argparse
from contextlib import closing
import ctypes as ct
import json
import msvcrt
import os
from pathlib import Path
import socket
import sys
from tempfile import TemporaryDirectory
import time

import psutil

from check_distribution_desktop import RUNTIME, WebView, bounds, loaded_runtime, sha256
from distribution_desktop import fixture
from distribution_desktop.window import PrivateWindow, check, input_desktop_name, map_key, post, set_thread_dpi


CURSOR = (253, 63, 169)
DIVIDER = (157, 157, 157)  # Default separator at 66% of the configured foreground.
RULER = (45, 196, 238)
BAND = (44, 219, 154)
COLS, ROWS = 60, 18
SPAN = 50


def child(case):
    terminal = fixture.Console()
    try:
        (case / "first").touch(exist_ok=False)
    except FileExistsError:
        try:
            (case / "second").touch(exist_ok=False)
            index = 1
        except FileExistsError:
            index = 2
        terminal.send("\x1b[2J" + fixture.mark(1, 0, (230, 164, 50), 2))
        record_sizes(case, index)
    else:
        terminal.send("\x1b[2J" + fixture.mark(0, 0, RULER, 2) + fixture.cup(4, 6) + "\x1b[2 q")
        for _ in range(3):
            while msvcrt.getwch() != "x":
                pass
            terminal.send("x")
        ready = case / "cell.json"
        while not ready.exists():
            time.sleep(0.01)
        width, height = json.loads(ready.read_text())
        terminal.send(fixture.mark(15, 0, BAND, SPAN)
                      + fixture.cup(0, 3) + "\x1b[38;2;255;245;125mHHH\x1b[0m"
                      + fixture.image(height, row=1, col=0, width=SPAN * width))
        control = fixture.connect_control()
        try:
            fixture.mount(terminal, control, cols=SPAN - fixture.VIEW_COL, rows=ROWS - 7)
            record_sizes(case, 0)
        finally:
            control.close()


def record_sizes(case, index):
    previous = None
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        current = tuple(os.get_terminal_size())
        if previous != current:
            with (case / f"pty-{index}.jsonl").open("a") as stream:
                stream.write(json.dumps(current) + "\n")
            previous = current
        time.sleep(0.01)


def capture_action(window, action, settled, observe=None):
    frames = []
    start = time.perf_counter()
    reached = None
    action()
    while True:
        frame = window.capture()
        now = time.perf_counter()
        frames.append((round((now - start) * 1000, 2), frame))
        if observe:
            observe(frame)
        reached = (reached or now) if settled(frame) else None
        if reached and now - reached >= 0.15:
            return frames
        if now - start >= 4:
            raise RuntimeError(f"The window did not present the expected settled geometry within four seconds; final cursor={bounds(frame, CURSOR)}, ruler={bounds(frame, RULER)}")


def run(binary, case, output, report):
    mirror = report["mirror"]
    binaries = {name: {"path": str(binary.parent / name), "sha256": sha256(binary.parent / name)}
                for name in RUNTIME}
    report["binaries"] = binaries
    animations = ct.c_int()
    check(ct.windll.user32.SystemParametersInfoW(0x1042, 0, ct.byref(animations), 0))
    report["system_client_area_animation"] = bool(animations.value)
    if not animations.value:
        raise RuntimeError("Windows animation effects must be enabled to measure moving frames")
    launch = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in [sys.executable, str(Path(__file__).resolve()), "--child", str(case)])
    split = "left" if mirror else "right"
    second_split = "up" if mirror else "down"
    (case / "laztty.ts").write_text(f"""import {{ action, config, keymap }} from "laztty";
import {{ lazttyDark }} from "laztty/themes";

config({{

  script: {{ timeLimit: 1000 }},
  shell: {{ program: [{launch}] }},
  font: {{ family: "Consolas", size: 12 }},
  window: {{ startMaximized: false, backdrop: "none", opacity: 1 }},
  cursor: {{ style: "block", blink: false }},
  theme: {{
    ...lazttyDark,
    background: "#17283f",
    foreground: "#efefef",
    cursor: "#fd3fa9",
    cursorBorder: "#fd3fa9",
  }},
}});
keymap.set("n", "<F9>", action.splitPane({json.dumps(split)}));
keymap.set("n", "<F10>", action.splitPane({json.dumps(second_split)}));
""", encoding="utf-8")
    check(set_thread_dpi(ct.c_void_p(-4)))
    before = input_desktop_name()
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    window = PrivateWindow(binary, case, output / "process.log", port)
    try:
        report.update(hwnd=window.hwnd, dpi=window.dpi(), private_desktop=window.desktop_name)
        ruler = window.until(lambda: bounds(window.capture(), RULER), "ConPTY ruler")
        window.focus_terminal()
        window.message(0x0086, 1)  # WM_NCACTIVATE on the private desktop.
        window.message(0x0007)  # WM_SETFOCUS
        cw, ch = (ruler[2] - ruler[0]) // 2, ruler[3] - ruler[1]
        window.resize_client(COLS * cw, ROWS * ch)
        report.update(cell_px=[cw, ch], client_px=window.size(), runtime=loaded_runtime(window.pid, binaries))
        check_cursor(window, ruler, cw, ch, output, report)
        check_split(window, port, case, cw, ch, output, report)
        check_nested(window, cw, ch, output, report)
        def final_grids():
            paths = [case / f"pty-{index}.jsonl" for index in range(3)]
            if all(path.exists() for path in paths):
                grids = [[json.loads(line) for line in path.read_text().splitlines()] for path in paths]
                expected = [[30, 18], [29, 9], [29, 8]] if mirror else [[29, 18], [30, 8], [30, 9]]
                if all(grids) and [history[-1] for history in grids] == expected:
                    return grids

        report["pty_grids"] = window.until(final_grids, "all final ConPTY grid sizes after nested split")
        return all(report[name]["passed"] for name in ("cursor", "split", "nested"))
    finally:
        children = psutil.Process(window.pid).children(recursive=True) if psutil.pid_exists(window.pid) else []
        window.close()
        psutil.wait_procs(children, timeout=5)
        if input_desktop_name() != before:
            raise RuntimeError("The input desktop changed while measuring")


def check_cursor(window, ruler, cw, ch, output, report):
    initial = window.capture()
    initial.save(output / "cursor-before.png")
    origin = bounds(initial, CURSOR)
    if not origin or origin[:2] != (ruler[0] + 6 * cw, ruler[1] + 4 * ch):
        raise RuntimeError(f"Expected block cursor at row 4, column 6; ruler {ruler}, cursor {origin}")
    if initial.getpixel((origin[0] + cw // 2, origin[1] + ch // 2)) != CURSOR:
        raise RuntimeError("Input focus did not produce a filled block cursor")
    window.require_owner()

    def type_x():
        scan = map_key(ord('X'), 0)
        check(post(window.hwnd, 0x0100, ord('X'), 1 | (scan << 16)))
        check(post(window.hwnd, 0x0101, ord('X'), 1 | (scan << 16) | (3 << 30)))

    # A 40 ms animation spans only 2–3 refresh intervals on a 60 Hz desktop.
    # Record all three consecutive key presses. PrintWindow can miss a refresh.
    runs = []
    for index in range(3):
        left = origin[0] + index * cw
        target = left + cw
        cursor = capture_action(window, type_x,
                                lambda frame: frame.getpixel((target + cw - 1, origin[1])) == CURSOR)
        run = summarize(cursor, CURSOR, output, f"cursor-{index + 1}", left, target)
        for _, frame in cursor:
            box = bounds(frame, CURSOR)
            if (not box or box[2] - box[0] != cw or (box[1], box[3]) != (origin[1], origin[3])
                    or bounds(frame, RULER) != ruler):
                raise RuntimeError(f"Typing changed the stationary ruler or block cursor shape: {box}")
        runs.append(run)
    report["cursor"] = {"runs": runs, "passed": any(run["passed"] for run in runs) and all(
        run["monotone"] and run["samples_ms_px"][-1][1] == run["target_px"] and run["intermediate_px"]
        for run in runs)}


def check_split(window, port, case, cw, ch, output, report):
    mirror = report["mirror"]
    ready = case / "dimensions.tmp"
    ready.write_text(json.dumps([cw, ch]))
    ready.rename(case / "cell.json")
    view_color, image_color = fixture.COLORS["webview"], fixture.COLORS["kitty"]

    def seeded():
        frame = window.capture()
        view, image = bounds(frame, view_color), bounds(frame, image_color)
        if view and image and view[2] == image[2] == SPAN * cw:
            return frame
    seeded_frame = window.until(seeded, "WebView and Kitty image spanning the future divider")
    seeded_frame.save(output / "split-before.png")
    def glyph_box(frame, dx=0):
        # Normalize for the inactive-pane dimming before locating the ink.
        ink = frame.crop((dx + 3 * cw, 0, dx + 6 * cw, ch)).convert("L")
        low, high = ink.getextrema()
        box = ink.point(lambda value: 255 if value > (low + high) / 2 else 0).getbbox()
        if box:
            return (box[0] + 3 * cw + dx, box[1], box[2] + 3 * cw + dx, box[3])

    initial_glyph = glyph_box(seeded_frame)
    if not initial_glyph:
        raise RuntimeError("Missing the left pane's stationary text marker")
    old_pane_end = ((COLS - 1) // 2) * cw
    # This point will belong to the new terminal, but the original WebView
    # still occupies it during the first part of the opening animation.
    during_point = (old_pane_end + cw, 7 * ch)
    clicked = False

    def click_visible_webview(frame):
        nonlocal clicked
        if clicked:
            return
        line = bounds(frame, DIVIDER)
        if line and line[0] > during_point[0] + 8 * cw and frame.getpixel(during_point) == view_color:
            window.click(during_point)
            clicked = True

    def settled(frame):
        line = bounds(frame, DIVIDER)
        return line and old_pane_end <= line[0] < old_pane_end + cw

    split = capture_action(window, lambda: window.key(0x78), settled, None if mirror else click_visible_webview)
    final = bounds(split[-1][1], DIVIDER)
    if not final or not 28 * cw <= final[0] <= 30 * cw:
        split[-1][1].save(output / "unexpected-split.png")
        raise RuntimeError(f"Missing settled right-split divider near column 29: {final}")
    report["split"] = summarize(split, DIVIDER, output, "split", 0 if mirror else COLS * cw, final[0])
    # The same width of terminal cells, image and HTML must end at the
    # same physical pixel. The separator itself grows from zero to 1 cell.
    skew = []
    layers = []
    for ms, frame in split:
        line = bounds(frame, DIVIDER)
        strip = frame.crop((0, 15 * ch + ch // 2, COLS * cw, 15 * ch + ch // 2 + 1))
        band_color = strip.getpixel(((32 if mirror else 1) * cw, 0))  # Inactive pane's measured color.
        band = bounds(strip, band_color) if band_color[1] > 100 else None
        view = bounds(frame, view_color)
        image = bounds(frame, image_color)
        dx = band[0] if band else 0
        glyph = glyph_box(frame, dx)
        layers.append({"ms": ms, "terminal_band_px": band, "view_px": view,
                       "image_px": image, "divider_px": line, "glyph_px": glyph})
        edge_ok = dx == 0 or mirror
        if line and band:
            if mirror:
                edge_ok = line[0] <= dx <= line[0] + cw
            else:
                lower, upper = (min(SPAN * cw, x) for x in (line[0] - cw, line[0]))
                edge_ok = dx == 0 and lower <= band[2] <= upper
        if not band or not view or not image or not (
                band[2] == view[2] == image[2] and image[0] == dx and view[0] == dx + fixture.VIEW_COL * cw
                and glyph == (initial_glyph[0] + dx, initial_glyph[1], initial_glyph[2] + dx, initial_glyph[3])
                and edge_ok):
            skew.append(ms)
            if len(skew) == 1:
                frame.save(output / "layer-mismatch.png")
    report["split"]["layer_mismatches"] = skew
    report["split"]["layers"] = layers
    browser = WebView(window, port)
    with closing(browser.wire):
        check_clicks(window, browser, cw, ch, during_point, clicked, report)
    report["split"]["passed"] &= (mirror or clicked) and not skew


def check_clicks(window, browser, cw, ch, during_point, clicked, report):
    dpr = browser.state()["dpr"]
    view_left, view_top = fixture.VIEW_COL * cw, fixture.MARKER_ROW * ch
    if report["mirror"]:
        view_left += (COLS // 2) * cw
    if clicked:
        received = window.until(lambda: browser.state()["clicks"], "mid-split DOM click")
        want = [(during_point[0] - view_left) / dpr, (during_point[1] - view_top) / dpr]
        report["split"]["mid_click"] = received[-1]
        if not received[-1]["trusted"] or any(
                abs(value - expected) > 1 for value, expected in zip(received[-1]["point"], want)):
            raise RuntimeError(f"Expected a mid-split DOM click at {want}; got {received}")
    point = (view_left + round(28 * dpr), view_top + round(12 * dpr))
    window.click(point)

    def settled_clicks():
        events = browser.state()["clicks"]
        return events if len(events) == int(clicked) + 1 else None

    clicks = window.until(settled_clicks, "trusted DOM click after split")
    report["click"] = clicks
    event = clicks[-1]
    if event["target"] != "probe" or not event["trusted"] or any(
            abs(value - expected) > 1 for value, expected in zip(event["point"], (28, 12))):
        raise RuntimeError(f"Expected the WebView button at DOM (28,12); got {event}")


def check_nested(window, cw, ch, output, report):
    mirror = report["mirror"]
    window.focus_terminal()
    window.click(((15 if mirror else 45) * cw, 15 * ch))
    # Crop out the existing vertical divider before locating the horizontal stroke.
    column = 4 if mirror else 34
    region = (column * cw, 0, (column + 20) * cw, ROWS * ch)
    def settled(frame):
        line = bounds(frame.crop(region), DIVIDER)
        return line and 8 * ch <= line[1] < 9 * ch

    vertical = capture_action(window, lambda: window.key(0x79), settled)
    final = bounds(vertical[-1][1].crop(region), DIVIDER)
    if not final or not 8 * ch <= final[1] <= 9 * ch:
        raise RuntimeError(f"Missing nested down-split divider near row 8: {final}")
    report["nested"] = summarize(vertical, DIVIDER, output, "nested", 0 if mirror else ROWS * ch, final[1],
                                 region=region, axis=1)


def summarize(frames, color, output, name, origin, target, *, region=None, axis=0):
    coordinates = []
    intermediate = []
    for ms, frame in frames:
        box = bounds(frame.crop(region) if region else frame, color)
        x = box[axis] if box else None
        coordinates.append([ms, x])
        if x is not None and min(origin, target) < x < max(origin, target):
            if x not in intermediate:
                if len(intermediate) < 3:
                    frame.save(output / f"{name}-middle-{len(intermediate) + 1}.png")
                intermediate.append(x)
    frames[-1][1].save(output / f"{name}-after.png")
    positions = [origin] + [value for _, value in coordinates if value is not None]
    direction = 1 if target > origin else -1
    monotone = all((end - start) * direction >= 0 for start, end in zip(positions, positions[1:]))
    return {"passed": monotone and len(intermediate) >= 2 and coordinates[-1][1] == target,
            "start_px": origin, "target_px": target, "intermediate_px": intermediate,
            "monotone": monotone, "samples_ms_px": coordinates}


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--child":
        child(Path(sys.argv[2]))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path, help="laztty.exe with sibling ConPTY and OpenConsole")
    parser.add_argument("output", type=Path, help="new directory for the report and representative frames")
    parser.add_argument("--mirror", action="store_true", help="split left and up so the original pane moves")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {"passed": False, "mirror": args.mirror}
    try:
        with TemporaryDirectory(prefix="laztty-motion-") as directory:
            report["passed"] = run(args.exe.resolve(), Path(directory), output, report)
    finally:
        (output / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(output / "result.json")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
