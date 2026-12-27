"""Measure completed PR restores, independent of the current build verdict."""

from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from io import BytesIO
import re
from statistics import median
import subprocess
from zipfile import BadZipFile, ZipFile
from zlib import error as CompressionError

ERRORS = (OSError, ValueError, KeyError, TypeError, EOFError, BadZipFile, CompressionError,
          RuntimeError, subprocess.SubprocessError)
# Match only Cargo archives. The same jobs also restore native Ghostty and CLI tools.
PREFIXES = {
    "windows-cargo-sources-": "windows.sources",
    "windows-cargo-build-v3-X64-debug-": "windows.debug",
    "windows-cargo-build-v3-X64-distribution-": "windows.distribution",
    "windows-cargo-build-v3-X64-windows-workspace-": "windows.coverage",
    "v0-rust-linux-core-coverage-": "linux.coverage",
    "v0-rust-linux-miri-": "linux.miri",
    "v0-rust-linux-cargo-deny-sources-": "linux.sources",
    "v0-rust-linux-test-timing-sources-": "linux.sources",
    "v0-rust-linux-corpus-": "linux.corpus",
    "v0-rust-scroll-mutation-": "linux.mutation",
    "v0-rust-extended-mutation-": "linux.mutation",
    "v0-rust-orzma-mutation-": "linux.mutation",
}


def group(key):
    return next((name for prefix, name in PREFIXES.items() if key.startswith(prefix)), None)


def restores(lines, job=""):
    """Only count confirmed restores or explicit misses, never an interrupted download."""
    pending = None
    rust_key = False
    linux = None
    for line in lines:
        stamp, _, message = line.partition(" ")
        message = message.strip()
        if rust_key:
            linux = group(message)
            if linux == "linux.sources" and "loom-and-fuzz" in job:
                linux = "linux.corpus"
            if linux == "linux.mutation":
                if "Orzma changed-line mutations" in job:
                    linux = "linux.orzma"
                elif "extended-mutations" in job:
                    linux = "linux.extended"
        rust_key = message == "Cache Key:"
        if message.startswith("Cache not found for input keys: ") or message == "No cache found.":
            name = linux if message == "No cache found." else group(message.split(": ", 1)[1])
            if name:
                yield name, "miss", None
            pending = linux = None
        elif message.startswith(("Cache hit for: ", "Cache hit for restore-key: ")):
            key = message.split(": ", 1)[1]
            name = linux if key.startswith("v0-rust-") else group(key)
            state = "partial" if "restore-key:" in message else "exact"
            pending = (name, state, stamp) if name else None
        elif pending and message == "Cache restored successfully":
            name, state, start = pending
            seconds = (datetime.fromisoformat(stamp) - datetime.fromisoformat(start)).total_seconds()
            if seconds >= 0:
                yield name, state, round(seconds, 3)
            pending = linux = None


def archive_rows(data):
    with ZipFile(BytesIO(data)) as archive:
        remaining = 64 << 20
        for item in archive.infolist():
            # The ZIP also contains the same logs broken down into individual steps.
            if not re.fullmatch(r"\d+_[^/]+\.txt", item.filename):
                continue
            remaining -= item.file_size
            if remaining < 0:
                raise ValueError("Oversized Actions log")
            with archive.open(item) as stream:
                yield from restores((line.decode("utf-8-sig", "replace") for line in stream), item.filename)


def summarize(rows):
    groups = defaultdict(list)
    for name, result, seconds in rows:
        groups[name].append((result, seconds))
    summary = {}
    for name, samples in sorted(groups.items()):
        hits = [s for _, s in samples if s is not None]
        counts = {key: sum(status == key for status, _ in samples) for key in ("exact", "partial", "miss")}
        summary[name] = {**counts, "median_s": round(median(hits), 2) if hits else None}
    return summary


def cache_history(actions, api):
    """Fetch a small independent sample. Keep raw job output out of published artifacts."""
    def sample(run):
        try:
            rows = list(archive_rows(api(f"{actions}/runs/{run}/logs", binary=True)))
            return run, rows or None
        except ERRORS:
            return run, None

    def usage():
        try:
            return {"bytes": api(f"{actions}/cache/usage")["active_caches_size_in_bytes"]}
        except ERRORS:
            return {}

    with ThreadPoolExecutor(max_workers=6) as pool:
        size = pool.submit(usage)
        try:
            recent = api(f"{actions}/workflows/windows.yml/runs?event=pull_request&status=completed&per_page=20")
            ids = [r["id"] for r in recent["workflow_runs"]
                   if r["run_attempt"] == 1 and r["conclusion"] in ("success", "failure")][:5]
        except ERRORS:
            return size.result()
        samples = dict(pool.map(sample, ids))
    return {
        **size.result(),
        "runs": [run for run, rows in samples.items() if rows],
        "unavailable": [run for run, rows in samples.items() if not rows],
        "groups": summarize(row for rows in samples.values() if rows for row in rows),
    }
