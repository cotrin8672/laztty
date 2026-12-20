"""Report changed executable Rust lines from the Windows workspace LCOV export."""

import argparse
from difflib import SequenceMatcher
from functools import cache
import json
import os
from pathlib import Path
import re
import subprocess

from check_line_coverage import FLOORS, GOAL, is_test_path
from quality_complexity import moved_functions, scan_test_regions


# A single line changes the percentage by more than 20 points below five lines.
# Keep those diffs visible, but enforce the floor on larger changes per crate.
MIN_LINES = 5
CHANGE_FLOORS = {"laztty": FLOORS["host"] // 100, "terminal-render": 71}


def evaluate(report):
    """Do not let covered code in one crate compensate for untested changes in another."""
    totals = {}
    failures = []
    if report["status"] == "unavailable":
        failures.append("Missing comparison base")
    for row in report["files"]:
        path = row["path"]
        if row["status"] == "unmeasured":
            failures.append(f"{path}: no LCOV measurement")
        crate = path.split("/")[1]
        group = totals.setdefault(crate, {"covered": 0, "total": 0, "minimum": CHANGE_FLOORS.get(crate, GOAL)})
        group["covered"] += row["covered"]
        group["total"] += row["total"]
    for crate, group in totals.items():
        covered, total, minimum = group["covered"], group["total"], group["minimum"]
        group["required"] = total >= MIN_LINES
        if group["required"] and covered * 100 < minimum * total:
            failures.append(f"crates/{crate}: {covered}/{total} changed lines covered, need {minimum}%")
    return {"crates": totals, "failures": failures}


def git(*args):
    return subprocess.check_output(["git", "-c", "core.quotePath=false", *args], encoding="utf-8")


def changed_lines(base, head, root=Path(".")):
    # Compare the tested merge tree directly with the event's base tree.
    diff = git("diff", "--no-color", "--no-ext-diff", "--no-textconv", "--find-renames",
               "--dst-prefix=b/", "--unified=0", base, head, "--", ":(glob)crates/*/src/**/*.rs")
    changes = {}
    path = None
    for line in diff.split("\n"):
        if line.startswith("diff --git "):
            path = None
        elif path is None and line.startswith("+++ b/"):
            path = line[6:].rstrip("\t")
        elif path and (hunk := re.match(r"@@ -[\d,]+ \+(\d+)(?:,(\d+))? @@", line)):
            start, count = int(hunk[1]), int(hunk[2] or 1)
            if count and not is_test_path(path):
                changes.setdefault(path, set()).update(range(start, start + count))
    if not changes:
        return changes

    # LLVM can instrument tests reached through #[cfg(test)] mod regression;
    # their execution says nothing about the product lines exercised by the PR.
    test_files, regions = scan_test_regions(root)
    product = {}
    for path, lines in changes.items():
        source = (root / path).resolve()
        if source in test_files:
            continue
        for start, end in regions.get(source, []):
            lines.difference_update(range(start, end + 1))
        if lines:
            product[path] = lines
    return product


def exclude_moves(changes, base, head, old, new):
    """Subtract only identical lines within a matched function, using HEAD coordinates."""
    @cache
    def source(commit, path):
        return git("show", f"{commit}:{path}").split("\n")

    def body(commit, key, entry):
        lines = source(commit, key.partition("::")[0])
        start, end = entry["line"], entry["end_line"]
        if not 1 <= start <= end <= len(lines):
            raise ValueError(f"Invalid function range for {key} at {commit}")
        return lines[start - 1:end]

    excluded = {}
    for key, previous in moved_functions(new, old).items():
        path = key.partition("::")[0]
        if path not in changes:
            continue
        before = body(base, previous, old[previous])
        after = body(head, key, new[key])
        start = new[key]["line"]
        added = changes[path]
        count = len(added)
        for block in SequenceMatcher(None, before, after, autojunk=False).get_matching_blocks():
            added.difference_update(range(start + block.b, start + block.b + block.size))
        if count > len(added):
            excluded[key] = {"from": previous, "lines": count - len(added)}
        if not added:
            del changes[path]
    return excluded


def read_lcov(lines):
    files = {}
    current = None
    for line in lines:
        if line.startswith("SF:"):
            source = re.search(r"(?:^|/)(crates/[^/]+/src/.+\.rs)$", line[3:].rstrip().replace("\\", "/"))
            current = files.setdefault(source[1], {}) if source else None
        elif line.startswith("DA:") and current is not None:
            number, hits, *_ = line[3:].split(",")
            number = int(number)
            current[number] = int(hits) > 0 or current.get(number, False)
        elif line.startswith("end_of_record"):
            current = None
    return files


def ranges(numbers):
    result = []
    start = end = None
    for number in sorted(numbers):
        if end is None or number != end + 1:
            start = number
            result.append(str(start))
        else:
            result[-1] = f"{start}-{number}"
        end = number
    return result


# This is a deliberately small grammar, not a Rust parser. A whole file
# must match. Unknown attributes (including derives), generic/inline bodies,
# macro calls and const function initializers stay unmeasured.
INTEGER = r"(?:0[xX][0-9A-Fa-f_]+|[0-9][0-9_]*)"
INTEGER_PRODUCT = rf"{INTEGER}(?:\s*\*\s*{INTEGER})*"
INTEGER_ARRAY = rf"\[\s*u(?:8|16|32|64|128|size)\s*;\s*[0-9]+\s*\]\s*=\s*\[\s*(?:{INTEGER}\s*(?:,\s*{INTEGER}\s*)*,?\s*)?\]"
SAFETY_LINT = re.compile(r"^#!\[forbid\(unsafe_code\)\]\s*")
CFG = r'(?:#\[cfg\((?:\w+|any\(test,\s*feature\s*=\s*"[\w-]+"\))\)\]\s*)*'
VISIBILITY = r"(?:pub(?:\((?:crate|super|self)\))?\s+)?"
IDENT = r"[A-Za-z_][A-Za-z_0-9]*"
TYPE_PATH = rf"(?:::)?{IDENT}(?:::{IDENT})*"


def comma_list(item):
    return rf"\s*(?:{item}(?:\s*,\s*{item})*\s*,?\s*)?"


TYPE = rf"(?:{TYPE_PATH}|\({comma_list(TYPE_PATH)}\))"
FIELD = rf"{VISIBILITY}{IDENT}\s*:\s*{TYPE}"
RECORD_FIELDS = rf"\{{{comma_list(FIELD)}\}}"
TUPLE_FIELDS = rf"\({comma_list(VISIBILITY + TYPE)}\)"
VARIANT = rf"{IDENT}(?:\s*(?:{RECORD_FIELDS}|{TUPLE_FIELDS}))?"
DECLARATION = re.compile(
    rf"\s*{CFG}{VISIBILITY}(?:"
    rf"mod\s+{IDENT}\s*;|use\s+[\w:{{*][\w:,*{{}}\s]*;|"
    rf"type\s+{IDENT}\s*=\s*{TYPE}\s*;|"
    rf"struct\s+{IDENT}\s*(?:;|{RECORD_FIELDS}|{TUPLE_FIELDS}\s*;)|"
    rf"enum\s+{IDENT}\s*\{{{comma_list(VARIANT)}\}}|"
    rf"const\s+{IDENT}\s*:\s*(?:[ui](?:8|16|32|64|128|size)\s*=\s*{INTEGER_PRODUCT}|"
    rf'&str\s*=\s*"[\w-]*"|{INTEGER_ARRAY})\s*;)'
)


def declarations_only(source):
    if not source.is_file() or source.is_symlink():
        return False
    code = re.sub(r"//[^\n]*", "", source.read_text(encoding="utf-8")).strip()
    code = SAFETY_LINT.sub("", code, count=1)
    end = 0
    while item := DECLARATION.match(code, end):
        end = item.end()
    return end > 0 and end == len(code)


def summarize(changes, coverage, root=Path(".")):
    files = []
    measured_crates = {
        name.partition("/src/")[0] for name, rows in coverage.items() if rows and not is_test_path(name)
    }
    for path, added in sorted(changes.items()):
        measured = coverage.get(path, {})
        executable = added.intersection(measured)
        missed = [n for n in executable if not measured[n]]
        status = "measured" if executable else "no_executable_lines" if measured else "unmeasured"
        # LLVM can omit files with only non-executable declarations. A missing
        # function in the complexity report or a filename alone proves nothing.
        if (path not in coverage and path.partition("/src/")[0] in measured_crates
                and declarations_only(root / path)):
            status = "no_executable_lines"
        files.append({"path": path, "status": status, "total": len(executable),
                      "covered": len(executable) - len(missed), "missed": ranges(missed)})
    total = sum(f["total"] for f in files)
    if not files:
        status = "no_changes"
    elif any(f["status"] == "unmeasured" for f in files):
        status = "partial" if total else "unmeasured"
    else:
        status = "measured" if total else "no_executable_lines"
    return {"status": status, "covered": sum(f["covered"] for f in files), "total": total, "files": files}


def display(row):
    if row["status"] == "measured":
        return f"{row['covered']}/{row['total']} ({100 * row['covered'] / row['total']:.2f}%)"
    if row["status"] == "partial":
        return f"{row['covered']}/{row['total']} (partial)"
    return "N/A (" + row["status"].replace("_", " ") + ")"


def markdown(report):
    lines = ["### Changed Rust lines (Windows workspace)", "",
             f"Changed executable lines covered: **{display(report)}**", ""]
    for key, move in report.get("moves", {}).items():
        lines.append(f"- Excluded {move['lines']} unchanged source lines moved from `{move['from']}` to `{key}`")
    if report["files"]:
        lines.extend(["| File | Covered | Missed lines |", "| --- | --- | --- |"])
        for row in report["files"]:
            path = row["path"].replace("|", r"\|").replace("`", "&#96;")
            lines.append(f"| `{path}` | {display(row)} | {', '.join(row['missed']) or '-'} |")
    if gate := report.get("gate"):
        lines.append("")
        for crate, row in gate["crates"].items():
            policy = f"minimum {row['minimum']}%" if row["required"] else f"report only below {MIN_LINES} lines"
            lines.append(f"- `{crate}` {row['covered']}/{row['total']} ({policy})")
        lines.extend(f"- **Failed** {reason}" for reason in gate["failures"])
    return "\n".join(lines) + "\n\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lcov", type=Path)
    parser.add_argument("--base", required=True, help="Base commit of the tested diff")
    parser.add_argument("--complexity-dir", required=True, type=Path,
                        help="Directory containing base-complexity.json and complexity.json for this diff")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--enforce", action="store_true", help="require changed-line coverage per crate")
    args = parser.parse_args()
    head = git("rev-parse", "HEAD").strip()
    if args.base.strip("0"):
        base = git("rev-parse", "--verify", "--end-of-options", args.base + "^{commit}").strip()
        old, new = (json.loads((args.complexity_dir / name).read_text(encoding="utf-8"))
                    for name in ("base-complexity.json", "complexity.json"))
        if not old or not new:
            raise ValueError("Cannot compare empty complexity measurements")
        changes = changed_lines(base, head)
        moves = exclude_moves(changes, base, head, old, new)
        with args.lcov.open(encoding="utf-8") as stream:
            report = summarize(changes, read_lcov(stream))
        report["moves"] = moves
    else:
        base = None
        report = {"status": "unavailable", "covered": 0, "total": 0, "files": []}
    report.update(base=base, head=head)
    if args.enforce:
        report["gate"] = evaluate(report)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    summary = markdown(report)
    print(summary)
    if destination := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(destination).open("a", encoding="utf-8") as stream:
            stream.write(summary)
    if args.enforce and report["gate"]["failures"]:
        raise SystemExit("\n".join(report["gate"]["failures"]))


if __name__ == "__main__":
    main()
