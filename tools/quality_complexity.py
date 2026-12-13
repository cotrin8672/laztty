#!/usr/bin/env python3
"""Measure per-function cognitive complexity of laztty's Rust sources.

Runs rust-code-analysis-cli over crates/ and keeps product code only. Test code is
left out: files under tests/, tests.rs, *_tests.rs, test_support.rs, files that a
`#[cfg(test)] mod name;` pulls in, inline `#[cfg(test)]` items, and `#[test]` functions.

Keep file and qualified name for reporting, and match unambiguous moves within a
crate when comparing trees. Closures count toward the function that holds them.
"""

import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from check_line_coverage import is_test_path


COMPLEXITY_LIMITS = (15, 25)


def moved_functions(functions, base):
    """Map new keys to old keys only for one-to-one moves, never copies."""
    def index(tree):
        groups = defaultdict(list)
        for key in tree:
            path, _, name = key.partition(".rs::")
            crate = re.match(r"^crates/([^/]+)/src/", path)
            if crate and name:
                groups[crate[1], name].append(key)
        return groups

    # Count unchanged functions too. A second impl with the same name makes
    # the identity ambiguous even if only one of the two changed files.
    old = index(base)
    moves = {}
    for identity, keys in index(functions).items():
        previous = old.get(identity, [])
        if len(keys) == len(previous) == 1 and keys[0] != previous[0]:
            moves[keys[0]] = previous[0]
    return moves


def regressions(functions, base):
    if not functions or not base:
        raise ValueError("Cannot compare empty complexity measurements")
    limit = COMPLEXITY_LIMITS[-1]
    moves = moved_functions(functions, base)
    for key, entry in sorted(functions.items()):
        score = entry["cognitive"]
        previous = moves.get(key, key)
        before = base[previous]["cognitive"] if previous in base else None
        if score > limit and (before is None or score > before):
            yield f"{key} (line {entry['line']}): {before if before is not None else 'new'} -> {score}"


CFG_TEST = re.compile(r"#\[cfg\((?:all|any)?\(?[^]]*\btest\b[^]]*\)\]")
MOD_DECL = re.compile(r"\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*(;|\{)")
PATH_ATTR = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
TEST_ATTR = re.compile(r"#\[(?:\w+::)?test\b|#\[rstest")


def is_cfg_test(line):
    line = line.strip()
    return bool(CFG_TEST.match(line)) and "not(test)" not in line


def strip_code(line):
    line = re.sub(r"//.*", "", line)
    line = re.sub(r'"(?:\\.|[^"\\])*"', '""', line)
    return re.sub(r"'(?:\\.|[^'\\])'", "''", line)


def scan_test_regions(root):
    """Return (files pulled in by #[cfg(test)] mod x;, {file: [(start, end), ...]})."""
    test_files, regions = set(), {}
    for path in sorted(root.glob("crates/**/*.rs")):
        lines = path.read_text(encoding="utf-8", errors="replace").split("\n")
        spans = []
        i = 0
        while i < len(lines):
            attr = lines[i].strip()
            if not is_cfg_test(attr) and not (TEST_ATTR.match(attr) and attr.endswith("]")):
                i += 1
                continue
            j = i + 1
            while j < len(lines) and (lines[j].strip().startswith(("#[", "//")) or not lines[j].strip()):
                j += 1
            if j >= len(lines):
                break
            decl = MOD_DECL.match(lines[j])
            if decl and decl[2] == ";":
                spans.append((i + 1, j + 1))
                attr = next((m[1] for k in range(i, j) if (m := PATH_ATTR.search(lines[k]))), None)
                base = path.parent if path.name in ("mod.rs", "lib.rs", "main.rs") else path.parent / path.stem
                candidates = [path.parent / attr] if attr else [base / f"{decl[1]}.rs", base / decl[1] / "mod.rs"]
                for candidate in candidates:
                    if not candidate.exists():
                        continue
                    if candidate.name == "mod.rs":
                        test_files.update(p.resolve() for p in candidate.parent.rglob("*.rs"))
                    else:
                        test_files.add(candidate.resolve())
                        nested = candidate.parent / candidate.stem
                        if nested.is_dir():
                            test_files.update(p.resolve() for p in nested.rglob("*.rs"))
                    break
                i = j + 1
                continue
            depth, started, k = 0, False, j
            while k < len(lines):
                code = strip_code(lines[k])
                for ch in code:
                    if ch == "{":
                        depth += 1
                        started = True
                    elif ch == "}":
                        depth -= 1
                if (started and depth <= 0) or (not started and code.rstrip().endswith(";")):
                    break
                k += 1
            spans.append((i + 1, k + 1))
            i = k + 1
        regions[path.resolve()] = spans
    return test_files, regions


