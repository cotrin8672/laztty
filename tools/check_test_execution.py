"""Verify the default workspace test run against libtest's compiled test lists."""

import json
from pathlib import Path
import re
import subprocess
import sys

CARGO = ["cargo", "+stable", "test", "--locked", "--workspace", "--color", "never"]
REPORT = Path("target/quality/test-execution.json")

HEADER = re.compile(r"Running .+ \(.+\)|Doc-tests \S+")
LIST_SUMMARY = re.compile(r"(\d+) tests?, 0 benchmarks?")
RESULT = re.compile(r"test (.+?)(?: - should panic)? \.\.\. (ok|ignored)(?:, .*)?")
SUMMARY = re.compile(
    r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; 0 measured; 0 filtered out;.*"
)


def parse(lines, listing):
    targets = {}
    tests = None
    complete = True
    for raw in lines:
        line = raw.strip()
        if HEADER.fullmatch(line):
            if not complete:
                raise ValueError(f"{target}: missing summary")
            if line in targets:
                raise ValueError(f"duplicate target: {line}")
            target = line
            tests = targets[target] = {}
            complete = False
            start = 0
            ignored = 0
        elif tests is not None:
            if match := (LIST_SUMMARY if listing else SUMMARY).fullmatch(line):
                # Rustdoc can run multiple groups under one Doc-tests heading.
                if complete and not target.startswith("Doc-tests "):
                    raise ValueError(f"{target}: duplicate summary")
                counts = tuple(map(int, match.groups()))
                actual = len(tests) - start
                if sum(counts) != actual or (not listing and counts[1] != ignored):
                    raise ValueError(f"{target}: {actual} records ({ignored} ignored) vs {line}")
                complete = True
                start = len(tests)
                ignored = 0
                continue
            elif line.startswith("test result:"):
                raise ValueError(f"{target}: unsuccessful or filtered run: {line}")
            elif listing and line.endswith(": test"):
                name, status = line.removesuffix(": test"), "listed"
            elif not listing and (match := RESULT.fullmatch(line)):
                name, status = match.groups()
                # rustdoc adds this marker when running, but not when listing.
                if target.startswith("Doc-tests "):
                    name = name.removesuffix(" - compile fail")
            else:
                continue
            if name in tests:
                raise ValueError(f"{target}: duplicate test {name}")
            tests[name] = status
            ignored += status == "ignored"
            complete = False
    if not complete:
        raise ValueError(f"{target}: missing summary")
    return targets


def verify(listed, ignored, results):
    for label, actual in (("ignored list", ignored), ("execution", results)):
        if diff := listed.keys() ^ actual.keys():
            raise ValueError(f"{label}: inconsistent targets {sorted(diff)}")
    passed = skipped = 0
    for target, names in listed.items():
        if extra := ignored[target].keys() - names.keys():
            raise ValueError(f"{target}: unknown ignored tests {sorted(extra)}")
        if diff := names.keys() ^ results[target].keys():
            raise ValueError(f"{target}: inconsistent tests {sorted(diff)}")
        for name, status in results[target].items():
            expected = "ignored" if name in ignored[target] else "ok"
            if status != expected:
                raise ValueError(f"{target}: {name} expected {expected}, got {status}")
            passed += status == "ok"
            skipped += status == "ignored"
    if not passed:
        raise ValueError("no normal tests executed")
    return {"passed": passed, "ignored": skipped, "targets": results}


def cargo(*args):
    command = [*CARGO, *args]
    print(" ".join(command), flush=True)
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          encoding="utf-8", errors="replace") as process:
        lines = []
        for line in process.stdout:
            print(line, end="", flush=True)
            lines.append(line)
        if process.wait():
            raise ValueError(f"{' '.join(command)} exited with {process.returncode}")
    return parse(lines, listing=bool(args))


def main():
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    try:
        report = verify(cargo("--", "--list"), cargo("--", "--list", "--ignored"), cargo())
        print(f"Verified {report['passed']} passed, {report['ignored']} ignored")
    except (OSError, ValueError) as error:
        report = {"error": str(error)}
        print(error, file=sys.stderr)
    REPORT.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int("error" in report)


if __name__ == "__main__":
    sys.exit(main())
