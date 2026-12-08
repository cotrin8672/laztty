"""Measure Rust test feedback with a shared Cargo target directory."""

import argparse
import hashlib
from pathlib import Path
import statistics
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]


def measure(label, command):
    print(f"\n{label} - {' '.join(command)}", flush=True)
    start = time.perf_counter()
    result = subprocess.run(command, cwd=ROOT)
    elapsed = time.perf_counter() - start
    print(f"{label} wall {elapsed:.3f}s (exit {result.returncode})", flush=True)
    result.check_returncode()
    return elapsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--toolchain", help="Rustup toolchain, e.g. 1.100.1")
    parser.add_argument("--workspace", action="store_true", help="run all workspace test binaries")
    parser.add_argument("--filter", help="run test names containing this text")
    parser.add_argument("--offline", action="store_true", help="pass --offline to Cargo")
    parser.add_argument("--nextest", action="store_true", help="also measure installed cargo-nextest")
    parser.add_argument("--repeats", type=int, default=3, help="number of warm trials per runner")
    parser.add_argument("--test-threads", type=int, help="number of test threads for each runner")
    args = parser.parse_args()
    if args.repeats < 1 or (args.test_threads is not None and args.test_threads < 1):
        parser.error("--repeats and --test-threads must be positive")

    cargo = ["cargo"]
    if args.toolchain:
        cargo.append(f"+{args.toolchain}")
    scope = ["--workspace", "--tests"] if args.workspace else ["-p", "laztty-core", "--lib"]
    flags = ["--locked", *scope]
    if args.offline:
        flags.append("--offline")

    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    lock_digest = hashlib.sha256(lock.encode("utf-8")).hexdigest()
    print(f"HEAD {head}\nCargo.lock SHA-256 (LF) {lock_digest}", flush=True)
    subprocess.run([*cargo, "-Vv"], cwd=ROOT, check=True)

    test = [*cargo, "test", *flags]
    runners = {"cargo test": [*test, "--", "--quiet"]}
    if args.test_threads:
        runners["cargo test"].extend(["--test-threads", str(args.test_threads)])
    if args.nextest:
        subprocess.run([*cargo, "nextest", "--version"], cwd=ROOT, check=True)
        nextest = [*cargo, "nextest", "run", *flags, "--status-level", "fail"]
        if args.test_threads:
            nextest.extend(["--test-threads", str(args.test_threads)])
        runners["nextest"] = nextest
    if args.filter:
        for runner in runners.values():
            runner.append(args.filter)

    measure("Initial build", [*test, "--no-run", "--timings"])
    measure("Warm build check", [*test, "--no-run"])

    samples = {name: [] for name in runners}
    for trial in range(args.repeats):
        order = list(runners) if trial % 2 == 0 else reversed(runners)
        for name in order:
            samples[name].append(measure(f"{name} trial {trial + 1}", runners[name]))

    for name, timings in samples.items():
        values = ", ".join(f"{sample:.3f}" for sample in timings)
        print(f"{name} wall median {statistics.median(timings):.3f}s (trials {values})")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
