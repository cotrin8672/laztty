# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil==7.2.2", "cbor2>=5.6,<6"]
# ///
"""Measure a real APC page in fresh Windows clients on a private desktop.

The session server is already listening at the start of each measurement.
Times include PrintWindow sampling, not the delay until a monitor scanout.
"""
import argparse
import ctypes as ct
from datetime import datetime
import json
import secrets
import shutil
import statistics
import sys
import time
from pathlib import Path
from tempfile import TemporaryDirectory

import psutil

import check_orzma_apc_windows as apc
from build_windows import binary_arch, install, stage_conpty
from distribution_desktop import pane_input, server
from distribution_desktop.orzma_geometry import complete_placements
from distribution_desktop.window import (
    PrivateWindow, bounds, check, child_processes, private_webviews, reap, set_thread_dpi,
)


def elapsed(start, end):
    return round((end - start) * 1000, 2)


def identity(binary):
    cef = binary.with_name("cef")
    runtime = {path.name: server.sha256(path) for path in cef.glob("*")
               if path.suffix.lower() in {".dll", ".exe"}}
    return {"path": str(binary), "sha256": server.sha256(binary), "cef": runtime}


def wait_frame(window, case, color, start):
    """Require the full 22x7 placement, not just any matching pixel."""
    previous, count = start, 0
    while time.perf_counter() - start < 20:
        error = case / "child-error.txt"
        if error.exists():
            raise RuntimeError(error.read_text(encoding="utf-8"))
        frame = window.capture()
        captured = time.perf_counter()
        count += 1
        page = bounds(frame, color)
        if page and complete_placements({"owner": (bounds(frame, apc.MARKERS[0]), page)},
                                        (3, 3, 22, 7)):
            return frame, page, {"ms": elapsed(start, captured), "captures": count,
                                 "last_sample_gap_ms": elapsed(previous, captured)}
        previous = captured
        time.sleep(0.003)
    raise RuntimeError(f"Missing complete APC page {color} after {count} captures")


def memory(window, case):
    """Deduplicate any browser processes outside the client's tree by private profile."""
    processes = {psutil.Process(window.pid), *child_processes(window.pid)} | private_webviews(case)
    snapshot = []
    for process in processes:
        try:
            snapshot.append({"image": process.name(), "pid": process.pid,
                             "private": process.memory_info().private})
        except psutil.NoSuchProcess:
            continue
    return {"private_mib": round(sum(p["private"] for p in snapshot) / 2**20, 2),
            "processes": snapshot}


def startup_phases(window, stage, trace, start_wall, visible):
    # Creation times and the native log use wall time. Keep the end-to-end
    # interval on the monotonic clock, independent of this diagnostic.
    broker, = (child for child in psutil.Process(window.pid).children()
               if (stage / "cef/laztty-cef.exe").samefile(child.exe()))
    line = next(line for line in trace.read_text(encoding="utf-8").splitlines()
                if 'stage="gui_controller_requested"' in line)
    request = datetime.fromisoformat(line.split()[0]).timestamp()
    created = broker.create_time()
    return {"gui_to_request_ms": elapsed(start_wall, request),
            "request_to_process_ms": elapsed(request, created),
            "process_to_visible_ms": round(visible["ms"] - elapsed(start_wall, created), 2)}


def tab_config(launch, case):
    other = case / "second"
    other.mkdir()
    (other / "send-0").touch()
    command = [*launch[:-2], str(other), "enabled"]
    return (f'keymap.set("n","<F4>",action.newTab({{args:{json.dumps(command)}}}));'
            'keymap.set("n","<F5>",action.activateTab(0));'
            'keymap.set("n","<F6>",action.releaseWebviewFocus());'
            'keymap.set("n","<F7>",action.activateTab(1));')


def check_tabs(window, case, trace, point):
    # Both tabs use the same document. Only the first has been clicked.
    for key in "JZ":
        window.key(ord(key))
    window.key(0x75)
    window.key(0x73)
    wait_frame(window, case, apc.PAGE, time.perf_counter())
    samples = []
    for i in range(8):
        time.sleep(0.3)
        start = time.perf_counter()
        window.key(0x74 if i % 2 == 0 else 0x76)
        color = apc.CLICKED if i % 2 == 0 else apc.PAGE
        _, _, sample = wait_frame(window, case, color, start)
        samples.append(sample["ms"])
    window.key(0x74)
    wait_frame(window, case, apc.CLICKED, time.perf_counter())
    window.click(point)
    for key in "JK":
        window.key(ord(key))
    wait_frame(window, case, apc.TYPED, time.perf_counter())
    if trace.read_text(encoding="utf-8").count('stage="gui_controller_requested"') != 2:
        raise RuntimeError("Switching tabs recreated a controller")

    # Remove the second tab's page while the first is idle. Do not switch
    # back or force a snapshot to obtain the deletion notification.
    other = case / "second"
    for phase in (1, 2):
        (other / f"send-{phase}").touch()
        window.until(lambda: (other / f"reply-{phase}").exists(), f"hidden APC phase {phase}")
    window.until(lambda: any("CEF document removed" in line and "hidden=true" in line
                             for line in trace.read_text(encoding="utf-8").splitlines()),
                 "hidden document released")
    if not bounds(window.capture(), apc.TYPED):
        raise RuntimeError("Deleting the other page changed the active page")
    return samples


