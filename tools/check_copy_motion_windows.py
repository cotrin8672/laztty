# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Measure keyboard copy-mode motion and selection on the owned private Windows desktop."""

import argparse
import ctypes as ct
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time

from check_distribution_desktop import RUNTIME, bounds, loaded_runtime, sha256
from distribution_desktop import fixture
from distribution_desktop.window import PrivateWindow, check, input_desktop_name, map_key, post, set_thread_dpi
from check_terminal_motion_windows import CURSOR, RULER, capture_action

ROWS, COLS = 16, 42
MARK = (41, 183, 108)
SELECT = (239, 239, 239)  # Cell selection inverts the configured foreground and background.
UP, DOWN = 0x26, 0x28


def child(case):
    terminal = fixture.Console()
    terminal.send(fixture.mark(0, 0, RULER, 2) + fixture.cup(2, 8))
    deadline = time.monotonic() + 25
    while not (case / "start").exists():
        if time.monotonic() >= deadline:
            raise TimeoutError("GUI did not finish setting the test grid")
        time.sleep(.01)
    terminal.send("\x1b[2J\x1b[H" + "".join(f"{i:03}           row\r\n" for i in range(72))
                  + fixture.mark(8, 22, MARK, 3) + fixture.cup(5, 8) + "\x1b[2 q")
    time.sleep(60)


