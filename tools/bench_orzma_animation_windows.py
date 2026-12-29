# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil==7.2.2", "cbor2>=5.6,<6"]
# ///
"""Rotate fresh private-desktop GUI clients through one animated APC document.

CPU intervals have no PrintWindow sampling. The separate capture interval
counts distinct observed transitions (a lower bound, not monitor FPS). The
canvas also encodes its rAF callback count and timestamp to detect skips.
"""
import argparse
import base64
import ctypes as ct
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
from bench_orzma_windows import identity
from build_windows import binary_arch, install, stage_conpty
from distribution_desktop import fixture, pane_input, server, window as win
from distribution_desktop.orzma_geometry import complete_placements

ENTRY = Path(__file__).resolve()
HTML = b"""<!doctype html><style>
body{margin:0;background:rgb(20,173,147)}canvas{display:block;width:100vw;height:100vh}
</style><canvas width="800" height="500"></canvas><script>
const ctx=document.querySelector('canvas').getContext('2d');
let n=0, start;
function tick(t){
  start ??= t;
  ++n;
  ctx.fillStyle='hsl('+((n*3)%360)+'deg 65% 44%)';
  ctx.fillRect(0,0,800,500);
  ctx.fillStyle='white';
  ctx.fillRect(n*5%740,140,60,220);
  for(let i=0;i<40;i++){
    const bit=((i<20?n:Math.round(t-start))>>(i%20))&1;
    ctx.fillStyle=bit?'white':'black';ctx.fillRect(i*20,0,20,20);
    ctx.fillStyle=bit?'black':'white';ctx.fillRect(i*20,20,20,20);
  }
  requestAnimationFrame(tick);
}
addEventListener('click',()=>requestAnimationFrame(tick),{once:true});
</script>"""


def child(case):
    console = fixture.Console()
    read, _ = apc.raw_replies()
    fixture.mark_ready(case)
    payload = base64.b64encode(HTML).decode("ascii")
    console.send(f"{fixture.ESC}[?25l{fixture.ESC}[2J" + fixture.cup(3, 3)
                 + f"{fixture.ESC}_Oa=T,i=3,p=1,c=88,r=23,C=1,t=d;{payload}{fixture.ST}"
                 + fixture.mark(0, 0, apc.MARKERS[0], 4) + f"{fixture.ESC}[6n")
    if f"{fixture.ESC}_Oi=3,p=1;OK{fixture.ST}" not in read():
        raise RuntimeError("APC registration failed")
    (case / "registered").touch()
    while True:
        time.sleep(1)


def snapshot(window, case):
    group = {psutil.Process(window.pid), *win.child_processes(window.pid)} | win.private_webviews(case)
    result = {}
    for proc in group:
        try:
            cpu = proc.cpu_times()
            result[proc.pid] = {"name": proc.name(), "cpu_s": cpu.user + cpu.system,
                                "private": proc.memory_info().private}
        except psutil.NoSuchProcess:
            continue
    return result


def measure_cpu(window, case, seconds):
    before = snapshot(window, case)
    start = time.perf_counter()
    time.sleep(seconds)
    after = snapshot(window, case)
    wall = time.perf_counter() - start
    if before.keys() != after.keys():
        raise RuntimeError(f"Process tree changed during CPU measurement: {before} -> {after}")
    by_role = {}
    for pid, sample in after.items():
        role = "gui" if pid == window.pid else "browser"
        try:
            role = next((s[7:] for s in psutil.Process(pid).cmdline() if s.startswith("--type=")), role)
        except psutil.Error:
            role = "unknown"
        delta = sample["cpu_s"] - before[pid]["cpu_s"]
        by_role[role] = by_role.get(role, 0) + delta
    cpu = sum(by_role.values())
    return {"cpu_s": cpu, "cpu_s_by_role": by_role, "wall_s": wall, "cpu_cores": cpu / wall,
            "private_mib": sum(p["private"] for p in after.values()) / 2**20,
            "before": before, "after": after}


def counters(window, page, seconds):
    """Keep one DIB selected and read only the 80 marker pixels."""
    width, height = window.size()
    left, top, right, bottom = page
    offsets = [4 * ((top + round((bottom - top) * y / 500)) * width
                    + left + round((right - left) * (i + .5) / 40))
               for y in (10, 30) for i in range(40)]
    info = win.BitmapInfo(ct.sizeof(win.BitmapInfo), width, -height, 1, 32, 0)
    ptr = ct.c_void_p()
    dc = win.check(win.create_dc(None))
    samples = []
    try:
        bitmap = win.check(win.create_dib(dc, ct.byref(info), 0, ct.byref(ptr), None, 0))
        try:
            previous = win.check(win.select_object(dc, bitmap))
            try:
                pixels = (ct.c_ubyte * (width * height * 4)).from_address(ptr.value)
                start = time.perf_counter()
                while time.perf_counter() - start < seconds:
                    window.require_owner()
                    win.check(win.print_window(window.hwnd, dc, 3))
                    win.check(win.gdi_flush())
                    now = time.perf_counter()
                    bits = [pixels[i] > 127 for i in offsets]
                    if any(a == b for a, b in zip(bits[:40], bits[40:])):
                        raise RuntimeError("Missing or torn frame counter")
                    code = sum(bit << i for i, bit in enumerate(bits[:40]))
                    samples.append([now - start, code % 2**20, code >> 20])
            finally:
                win.select_object(dc, previous)
        finally:
            win.delete_object(bitmap)
    finally:
        win.delete_dc(dc)
    return samples


