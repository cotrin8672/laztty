"""Observe the existing Cargo coverage run without changing what it tests."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from threading import Event, Lock, Thread
from time import monotonic


START = re.compile(r"Running unittests .* \((.+laztty_core-[0-9a-f]+(?:\.exe)?)\)")
COUNT = re.compile(r"running (\d+) tests?")
SLOW = re.compile(r"test (.+) has been running for over (\d+) seconds")
FINISH = re.compile(r"test (.+) \.\.\. (ok|FAILED|ignored)")
SUMMARY = re.compile(r"test result: (ok|FAILED)\. .*finished in (\d+(?:\.\d+)?)s")

# The process fields are accumulating raw counters, not per-second rates.
PROBE = r"""
$ErrorActionPreference = 'Stop'
$process = @(Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "Name LIKE 'laztty_core-%' OR Name = 'MsMpEng'" |
    Sort-Object IDProcess | Select-Object -First 4 Name, IDProcess, PercentProcessorTime,
    IOReadBytesPersec, IOWriteBytesPersec, WorkingSet)
$cpu = Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name = '_Total'"
$disk = Get-CimInstance Win32_PerfFormattedData_PerfDisk_PhysicalDisk -Filter "Name = '_Total'"
@{ process = $process; cpu_percent = $cpu.PercentProcessorTime;
   disk_queue = $disk.CurrentDiskQueueLength; disk_bytes_per_second = $disk.DiskBytesPersec } |
    ConvertTo-Json -Compress -Depth 3
"""


def host_sample():
    result = subprocess.run(
        ["pwsh", "-NoProfile", "-NonInteractive", "-Command", PROBE],
        capture_output=True, timeout=5, check=True,
    )
    return json.loads(result.stdout)


def sample_slow_run(stop, collect, emit, *, interval=60, limit=12):
    for _ in range(limit):
        if stop.wait(interval):
            return
        try:
            counters = collect()
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            if not stop.is_set():
                emit("host-sample-unavailable", reason=type(error).__name__)
            return
        if stop.is_set():
            return
        emit("host-sample", counters=counters)


class Trace:
    def __init__(self, path, echo, *, sample=None, clock=monotonic):
        self.path = path
        self.echo = echo
        self.collect = sample
        self.clock = clock
        self.origin = clock()
        self.lock = Lock()
        self.stop = Event()
        self.monitor = None
        self.binary = None
        self.start = None
        self.slow = {}
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            self.path.write_text("", encoding="utf-8")
        except OSError:
            self.path = None
            self.forward(b"[coverage-timing] could not open diagnostic file\n")
        profile = Path(os.environ.get("LLVM_PROFILE_FILE", "")).name
        flags = os.environ.get("CARGO_ENCODED_RUSTFLAGS", os.environ.get("RUSTFLAGS", ""))
        self.record("coverage-config", profile=profile, test_threads=os.environ.get("RUST_TEST_THREADS"),
                    rustflags_sha256=hashlib.sha256(flags.encode()).hexdigest())

    def forward(self, raw):
        with self.lock:
            self.echo(raw)

    def record(self, kind, **fields):
        data = dict(kind=kind, since_cargo_start_s=round(self.clock() - self.origin, 3), **fields)
        if self.start is not None:
            data["since_core_start_s"] = round(self.clock() - self.start, 3)
        line = json.dumps(data, ensure_ascii=True, separators=(",", ":")) + "\n"
        with self.lock:
            if self.path is not None:
                try:
                    with self.path.open("a", encoding="utf-8") as stream:
                        stream.write(line)
                except OSError:
                    self.path = None
                    self.echo(b"[coverage-timing] diagnostic file is no longer writable\n")
            # The job log keeps evidence even if Actions cancels artifact upload.
            if kind in {"host-sample", "host-sample-unavailable", "core-result"}:
                self.echo(b"[coverage-timing] " + line.encode())

    def line(self, raw):
        line = raw.decode("utf-8", errors="replace").strip()
        if self.start is None:
            if match := START.fullmatch(line):
                self.binary = Path(match[1])
                self.start = self.clock()
                self.record("core-start", binary=self.binary.name)
                if self.collect is not None:
                    self.monitor = Thread(target=sample_slow_run,
                                          args=(self.stop, self.collect, self.record), daemon=True)
                    self.monitor.start()
            return
        if self.stop.is_set():
            return
        if match := COUNT.fullmatch(line):
            self.record("core-count", count=int(match[1]))
        elif match := SLOW.fullmatch(line):
            self.slow.setdefault(match[1], self.clock())
            self.record("core-test-slow", test=match[1], libtest_min_s=int(match[2]))
        elif (match := FINISH.fullmatch(line)) and match[1] in self.slow:
            self.record("core-test-after-notice", test=match[1], result=match[2],
                        since_first_notice_s=round(self.clock() - self.slow.pop(match[1]), 3))
        elif match := SUMMARY.fullmatch(line):
            self.stop.set()
            self.record("core-result", result=match[1], libtest_wall_s=float(match[2]))

    def finish(self, code):
        self.stop.set()
        if self.monitor is not None:
            self.monitor.join()
        digest = None
        if self.binary and os.environ.get("CARGO_TARGET_DIR"):
            try:
                target = Path(os.environ["CARGO_TARGET_DIR"]).resolve()
                binary = self.binary.resolve()
                if binary.is_relative_to(target):
                    with binary.open("rb") as stream:
                        digest = hashlib.file_digest(stream, "sha256").hexdigest()
            except OSError:
                pass
        self.record("cargo-exit", exit_code=code, core_sha256=digest, still_announced=sorted(self.slow))


def run(command, path):
    def echo(raw):
        sys.stdout.buffer.write(raw)
        sys.stdout.buffer.flush()

    trace = Trace(path, echo, sample=host_sample if os.name == "nt" else None)
    child = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    code = None
    try:
        with child.stdout:
            for raw in child.stdout:
                trace.forward(raw)
                trace.line(raw)
        code = child.wait()
    finally:
        trace.finish(code)
    return code if code >= 0 else 128 - code


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("missing command")
    return run(command, args.out)


if __name__ == "__main__":
    sys.exit(main())