def trial(source, case, output, stage, *, prewarm=False, tabs=False):
    # Fresh pipe identity, matching the private desktop APC smoke test.
    if server.is_split(source):
        raise ValueError("Use the combined development binary, not a signed package")
    data = source.read_bytes()
    binary = stage / "laztty.exe"
    stage_conpty(binary.parent, binary_arch(data))
    install(binary, data + secrets.token_bytes(32))
    cef = source.with_name("cef").is_dir()
    if cef and not binary.with_name("cef").exists():
        shutil.copytree(source.with_name("cef"), binary.with_name("cef"))
    launch = [sys.executable, str(apc.ENTRY), "--fixture", str(case), "enabled"]
    warm_config = "window:{webviewPrewarm:true}," if prewarm else ""
    (case / "laztty.ts").write_text(
        'import {config,action,keymap} from "laztty";\n'
        f'{tab_config(launch, case) if tabs else ""}'
        'config({script:{timeLimit:1000},font:{family:"Consolas",size:12},'
        f'{warm_config}'
        f'shell:{{program:{json.dumps(launch, ensure_ascii=False)}}}}});\n', encoding="utf-8")
    (case / "send-0").touch()
    build = server.build_id(binary)
    with pane_input.session_server(binary, case, output, build, "bench") as (pid, desktop):
        trace = output / "startup.log"
        start_wall = time.time()
        start = time.perf_counter()
        window = PrivateWindow(binary, case, output / "client.log", None, desktop_name=desktop,
                               input_trace=trace, trace_filter="warn,laztty::webview_bootstrap=debug",
                               webview_profile_override=False)
        try:
            frame, page, visible = wait_frame(window, case, apc.PAGE, start)
            if cef:
                visible.update(startup_phases(window, stage, trace, start_wall, visible))
            apc.wait_record(window, case / "ready", "ConPTY child",
                            lambda pane: pane_input.require_children(pid, [pane]))
            window.until(lambda: (case / "reply-0").exists(), "APC reply")
            if json.loads((case / "reply-0").read_bytes()) != ["i=700,e=T;OK", "i=3,p=1;OK"]:
                raise RuntimeError("Unexpected query or mount reply")
            time.sleep(0.5)
            before = memory(window, case)
            left, top, right, bottom = page
            point = ((left + right) // 2, (top + bottom) // 2)
            start = time.perf_counter()
            window.click(point)
            changed, _, click = wait_frame(window, case, apc.CLICKED, start)
            frame.save(output / "visible.png")
            changed.save(output / "clicked.png")
            result = {"fixture_sha256": build, "client": window.size(), "dpi": window.dpi(),
                      "page": page, "click_point": point, "startup": visible, "click": click,
                      "before_click": before}
            if tabs:
                result["tab_switch_ms"] = check_tabs(window, case, trace, point)
        except BaseException:
            window.capture().save(output / "failure.png")
            raise
        finally:
            children = child_processes(window.pid)
            status = window.close()
            reap(children)
        if status != 0:
            raise RuntimeError(f"GUI exited with {status}")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--compare", type=Path, help="Alternate order on successive pairs")
    parser.add_argument("--repeat", type=int, default=3, help="Trials per binary")
    parser.add_argument("--tabs", action="store_true",
                        help="Check CEF tab reuse, input state and hidden deletion")
    parser.add_argument("--prewarm", action="store_true",
                        help="Enable CEF prewarm for the first binary only")
    parser.add_argument("--reuse-runtime", action="store_true",
                        help="Keep runtime files in place across fresh GUI processes per binary")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat must be positive")
    check(set_thread_dpi(ct.c_void_p(-4)))
    output = args.output.resolve()
    output.mkdir(parents=True)
    sources = [args.binary.resolve()]
    if args.compare:
        sources.append(args.compare.resolve())
    report = {"windows_build": sys.getwindowsversion().build, "fixture": server.sha256(apc.ENTRY),
              "binaries": [identity(path) for path in sources],
              "prewarm_first": args.prewarm, "reuse_runtime": args.reuse_runtime, "trials": []}
    for index in range(args.repeat):
        order = list(enumerate(sources))
        for label, source in reversed(order) if index % 2 else order:
            folder = output / f"{index}-{label}"
            folder.mkdir()
            with TemporaryDirectory(prefix="laztty-bench-") as case:
                stage = output / f"runtime-{label}" if args.reuse_runtime else Path(case) / "stage"
                record = trial(source, Path(case), folder, stage, prewarm=args.prewarm and label == 0,
                               tabs=args.tabs)
            report["trials"].append({"binary": label, **record})
            (output / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    for key in ("page", "dpi", "client"):
        if any(row[key] != report["trials"][0][key] for row in report["trials"]):
            raise RuntimeError(f"Trials have different {key} geometry")
    if [identity(path) for path in sources] != report["binaries"] or server.sha256(apc.ENTRY) != report["fixture"]:
        raise RuntimeError("Benchmark artifacts changed while measuring")
    for label, source in enumerate(sources):
        rows = [record for record in report["trials"] if record["binary"] == label]
        if args.tabs:
            print(source, "median tab switch ms", statistics.median(
                value for r in rows for value in r["tab_switch_ms"]))
        print(source, "median", {name: statistics.median(r[name][key] for r in rows)
                                 for name, key in [("startup", "ms"), ("click", "ms"),
                                                   ("before_click", "private_mib")]})


if __name__ == "__main__":
    main()