def cadence(samples):
    first, last = samples[0], samples[-1]
    wall = last[0] - first[0]
    pairs = list(zip(samples, samples[1:]))
    if last[2] <= first[2] or any(b[1] < a[1] for a, b in pairs):
        raise RuntimeError("Canvas stalled or moved backwards")
    return {"raf_hz": 1000 * (last[1] - first[1]) / (last[2] - first[2]),
            "counter_hz": (last[1] - first[1]) / wall,
            "observed_hz": sum(a[1] != b[1] for a, b in pairs) / wall,
            "capture_hz": len(pairs) / wall,
            "max_sample_gap_ms": 1000 * max(b[0] - a[0] for a, b in pairs)}


def hidden_tab(window, case, page, seconds):
    before = counters(window, page, .01)[-1]
    window.key(0x75)  # F6: return focus to the terminal.
    window.key(0x73)  # F4: open a tab without a page.
    window.until(lambda: (case / "blank").exists() and not win.bounds(window.capture(), apc.MARKERS[0]),
                 "blank second tab")
    time.sleep(2)
    # A missing terminal marker alone cannot detect an orphaned overlay.
    frame = window.capture()
    x, y, right, bottom = page
    if all((frame.getpixel((col, y + round((bottom - y) * .02)))[2] > 127) !=
           (frame.getpixel((col, y + round((bottom - y) * .06)))[2] > 127)
           for col in (x + round((right - x) * (i + .5) / 40) for i in range(40))):
        raise RuntimeError("Canvas counter remained visible in the blank tab")
    hidden = measure_cpu(window, case, seconds)
    window.key(0x74)
    window.until(lambda: win.bounds(window.capture(), apc.MARKERS[0]), "first tab")
    time.sleep(0.5)
    resumed = counters(window, page, 0.5)
    cadence(resumed)
    if resumed[0][1] <= before[1]:
        raise RuntimeError("Animation restarted instead of resuming")
    hidden["frames_across_switch"] = resumed[0][1] - before[1]
    return hidden


