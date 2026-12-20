"""Run the same checkout's desktop benchmark against two isolated release builds."""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
from tempfile import TemporaryDirectory

import psutil

from tools.check_session_protocol_windows import Wire, endpoint


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def measure(root, binary, output, lines):
    if os.name != "nt" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("The desktop benchmark is only authorized on a disposable Windows runner")
    env = {key: value for key, value in os.environ.items()
           if not key.upper().startswith(("LAZTTY_", "WEBVIEW2_"))}
    build = digest(binary)
    with TemporaryDirectory(prefix="orzma-bench-profile-") as temp:
        case = Path(temp)
        for key in ("APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME"):
            directory = case / key
            directory.mkdir()
            env[key] = str(directory)
        with output.with_suffix(".server.log").open("w", encoding="utf-8") as log:
            server = subprocess.Popen([str(binary), "__session-server"], cwd=case, env=env,
                                      stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                                      creationflags=subprocess.DETACHED_PROCESS)
            try:
                with closing(Wire(endpoint(build), {server.pid})) as wire:
                    wire.handshake(build)
                    process = psutil.Process(server.pid)
                    before = process.cpu_times()
                    subprocess.run([
                        sys.executable, str(root / "tools/bench_windows.py"),
                        "--interactive", "--hosts", "laztty", "--rounds", "1", "--lines", str(lines),
                        "--laztty", str(binary), "--json", str(output),
                    ], cwd=case, env=env, check=True, timeout=120,
                        stdin=subprocess.DEVNULL)
                    end = process.cpu_times()
                    [row] = json.loads(output.read_text(encoding="utf-8"))
                    if row["lines"] != lines or row["grid"] != "100x30" or len(row["key_samples_ms"]) != 8:
                        raise RuntimeError(f"Unexpected benchmark workload: {row}")
                    row["paired_runner_server_cpu_ms"] = (
                        (end.user + end.system) - (before.user + before.system)
                    ) * 1000
                    row["exe_sha256"] = build
                    return row
            finally:
                if server.poll() is None:
                    server.terminate()
                    server.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", required=True, type=Path)
    parser.add_argument("--after", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    cases = {"before": args.before.resolve(), "after": args.after.resolve()}
    if digest(cases["before"]) == digest(cases["after"]):
        raise RuntimeError("Benchmark comparison executables are identical")
    native_names = ["conpty.dll", "OpenConsole.exe"]
    hashes = {k: {name: digest(exe.parent / name) for name in native_names} for k, exe in cases.items()}
    if hashes["before"] != hashes["after"]:
        raise RuntimeError(f"Different runtime binaries: {hashes}")
    metrics = ("startup_visible_ms", "write_ms", "burst_visible_ms", "host_cpu_ms",
               "host_working_set_mib", "key_visible_ms", "paired_runner_server_cpu_ms")
    all_pairs = {}
    report = {}
    for ilines, lines in enumerate((10_000, 50_000)):
        for label in list(cases)[::(-1 if ilines else 1)]:
            measure(root, cases[label], out / f"{lines}-warmup-{label}.json", lines)
        pairs = []
        for round in range(6):
            order = list(cases)[::(-1 if (round + ilines) % 2 else 1)]
            pair = {label: measure(root, cases[label], out / f"{lines}-pair{round+1}-{label}.json", lines)
                    for label in order}
            pairs.append(dict(order=order, **pair))
        all_pairs[str(lines)] = pairs
        report[str(lines)] = {
            key: {
                **{k: statistics.median(row[k][key] for row in pairs) for k in cases},
                "paired_deltas": [row["after"][key] - row["before"][key] for row in pairs],
            }
            for key in metrics
        }
    value = {"runtime_sha256": hashes["before"], "pairs": all_pairs, "metrics": report}
    (out / "report.json").write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2), flush=True)


if __name__ == "__main__":
    main()
