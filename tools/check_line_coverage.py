"""Report LLVM line coverage against laztty's 80% goal and enforce measured floors."""

import argparse
import json
import os
from pathlib import Path
import re


GOAL = 80
# Hundredths of a percent. Raise a floor after validating the new baseline in CI.
FLOORS = {"core": 8000, "host": 3440, "workspace": None}


def line_counts(report, scope):
    entries = report["data"]
    if len(entries) != 1:
        raise ValueError("expected one merged llvm-cov report")
    packages = {"core": {"session", "terminal-core"}, "host": {"laztty"}}
    covered = total = 0
    for entry in entries[0]["files"]:
        source = re.search(r"(?:^|/)crates/([^/]+)/src/", entry["filename"].replace("\\", "/"))
        if not source or (scope in packages and source[1] not in packages[scope]):
            continue
        lines = entry["summary"]["lines"]
        if not 0 <= lines["covered"] <= lines["count"]:
            raise ValueError(f"invalid coverage counts for {entry['filename']}")
        covered += lines["covered"]
        total += lines["count"]
    if not total:
        raise ValueError(f"no measured lines for {scope}")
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
    if floor is not None:
        message += f" Required minimum: {floor / 100:.2f}%."
    print(message)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a", encoding="utf-8") as stream:
            stream.write(message + "\n\n")
    if floor is not None and covered * 10000 < total * floor:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