def run(source, case, folder, seconds, idle_delay, idle_seconds, hide):
    data = source.read_bytes()
    binary = case / "stage/laztty.exe"
    stage_conpty(binary.parent, binary_arch(data))
    install(binary, data + secrets.token_bytes(32))
    cef = source.with_name("cef").is_dir()
    if cef:
        shutil.copytree(source.with_name("cef"), binary.with_name("cef"))
    command = [sys.executable, str(ENTRY), "--child", str(case)]
    keys = ""
    if hide:
        blank = [sys.executable, "-c", "import time,pathlib,sys;pathlib.Path(sys.argv[1]).touch();time.sleep(120)",
                 str(case / "blank")]
        keys = (f'keymap.set("n","<F4>",action.newTab({{args:{json.dumps(blank)}}}));'
                'keymap.set("n","<F5>",action.activateTab(0));'
                'keymap.set("n","<F6>",action.releaseWebviewFocus());')
    (case / "laztty.ts").write_text(
        'import {config,action,keymap} from "laztty";\n'
        f'{keys}'
        'config({script:{timeLimit:1000},font:{family:"Consolas",size:12},'
        f'shell:{{program:{json.dumps(command, ensure_ascii=False)}}}}});\n', encoding="utf-8")
    build = server.build_id(binary)
    with pane_input.session_server(binary, case, folder, build, "animation") as (pid, desktop):
        trace = folder / "startup.log"
        window = win.PrivateWindow(binary, case, folder / "client.log", None, desktop_name=desktop,
                                   input_trace=trace, trace_filter="warn,laztty::webview_bootstrap=debug",
                                   webview_profile_override=False)
        try:
            def placement():
                frame = window.capture()
                pair = win.bounds(frame, apc.MARKERS[0]), win.bounds(frame, apc.PAGE)
                return complete_placements({"owner": pair}, (3, 3, 88, 23))

            apc.wait_record(window, case / "ready", "ConPTY child",
                            lambda pane: pane_input.require_children(pid, [pane]))
            window.until(lambda: (case / "registered").exists(), "APC registration")
            page = window.until(placement, "full 88x23 page", timeout=20)["owner"]
            if cef:
                win.cef_broker(window, case)
            elif not win.private_webviews(case):
                raise RuntimeError("Missing isolated WebView2 profile")
            # Allow Chromium's startup work to settle before measuring idle CPU.
            time.sleep(idle_delay)
            idle = measure_cpu(window, case, idle_seconds)
            x, y, right, bottom = page
            window.click(((x + right) // 2, (y + bottom) // 2))
            time.sleep(1)
            before = counters(window, page, .01)[-1]
            active = measure_cpu(window, case, seconds)
            after = counters(window, page, .01)[0]
            if after[1] <= before[1] or after[2] <= before[2]:
                raise RuntimeError("No animation during CPU interval")
            active["raf_hz"] = 1000 * (after[1] - before[1]) / (after[2] - before[2])
            samples = counters(window, page, seconds)
            log = trace.read_text(encoding="utf-8")
            shared = "CEF shared texture imported" in log
            if "CEF switching to software paint" in log or (shared and "CEF software paint imported" in log):
                raise RuntimeError("GPU fallback during trial, see startup.log")
            result = {"fixture_sha256": build, "page": page, "client": window.size(),
                      "backend": "shared" if shared else "bgra" if cef else "webview2",
                      "dpi": window.dpi(), "idle": idle, "active": active,
                      "sampled": cadence(samples), "samples": samples}
            window.capture().save(folder / "active.png")
            if hide:
                result["hidden"] = hidden_tab(window, case, page, seconds)
        except BaseException:
            window.capture().save(folder / "failure.png")
            raise
        finally:
            children = win.child_processes(window.pid)
            status = window.close()
            win.reap(children)
        if status != 0:
            raise RuntimeError(f"GUI exit {status}")
    return result


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--child":
        return child(Path(sys.argv[2]))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("binaries", nargs="+", type=Path)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--seconds", type=float, default=4)
    parser.add_argument("--hidden-tab", action="store_true",
                        help="Measure CPU with the animating page hidden and verify it resumes")
    parser.add_argument("--idle-delay", type=float, default=5)
    parser.add_argument("--idle-seconds", type=float, help="Defaults to --seconds")
    parser.add_argument("--expect", nargs="+", choices=("webview2", "bgra", "shared"),
                        help="Expected backend for each binary in argument order")
    args = parser.parse_args()
    if args.idle_seconds is None:
        args.idle_seconds = args.seconds
    if not 0 <= args.idle_delay <= 60 or not 1 <= args.idle_seconds <= 60:
        parser.error("Use a 0–60 second idle delay and a 1–60 second idle sample")
    if args.repeat < 1 or not 1 <= args.seconds <= 60:
        parser.error("Use positive repeats and 1–60 seconds per phase")
    win.check(win.set_thread_dpi(ct.c_void_p(-4)))
    output = args.output.resolve()
    output.mkdir(parents=True)
    sources = [path.resolve() for path in args.binaries]
    if args.expect and len(args.expect) != len(sources):
        parser.error("Specify one expected backend per binary")
    report = {"windows_build": sys.getwindowsversion().build, "fixture": server.sha256(ENTRY),
              "idle_delay": args.idle_delay, "binaries": [identity(path) for path in sources], "trials": []}
    for index in range(args.repeat):
        for step in range(len(sources)):
            label = (step + index) % len(sources)
            folder = output / f"{index}-{label}"
            folder.mkdir()
            with TemporaryDirectory(prefix="laztty-animation-") as case:
                result = run(sources[label], Path(case), folder, args.seconds,
                             args.idle_delay, args.idle_seconds, args.hidden_tab)
            if args.expect and result["backend"] != args.expect[label]:
                raise RuntimeError(f"Expected {args.expect[label]} for {sources[label]}, got {result['backend']}")
            report["trials"].append({"binary": label, **result})
            (output / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
            for key in ("page", "dpi", "client"):
                if result[key] != report["trials"][0][key]:
                    raise RuntimeError(f"Trials have different {key} geometry")
    if [identity(path) for path in sources] != report["binaries"] or server.sha256(ENTRY) != report["fixture"]:
        raise RuntimeError("Benchmark artifacts changed while measuring")
    for label, source in enumerate(sources):
        rows = [record for record in report["trials"] if record["binary"] == label]
        if args.hidden_tab:
            print(source, "hidden", {k: statistics.median(r["hidden"][k] for r in rows)
                                     for k in ("cpu_cores", "private_mib", "frames_across_switch")})
        for phase, keys in [("idle", ["cpu_cores", "private_mib"]),
                            ("active", ["cpu_cores", "private_mib", "raf_hz"]),
                            ("sampled", ["observed_hz", "capture_hz", "raf_hz"])]:
            print(source, phase, {k: round(statistics.median(r[phase][k] for r in rows), 2)
                                  for k in keys})


if __name__ == "__main__":
    main()
