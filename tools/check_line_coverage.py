"""Report LLVM line coverage against laztty's 80% goal and enforce measured floors."""

import argparse
import json
import os
from pathlib import Path
import re


GOAL = 80
# Hundredths of a percent. Raise a floor after validating the new baseline in CI.
FLOORS = {"core": 8500, "host": 6100, "workspace": 7100}
CORE = {"ghostty", "session", "session-wire", "terminal-api", "terminal-core", "terminal-display", "window-geometry"}
HOST = {"laztty"}
EXPECTED = {
    "core": CORE,
    "host": HOST,
    "workspace": CORE | HOST | {"surface-ipc", "terminal-render", "win-ipc"},
}


def is_test_path(rel):
    name = rel.rsplit("/", 1)[-1]
    return ("/tests/" in rel or "/test_support/" in rel or name in ("tests.rs", "test_support.rs")
            or name.endswith(("_test.rs", "_tests.rs")))


def line_counts(report, scope):
    entries = report["data"]
    if len(entries) != 1:
        raise ValueError("expected one merged llvm-cov report")
    measured = set()
    covered = total = 0
    for entry in entries[0]["files"]:
        source = re.search(r"(?:^|/)crates/([^/]+)/src/", entry["filename"].replace("\\", "/"))
        if not source or (scope != "workspace" and source[1] not in EXPECTED[scope]):
            continue
        lines = entry["summary"]["lines"]
        if not 0 <= lines["covered"] <= lines["count"]:
            raise ValueError(f"invalid coverage counts for {entry['filename']}")
        if lines["count"]:
            measured.add(source[1])
        covered += lines["covered"]
        total += lines["count"]
    if missing := EXPECTED[scope] - measured:
        raise ValueError(f"no measured lines for {scope} crates: {', '.join(sorted(missing))}")
    return covered, total


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scope", choices=FLOORS)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    covered, total = line_counts(json.loads(args.report.read_text(encoding="utf-8")), args.scope)
    floor = FLOORS[args.scope]
    goal_status = "met" if covered * 100 >= total * GOAL else "below target"
    message = (f"{args.scope}: {covered}/{total} lines covered ({100 * covered / total:.2f}%). "
               f"Target {GOAL}% ({goal_status}).")
    message += f" Required minimum: {floor / 100:.2f}%."
    print(message)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a", encoding="utf-8") as stream:
            stream.write(message + "\n\n")
    if covered * 10000 < total * floor:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
