# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Rotate release history probes and record every first and post-output search."""

import argparse
import hashlib
import json
from pathlib import Path
import platform
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FIXTURE_ID = "japanese-cjk-log-v1"


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def fields(line):
    return dict(part.split("=", 1) for part in line.split())


def run(path, flag, registered):
    process = subprocess.run([path, flag], capture_output=True, encoding="utf-8", timeout=90)
    if process.returncode:
        raise RuntimeError(f"{path} {flag} failed:\n{process.stdout}{process.stderr}")

    ready, *rows = map(fields, process.stdout.splitlines())
    assert len(rows) == 8, (path, flag, rows)
    assert all(row["registered"] == str(registered).lower() for row in (ready, *rows))
    samples = []
    for trial, row in enumerate(rows):
        assert int(row["trial"]) == trial
        assert row["condition"] == ("first" if trial == 0 else "after_output")
        samples.append({
            "trial": trial,
            "condition": row["condition"],
            "hits": int(row["hits"]),
            "search_ms": float(row["search_ms"]),
            "copy_start_ms": float(row["copy_start_ms"]),
            "copy_motion_ms": float(row["copy_motion_ms"]),
        })

    if process.stderr:
        return dict(ready_ms=float(ready["ready_ms"]), samples=samples, stderr=process.stderr)
    return dict(ready_ms=float(ready["ready_ms"]), samples=samples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probes", nargs="*", metavar="LABEL=EXE",
                        help="defaults to the working tree's release history_probe example")
    parser.add_argument("--alacritty", metavar="LABEL", help="older probe whose ordinary pane uses Alacritty")
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--json", type=Path, required=True)
    args = parser.parse_args()

    suffix = ".exe" if platform.system() == "Windows" else ""
    current = ROOT / "target/release/examples" / f"history_probe{suffix}"
    probes = {}
    for specification in args.probes or [f"current={current}"]:
        label, separator, filename = specification.partition("=")
        path = Path(filename).resolve()
        if not separator or not label or label in probes or not path.is_file():
            parser.error(f"expected a unique LABEL and an executable file: {specification}")
        probes[label] = path
    if args.rounds < 1 or (args.alacritty is not None and args.alacritty not in probes):
        parser.error("rounds must be positive and the Alacritty label must refer to a probe")
    if args.json.exists():
        parser.error(f"output already exists: {args.json}")
    fingerprints = {label: {"path": str(path), "sha256": sha256(path)} for label, path in probes.items()}
    if len({probe["sha256"] for probe in fingerprints.values()}) != len(probes):
        parser.error("comparison labels must have different executable hashes")

    fixtures = json.loads((ROOT / "docs/measurements/vt-engines.json").read_text(encoding="utf-8"))["fixtures"]
    expected = next(fixture for fixture in fixtures if fixture["id"] == FIXTURE_ID)
    with tempfile.TemporaryDirectory() as directory:
        for index, path in enumerate(probes.values()):
            fixture = Path(directory) / f"trace-{index}.vt"
            subprocess.run([path, "--write-fixture", fixture], timeout=15, check=True)
            if fixture.stat().st_size != expected["bytes"] or sha256(fixture) != expected["sha256"]:
                raise RuntimeError(f"{path} generated a different {FIXTURE_ID} trace")

    output = {
        "os": platform.platform(),
        "processor": platform.processor(),
        "fixture": {key: expected[key] for key in ("id", "bytes", "sha256")},
        "rounds": args.rounds,
        "alacritty_probe": args.alacritty,
        "probes": fingerprints,
        "runs": [],
    }
    labels = list(probes)
    for index in range(args.rounds):
        start = (index // 2) % len(labels)
        order = labels[start:] + labels[:start]
        registration_order = (False, True)
        if index % 2:
            order.reverse()
            registration_order = (True, False)
        for label in order:
            for registered in registration_order:
                flag = "--registered" if registered else "--ordinary"
                if not registered and label == args.alacritty:
                    flag = "--ordinary-alacritty"
                output["runs"].append(dict(
                    round=index + 1, probe=label, registered=registered,
                    **run(probes[label], flag, registered),
                ))

    for label, path in probes.items():
        if sha256(path) != output["probes"][label]["sha256"]:
            raise RuntimeError(f"probe changed during measurement: {path}")
    args.json.parent.mkdir(parents=True, exist_ok=True)
    with args.json.open("x", encoding="utf-8") as file:
        json.dump(output, file, indent=2)
        file.write("\n")
    print(args.json)


if __name__ == "__main__":
    main()