def run(binary, case, report, output, baseline, selection_input):
    launch = ", ".join(json.dumps(str(x)) for x in (sys.executable, Path(__file__).resolve(), "--child", case))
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
keymap.set("n", "<F9>", action.copyMode());
""", encoding="utf-8")
    compilers = tuple(name for name in ("dxcompiler.dll", "dxil.dll") if (binary.parent / name).is_file())
    binaries = {name: {"path": str(binary.parent / name), "sha256": sha256(binary.parent / name)}
                for name in RUNTIME + compilers}
    report["binaries"] = binaries
    window = PrivateWindow(binary, case, output / "process.log", 0)
    try:
        def window_ready():
            try:
                window.message(0)  # WM_NULL checks the window thread can dispatch.
            except OSError:
                return False
            return True

        window.until(window_ready, "responsive Laztty window", timeout=20)
        report.update(hwnd=window.hwnd, dpi=window.dpi(), private_desktop=window.desktop_name)
        window.focus_terminal()
        window.message(0x0086, 1)
        window.message(0x0007)
        def displayed_ruler():
            image = window.capture()
            ruler, cursor = bounds(image, RULER), bounds(image, CURSOR)
            if ruler and cursor and ruler[:2] == (0, 0) and cursor[:2] == (4 * ruler[2], 2 * ruler[3]):
                return ruler
        ruler = window.until(displayed_ruler, "PTY width ruler and parked cursor")
        cw, ch = (ruler[2] - ruler[0]) // 2, ruler[3] - ruler[1]
        window.resize_client(COLS * cw, ROWS * ch)
        (case / "start").touch()
        window.until(lambda: bounds(window.capture(), MARK) == (22 * cw, 8 * ch, 25 * cw, 9 * ch),
                     "history fixture ready in displayed frame")
        report.update(cell_px=[cw, ch], runtime=loaded_runtime(window.pid, binaries))
        def observe(image):
            cursor = bounds(image, CURSOR)
            mark = bounds(image, MARK)
            # Column four is blank in every fixture row and becomes selected
            # on the anchor row. Its foreground colour can only come from selection.
            selected = bounds(image.crop((4 * cw, 0, 4 * cw + 1, image.height)), SELECT)
            return (cursor[1] if cursor else None, mark[1] if mark else None,
                    selected[3] if selected else None)

        window.key(0x78)  # F9, ActivateCopyMode
        time.sleep(.15)
        start = observe(window.capture())
        if start[:2] != (5 * ch, 8 * ch):
            raise RuntimeError(f"Unexpected initial cursor and row marker {start}, cell height {ch}")
        results = report["runs"] = {}
        def step(name, key, cursor_row, marker_row, *, want_motion=None, selected_anchor=False):
            before = observe(window.capture())
            target = (cursor_row * ch, marker_row * ch)
            def send_key():
                if isinstance(key, str):
                    window.message(0x0102, ord(key), 1)  # WM_CHAR
                else:
                    window.key(key)

            frames = capture_action(window, send_key, lambda frame: observe(frame)[:2] == target)
            states = [(ms, *observe(image)) for ms, image in frames]
            results[name] = {"before": before, "target_px": target, "samples_ms_cursor_marker_selection": states}
            if any(a is None or b is None for _, a, b, _ in states):
                raise RuntimeError(f"{name}: cursor or row marker disappeared")
            for axis in (0, 1):
                values = [before[axis]] + [s[axis + 1] for s in states]
                delta = target[axis] - before[axis]
                if delta == 0 and any(v != values[0] for v in values):
                    index = next(i for i, value in enumerate(values[1:]) if value != values[0])
                    frames[index][1].save(output / f"{name}-stationary-layer-{axis}.png")
                    raise RuntimeError(f"{name}: stationary layer moved on axis {axis}: {values}")
                if delta and any((b-a)*delta < 0 for a,b in zip(values,values[1:])):
                    raise RuntimeError(f"{name}: motion reversed on axis {axis}: {values}")
            if selected_anchor:
                end = states[-1]
                if end[3] is None:
                    frames[-1][1].save(output / "missing-selection.png")
                    raise RuntimeError(f"{name}: the selected cells disappeared")
                for _, _, marker, bottom in states:
                    if bottom is None and marker == before[1]:
                        continue  # A capture may precede the first draw.
                    if bottom is None or bottom - marker != end[3] - end[2]:
                        raise RuntimeError(f"{name}: selection anchor separated from marked content")
            changed = None
            for (ms, image), state in zip(frames, states):
                if state[1:] != changed:
                    image.save(output / f"{name}-{ms:.1f}.png")
                    changed = state[1:]
            if want_motion is not None:
                middle = sorted({s[want_motion + 1] for s in states} - {before[want_motion], target[want_motion]})
                results[name]["intermediate_px"] = middle
            return results[name]

        step("interior-up", UP, 4, 8, want_motion=0)
        step("interior-down", DOWN, 5, 8, want_motion=0)
        for n in range(4, -1, -1):
            step(f"to-edge-{n}", UP, n, 8)
        step("scroll-up", UP, 0, 9, want_motion=1)
        step("history-down", "j", 1, 9, want_motion=0)
        step("history-up", "k", 0, 9, want_motion=0)
        if selection_input == "char":
            window.message(0x0102, ord("v"), 1)  # WM_CHAR
        else:
            # The message loop translates the posted virtual key into a character.
            scan = map_key(ord("V"), 0)
            check(post(window.hwnd, 0x0100, ord("V"), 1 | (scan << 16)))
            check(post(window.hwnd, 0x0101, ord("V"), 1 | (scan << 16) | (3 << 30)))
        time.sleep(.12)
        step("selected-edge", UP, 0, 10, want_motion=1, selected_anchor=True)
        step("selected-reverse", DOWN, 1, 10, want_motion=0)
        # Reverse a live one-row move, immediately after its first visible change.
        # A slower capture may already see the endpoint, so allow three attempts.
        reversals = []
        for attempt in range(3):
            start = time.perf_counter()
            window.key(DOWN)
            path = []
            reverse = None
            settled = None
            while time.perf_counter() - start < 3:
                image = window.capture()
                y, marker, _ = observe(image)
                now = time.perf_counter()
                if y is None or not ch <= y <= 2 * ch or marker != 10 * ch:
                    raise RuntimeError("Reversing a history cursor left the two rows or shifted its row marker")
                if not path or y != path[-1][1]:
                    path.append([round((now - start) * 1000, 1), y])
                    image.save(output / f"rapid-{attempt}-{len(path)}.png")
                if reverse is None and y > ch:
                    window.key(UP)
                    reverse = y
                if reverse is not None and y == ch:
                    settled = settled or now
                    if now - settled >= .15:
                        break
                else:
                    settled = None
            else:
                raise RuntimeError("The reversed history cursor did not return to its starting row")
            reversals.append({"reverse_at_px": reverse, "changes_ms_y": path})
            if ch < reverse < 2 * ch:
                break
        report["rapid_reversals"] = reversals
        # The existing wheel reports physical WM_MOUSEWHEEL notches on the private HWND.
        # Keep both the copy caret and the independent ruler clear of the clipped edges.
        wheel_runs = report["wheel_runs"] = {}
        for name, delta in (("copy-wheel-up", 120), ("copy-wheel-down", -120)):
            before = observe(window.capture())
            distance = (delta // 120) * 3 * ch
            target = (before[0] + distance, before[1] + distance)
            messages = []
            frames = capture_action(
                window,
                lambda: messages.extend(window.wheel((20 * cw, 11 * ch), delta)),
                lambda frame: observe(frame)[:2] == target,
            )
            seen = set()
            samples = []
            for ms, image in frames:
                y, marker, _ = observe(image)
                if y is None or marker is None or y - before[0] != marker - before[1]:
                    raise RuntimeError(f"{name}: caret and row moved by different amounts")
                displacement = y - before[0]
                samples.append([ms, y, marker])
                if displacement not in seen:
                    image.save(output / f"{name}-{ms:.1f}.png")
                    seen.add(displacement)
            wheel_runs[name] = {
                "wheel_delta": delta, "win32_messages": messages, "before_px": before[:2],
                "target_px": target, "samples_ms_cursor_marker": samples,
                "intermediate_px": sorted(seen - {0, distance}),
            }
        report["wheel_co_motion"] = all(run["intermediate_px"] for run in wheel_runs.values())
        interior = ("interior-up", "interior-down", "history-up", "history-down")
        edges = ("scroll-up", "selected-edge")
        report["interior_motion"] = all(results[name]["intermediate_px"] for name in interior)
        report["edge_motion"] = all(results[name]["intermediate_px"] for name in edges)

        # Jump to the last visible copy row, then expose one younger history row.
        window.message(0x0102, ord("v"), 1)  # Clear the existing selection.
        before = observe(window.capture())
        bottom = (ROWS - 1) * ch
        jump = capture_action(
            window,
            lambda: window.message(0x0102, ord("L"), 1),
            lambda frame: observe(frame)[:2] == (bottom, 10 * ch),
        )
        jump_positions = {observe(image)[0] for _, image in jump}
        report["jump_cursor_px"] = sorted(jump_positions, key=str)
        if jump_positions - {before[0], bottom}:
            raise RuntimeError("The caret animated across a copy-mode jump")
        # Keep the caret on a blank cell so glyph ink is independent of the color mask.
        cursor_box = bounds(window.capture(), CURSOR)
        column = cursor_box[0] // cw
        horizontal = 0x27 if column < 8 else 0x25  # Right or Left
        for _ in range(abs(8 - column)):
            window.key(horizontal)
        window.until(lambda: bounds(window.capture(), CURSOR) == (8 * cw, bottom, 9 * cw, bottom + ch),
                     "bottom edge caret on blank cell")
        edge = step("lower-edge", DOWN, ROWS - 1, 9, want_motion=1)
        report["edge_motion"] &= bool(edge["intermediate_px"])

        normal = (5 * ch, 8 * ch)
        exit_frames = capture_action(
            window,
            lambda: window.key(0x1b),  # Escape exits copy mode.
            lambda frame: observe(frame)[:2] == normal,
        )
        exit_positions = {observe(image)[:2] for _, image in exit_frames}
        report["exit_cursor_marker_px"] = sorted(exit_positions, key=str)
        if exit_positions - {(bottom, 9 * ch), normal}:
            raise RuntimeError("The caret or viewport animated across copy-mode exit")
        return baseline or (report["interior_motion"] and report["edge_motion"]
                            and report["wheel_co_motion"]
                            and any(ch < run["reverse_at_px"] < 2 * ch for run in reversals))
    finally:
        report["gui_exit"] = window.close()


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--child":
        child(Path(sys.argv[2]))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--baseline", action="store_true", help="record existing movement without requiring interpolation")
    parser.add_argument("--selection-input", choices=("key", "char"), default="key",
                        help="select with a posted virtual key or its translated text event")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    check(set_thread_dpi(ct.c_void_p(-4)))
    report = {"passed": False, "input_desktop_before": input_desktop_name(),
              "selection_input": args.selection_input}
    try:
        with TemporaryDirectory(prefix="copy-motion-", ignore_cleanup_errors=True) as case:
            passed = run(args.exe.resolve(), Path(case), report, args.output, args.baseline, args.selection_input)
        if not passed or report["gui_exit"] != 0:
            raise RuntimeError("The required animation or a clean window exit was not observed")
        report["passed"] = True
    finally:
        report["input_desktop_after"] = input_desktop_name()
        if report["input_desktop_after"] != report["input_desktop_before"]:
            report["passed"] = False
        (args.output / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
