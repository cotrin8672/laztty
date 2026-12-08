# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Compare identical timed wheel sequences in owned native Windows windows."""

import argparse
import ctypes as ct
import json
from pathlib import Path
import socket
import statistics
import sys
from tempfile import TemporaryDirectory
import threading
import time

import psutil
from PIL import Image, ImageDraw, ImageFont

from check_distribution_desktop import Motion, RUNTIME, fixture, loaded_runtime, observe, sha256
from distribution_desktop.window import (
    PrivateWindow, WM_MOUSEMOVE, WM_MOUSEWHEEL, check, client_to_screen, input_desktop_name,
    pack_point, post, set_thread_dpi, wt,
)


CASES = {
    "single": [(0, 120)],
    "burst": [(0, 120), (36, 120), (72, 120)],
    "reverse": [(0, 120), (36, 120), (72, -120)],
    "rapid-reverse": [(0, 120), (15, 120), (30, 120), (45, -120)],
}


def reset_view(motion):
    window = motion.window
    # Force the newest history position first, including any fractional
    # remainder left by a reversal, then start one full notch away from it.
    window.wheel(motion.point, -120 * 20)
    window.until(lambda: observe(window.capture(), motion.colors) == motion.expected(0), "latest history row")
    window.wheel(motion.point, 120)
    start = motion.cell_height * 3
    window.until(lambda: observe(window.capture(), motion.colors) == motion.expected(start), "starting offset")
    return start


def capture(motion, schedule):
    window = motion.window
    window.require_owner()
    window.message(WM_MOUSEMOVE, 0, pack_point(*motion.point))
    screen = wt.POINT(*motion.point)
    check(client_to_screen(window.hwnd, ct.byref(screen)))
    point = pack_point(screen.x, screen.y)
    start = time.perf_counter() + 0.075
    posted, errors = [], []

    def drive():
        try:
            for ms, delta in schedule:
                due = start + ms / 1000
                while (wait := due - time.perf_counter()) > 0:
                    time.sleep(min(wait, 0.003))
                stamp = time.perf_counter()
                check(post(window.hwnd, WM_MOUSEWHEEL, (delta & 0xffff) << 16, point))
                posted.append([round((stamp - start) * 1000, 3), delta])
        except Exception as error:
            errors.append(error)

    driver = threading.Thread(target=drive)
    driver.start()
    frames = []
    try:
        while time.perf_counter() < start + (schedule[-1][0] + 550) / 1000:
            begin = time.perf_counter()
            frame = window.capture()
            frames.append((round((begin - start) * 1000, 3), round((time.perf_counter() - start) * 1000, 3), frame))
    finally:
        driver.join()
    if errors:
        raise errors[0]
    return posted, frames