def attributes_above(lines, start):
    out, k = [], start - 2
    while k >= 0 and (lines[k].strip().startswith(("#[", "///")) or not lines[k].strip()):
        out.append(lines[k].strip())
        k -= 1
    return out


def collect(root, rca_dir):
    test_files, regions = scan_test_regions(root)
    functions = {}
    for report in sorted(Path(rca_dir).rglob("*.rs.json")):
        doc = json.loads(report.read_text(encoding="utf-8"))
        rel = doc["name"].replace("\\", "/")
        if rel.startswith("./"):
            rel = rel[2:]
        source = (root / rel).resolve()
        if is_test_path(rel) or source in test_files:
            continue
        lines = source.read_text(encoding="utf-8", errors="replace").split("\n")
        spans = regions.get(source, [])

        def walk(space, context):
            for child in space["spaces"]:
                kind, name = child["kind"], child["name"]
                if kind == "function" and name != "<anonymous>":
                    start = child["start_line"]
                    in_test = any(a <= start <= b for a, b in spans) or any(
                        TEST_ATTR.match(attr) for attr in attributes_above(lines, start))
                    if not in_test:
                        key = f"{rel}::{'::'.join(context + [name])}"
                        metrics = child["metrics"]
                        entry = {
                            "cognitive": int(metrics["cognitive"]["sum"]),
                            "cyclomatic": int(metrics["cyclomatic"]["sum"]),
                            "line": start,
                            "end_line": child["end_line"],
                        }
                        if key not in functions or entry["cognitive"] > functions[key]["cognitive"]:
                            functions[key] = entry
                    walk(child, context + [name])
                elif kind in ("impl", "trait", "struct", "namespace", "class", "interface"):
                    walk(child, context + [name])
                else:
                    walk(child, context)

        walk(doc, [])
    return functions


def measure(root, cli):
    root = Path(root).resolve()
    with tempfile.TemporaryDirectory() as out:
        subprocess.run([cli, "-m", "-p", "crates", "-I", "*.rs", "-O", "json", "-o", out],
                       cwd=root, check=True, stdout=subprocess.DEVNULL)
        functions = collect(root, out)
    if not functions:
        raise SystemExit(f"rust-code-analysis found no functions under {root / 'crates'}")
    return functions


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="Checkout to measure")
    parser.add_argument("output", type=Path, help="JSON file with scores and inclusive function line ranges")
    parser.add_argument("--cli", default="rust-code-analysis-cli")
    parser.add_argument("--compare", type=Path, help="Fail on new or increased scores above 25 vs this JSON")
    args = parser.parse_args()
    functions = measure(args.root, args.cli)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(functions, sort_keys=True, separators=(",", ":")) + "\n", encoding="utf-8")
    print(f"{len(functions)} product functions measured in {args.root}", file=sys.stderr)
    if args.compare:
        errors = list(regressions(functions, json.loads(args.compare.read_text(encoding="utf-8"))))
        if errors:
            raise SystemExit("Cognitive complexity regression:\n" + "\n".join(errors))


if __name__ == "__main__":
    main()