def measure(motion, name, iteration, policy):
    schedule = CASES[name]
    start = reset_view(motion)
    posted, frames = capture(motion, schedule)
    unique = {}
    samples = []
    for begin, end, frame in frames:
        boxes = observe(frame, motion.colors)
        if boxes["cell_bg"] is None:
            raise RuntimeError("The terminal ruler left the visible viewport")
        position = boxes["cell_bg"][1] - motion.baseline["cell_bg"][1]
        if boxes != motion.expected(position):
            frame.save(motion.output / f"{name}-{iteration}-skew.png")
            raise RuntimeError(f"{name} at {end} ms: {boxes} differs from expected {motion.expected(position)}")
        if position not in unique:
            unique[position] = f"{name}-{iteration}-{position}px.png"
            frame.save(motion.output / unique[position])
        samples.append({"begin_ms": begin, "ms": end, "y": position, "bounds": boxes, "png": unique[position]})
    changes = [sample for i, sample in enumerate(samples) if i and sample["y"] != samples[i - 1]["y"]]
    if not changes or samples[0]["y"] != start:
        raise RuntimeError(f"{name}: missing input baseline or first movement")
    last_event = posted[-1][0]
    after = [sample["y"] for sample in samples if sample["ms"] >= last_event]
    end = samples[-1]["y"]
    peak = max(sample["y"] for sample in samples)
    step = motion.cell_height * 3
    expected = start + sum(delta // 120 for _, delta in schedule) * step
    reversed_input = schedule[-1][1] < 0
    # A capture can miss the final forward frame just before the reversal.
    # The previous rendered position can then be bounded by the observed peak
    # and the queued forward target, but cannot be reconstructed exactly.
    reversal_origin = end + step if reversed_input and policy == "cancel" else None
    first_back = next((later["ms"] for earlier, later in zip(samples, samples[1:])
                       if later["ms"] >= last_event and later["y"] < earlier["y"]), None)
    if reversal_origin is not None:
        returning = [s["y"] for s in samples if first_back is not None and s["ms"] >= first_back]
        endpoint_ok = bool(returning and peak - 1 <= reversal_origin <= start + (len(schedule) - 1) * step
                           and all(b <= a for a, b in zip(returning, returning[1:])))
    else:
        endpoint_ok = end == expected
    if name == "single":
        intermediates = {sample["y"] for sample in samples if start < sample["y"] < end}
        endpoint_ok &= len(intermediates) >= 2
    intervals = [b["ms"] - a["ms"] for a, b in zip(changes, changes[1:])]
    return {
        "iteration": iteration, "schedule_ms_delta": schedule, "posted_ms_delta": posted,
        "start_px": start, "end_px": end, "peak_px": peak, "reversal_origin_px": reversal_origin,
        "peak_to_end_px": peak - end,
        "first_reverse_after_last_ms": round(first_back - last_event, 2) if first_back is not None else None,
        "endpoint_ok": endpoint_ok, "first_change_ms": round(changes[0]["ms"] - posted[0][0], 2),
        "settled_after_last_ms": round(changes[-1]["ms"] - last_event, 2),
        "median_change_interval_ms": round(statistics.median(intervals), 2) if intervals else None,
        "forward_after_last_sample_px": max(after) - after[0],
        "final_unchanged_ms": round(samples[-1]["ms"] - changes[-1]["ms"], 2),
        "samples": samples,
    }


def capture_cases(args, report):
    output, exe = args.output.resolve(), args.exe.resolve()
    output.mkdir(parents=True, exist_ok=False)
    binaries = {name: {"path": str(exe.parent / name), "sha256": sha256(exe.parent / name)} for name in RUNTIME}
    report.update(binaries=binaries, policy=args.policy, cases={name: [] for name in CASES}, passed=False)
    check(set_thread_dpi(ct.c_void_p(-4)))
    desktop = input_desktop_name()
    try:
        with TemporaryDirectory(prefix="laztty-wheel-") as directory:
            case = Path(directory)
            fixture.prepare(case, Path(__file__).resolve())
            with socket.socket() as reservation:
                reservation.bind(("127.0.0.1", 0))
                port = reservation.getsockname()[1]
            window = PrivateWindow(exe, case, output / "process.log", port)
            try:
                motion = Motion(window, case, output, report)
                motion.seed()
                report.update(hwnd=window.hwnd, dpi=window.dpi(), runtime=loaded_runtime(window.pid, binaries))
                for iteration in range(1, 4):
                    for name in CASES:
                        run = measure(motion, name, iteration, args.policy)
                        report["cases"][name].append(run)
                        print(name, iteration, run["start_px"], run["peak_px"], run["end_px"], flush=True)
            finally:
                children = psutil.Process(window.pid).children(recursive=True)
                window.close()
                psutil.wait_procs(children, timeout=5)
        if input_desktop_name() != desktop:
            raise RuntimeError("The input desktop changed during the test")
        report["passed"] = all(trial["endpoint_ok"] and trial["final_unchanged_ms"] >= 100
                               for trials in report["cases"].values() for trial in trials)
        if args.policy == "cancel":
            # At least one trial per sequence must actually capture the reversal point.
            for name in ("reverse", "rapid-reverse"):
                report["passed"] &= any(abs(t["peak_to_end_px"] - 3 * motion.cell_height) <= 1
                                        for t in report["cases"][name])
    finally:
        (output / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return report["passed"]


def summary_stat(samples):
    observed = [value for value in samples if value is not None]
    return {"samples": samples, "median": statistics.median(observed) if observed else None,
            "observed_trials": len(observed)}


def compare(old, new, output):
    reports = [json.loads((folder / "result.json").read_text()) for folder in (old, new)]
    if reports[0]["cell_px"] != reports[1]["cell_px"] or reports[0]["client_px"] != reports[1]["client_px"]:
        raise ValueError("The viewport and cell dimensions must match")
    frames, durations = [], []
    width, height = reports[0]["client_px"]
    font = ImageFont.truetype("meiryo.ttc", 17)
    mono = ImageFont.truetype("consola.ttf", 16)
    titles = {"single": "1目盛り", "burst": "連続3目盛り", "reverse": "2目盛りの途中で反転",
              "rapid-reverse": "高速3目盛りの途中で反転"}
    summary = {"measurement": {"cell_px": reports[0]["cell_px"], "client_px": reports[0]["client_px"],
                              "gif_trial": 2, "repetitions": 3}}
    for label, report in zip(("before", "after"), reports):
        runs = [trial for trials in report["cases"].values() for trial in trials]
        summary["measurement"][label] = {
            "exe_sha256": report["binaries"]["laztty.exe"]["sha256"],
            "checked_frames": sum(len(run["samples"]) for run in runs),
            "conpty_version": report["runtime"]["conpty_file_version"],
            "max_post_schedule_error_ms": round(max(
                abs(actual[0] - due[0]) for run in runs
                for actual, due in zip(run["posted_ms_delta"], run["schedule_ms_delta"])
            ), 3),
        }
    for name, schedule in CASES.items():
        # The second of three repetitions is chosen before either executable is run.
        trials = [report["cases"][name][1] for report in reports]
        summary[name] = {}
        metrics = ("first_change_ms", "median_change_interval_ms", "settled_after_last_ms",
                   "end_px", "peak_px", "forward_after_last_sample_px")
        for variant, report in zip(("before", "after"), reports):
            runs = report["cases"][name]
            summary[name][variant] = {key: summary_stat([run[key] for run in runs]) for key in metrics}
            summary[name][variant]["peak_observed_forward_step_px"] = [
                max(b["y"] - a["y"] for a, b in zip(run["samples"], run["samples"][1:])) for run in runs
            ]
            if name == "single":
                summary[name][variant]["intermediate_offsets_px"] = [
                    sorted({s["y"] - run["start_px"] for s in run["samples"]
                            if run["start_px"] < s["y"] < run["end_px"]}) for run in runs
                ]
            if schedule[-1][1] < 0:
                reverse_times = []
                for run in runs:
                    posted = run["posted_ms_delta"][-1][0]
                    first = next((b["ms"] for a, b in zip(run["samples"], run["samples"][1:])
                                  if b["ms"] >= posted and b["y"] < a["y"]), None)
                    reverse_times.append(round(first - posted, 2) if first is not None else None)
                summary[name][variant]["first_reverse_after_last_ms"] = summary_stat(reverse_times)
        if any(trial["schedule_ms_delta"] != [list(e) for e in schedule] for trial in trials):
            raise ValueError(f"Different wheel input for {name}")
        for ms in range(-20, schedule[-1][0] + 350, 10):
            canvas = Image.new("RGB", (2 * width + 8, height + 146), "#18202b")
            draw = ImageDraw.Draw(canvas)
            events = "   ".join(f"{t}ms {'+' if delta > 0 else '-'}120" for t, delta in schedule)
            draw.text((8, 3), f"{titles[name]}    {events}", font=font, fill="white")
            for i, (folder, trial) in enumerate(zip((old, new), trials)):
                event_zero = trial["posted_ms_delta"][0][0]
                sample = next((s for s in reversed(trial["samples"]) if s["ms"] <= ms + event_zero),
                              trial["samples"][0])
                x = i * (width + 8)
                draw.text((x + 8, 32), f"{['変更前', '変更後'][i]}   {sample['y'] - trial['start_px']:+d} px",
                          font=font, fill="#9ee5c0")
                with Image.open(folder / sample["png"]) as shot:
                    canvas.paste(shot, (x, 63))
                y = height + 110
                color = ("#aeb6c4", "#75e6ad")[i]
                points = [(x + 8, y)]
                for s in trial["samples"]:
                    t = s["ms"] - event_zero
                    if 0 <= t <= ms:
                        next_x = x + 8 + int(t * (width - 16) / 450)
                        next_y = y - int((s["y"] - trial["start_px"]) * 0.20)
                        points.extend([(next_x, points[-1][1]), (next_x, next_y)])
                if len(points) > 1:
                    draw.line(points, fill=color, width=2)
            draw.text((8, height + 125), f"{ms:>4} ms   |   Real time   |   Trial 2/3",
                      font=mono, fill="#dae3f0")
            frames.append(canvas)
            durations.append(600 if ms == -20 else 10)
        durations[-1] = 650
    frames[0].save(output, save_all=True, append_images=frames[1:], duration=durations, loop=0)
    summary["measurement"]["timing"] = (
        "Intervals extend from posting the input to finishing the corresponding PrintWindow capture. "
        "The reversal time is null when no negative displacement was captured."
    )
    output.with_suffix(".json").write_text(json.dumps(summary, indent=2), encoding="utf-8")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--fixture":
        entries = ("read input", "compile parser", "render grid", "present frame")
        lines = [f" {number:03}   {entries[number % 4]}" for number in range(1, 49)]
        fixture.child(Path(sys.argv[2]), history_lines=lines)
        return
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    capture_parser = modes.add_parser("capture")
    capture_parser.add_argument("exe", type=Path)
    capture_parser.add_argument("output", type=Path)
    capture_parser.add_argument("--policy", required=True, choices=("accumulate", "cancel"))
    render = modes.add_parser("compare")
    render.add_argument("old", type=Path)
    render.add_argument("new", type=Path)
    render.add_argument("output", type=Path)
    args = parser.parse_args()
    if args.mode == "compare":
        compare(args.old, args.new, args.output)
    elif not capture_cases(args, {}):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
