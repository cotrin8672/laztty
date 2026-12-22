"""Read the results of laztty's verification methods for the quality summary.

Kani and Miri run in the Rust quality workflow and leave their logs as artifacts of the
same run. Loom, the fuzz targets, corpus replay and AddressSanitizer run in Runtime
quality; tools/quality_history.py downloads that run's logs and passes them here.
proptest runs inside the normal workspace tests, so its properties are counted from the
source of the measured commit instead.
"""

from pathlib import Path
import re

ANSI = re.compile(r"\x1b\[[0-9;]*m")
ROOT = Path(__file__).resolve().parents[1]

# The log files that the workflows write, by method.
RUNTIME_LOGS = {
    "loom": "loom.log",
    "corpus": "corpus-replay.log",
    "asan": "address-sanitizer.log",
}
FUZZ_LOG = re.compile(r"^(?P<target>[\w-]+)-fuzz\.log$")
MANUAL_RUNNER = re.compile(r"\bTestRunner::(?:new|default)\s*\(")


def read_text(path):
    return ANSI.sub("", Path(path).read_text(encoding="utf-8", errors="replace"))


def log_files(location, pattern="*.log"):
    if not location:
        return []
    location = Path(location)
    if location.is_file():
        return [location]
    return sorted(location.rglob(pattern)) if location.is_dir() else []


# ---------------------------------------------------------------------------
# Log parsers


def test_results(text):
    """Totals of every `test result:` line that libtest printed, or None without one."""
    totals = {"passed": 0, "failed": 0, "ignored": 0}
    found = False
    for match in re.finditer(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", text, re.MULTILINE):
        found = True
        for field, value in zip(totals, match.groups()):
            totals[field] += int(value)
    return totals if found else None


def kani_results(text):
    """Harness verdicts of a Kani log. Every harness ends with one VERIFICATION line."""
    verdicts = re.findall(r"^VERIFICATION:-\s*(SUCCESSFUL|FAILED)", text, re.MULTILINE)
    if not verdicts:
        summary = re.search(r"Complete - (\d+) successfully verified harness(?:es)?, (\d+) failures?", text)
        if not summary:
            return None
        return {"verified": int(summary[1]), "failed": int(summary[2])}
    return {"verified": verdicts.count("SUCCESSFUL"), "failed": verdicts.count("FAILED")}


def fuzz_results(text):
    """Executions, coverage and corpus size at the end of one libFuzzer run."""
    done = re.findall(r"^#(\d+)\s+DONE\s+cov: (\d+) ft: (\d+) corp: (\d+)", text, re.MULTILINE)
    runs = re.findall(r"^Done (\d+) runs in (\d+) second", text, re.MULTILINE)
    crashed = bool(re.search(r"^==\d+== ?ERROR: (?:libFuzzer|AddressSanitizer)|^SUMMARY: (?:libFuzzer|AddressSanitizer)|Test unit written to",
                             text, re.MULTILINE))
    if not done and not runs and not crashed:
        return None
    result = {"crashed": crashed}
    if done:
        executions, cov, features, corpus = (int(value) for value in done[-1])
        result.update(executions=executions, cov=cov, ft=features, corpus=corpus)
    if runs:
        result["runs"] = int(runs[-1][0])
        result["seconds"] = int(runs[-1][1])
    return result


# ---------------------------------------------------------------------------
# Metrics for quality_summary.build


def kani_metric(location):
    """Verified and failed harnesses of each Kani step in the quality workflow."""
    steps = {}
    for path in log_files(location):
        if result := kani_results(read_text(path)):
            steps[path.stem] = result
    if not steps:
        return {}
    return {"kani": {
        "verified": sum(step["verified"] for step in steps.values()),
        "failed": sum(step["failed"] for step in steps.values()),
        "steps": steps,
    }}


def miri_metric(location):
    """Tests that passed under Miri, for laztty's own crates and the pinned upstream bindings."""
    steps = {}
    for path in log_files(location):
        if result := test_results(read_text(path)):
            steps[path.stem] = result
    if not steps:
        return {}
    return {"miri": {**{field: sum(step[field] for step in steps.values()) for field in ("passed", "failed", "ignored")},
                     "steps": steps}}


def runtime_methods_from_logs(files):
    """Results of the Runtime quality logs from a {filename: text} mapping."""
    methods = {}
    cleaned = {name: ANSI.sub("", text).replace("\r\n", "\n") for name, text in files.items()}
    for method, name in RUNTIME_LOGS.items():
        if name in cleaned and (result := test_results(cleaned[name])):
            methods[method] = result
    targets = {}
    for name, text in cleaned.items():
        match = FUZZ_LOG.match(name)
        if match and (result := fuzz_results(text)):
            targets[match["target"].replace("-", "_")] = result
    if targets:
        methods["fuzz"] = dict(sorted(targets.items()))
    return methods


def runtime_methods(location):
    """Results of the Runtime quality logs: Loom, corpus replay, ASan and each fuzz target."""
    return runtime_methods_from_logs({path.name: read_text(path) for path in log_files(location)})


# ---------------------------------------------------------------------------
# Source inventory


def skip_literal(source, index):
    """Index after a string literal, line comment or block comment starting at index, or None."""
    if source.startswith("//", index):
        end = source.find("\n", index)
        return len(source) if end < 0 else end
    if source.startswith("/*", index):
        end = source.find("*/", index + 2)
        return len(source) if end < 0 else end + 2
    raw = re.match(r'b?r(#*)"', source[index:index + 260])
    if raw and (index == 0 or not (source[index - 1].isalnum() or source[index - 1] == "_")):
        closing = '"' + raw[1]
        end = source.find(closing, index + raw.end())
        return len(source) if end < 0 else end + len(closing)
    if source[index] == '"':
        position = index + 1
        while position < len(source):
            if source[position] == "\\":
                position += 2
                continue
            if source[position] == '"':
                return position + 1
            position += 1
        return len(source)
    char = re.match(r"b?'(?:\\.|[^\\'])'", source[index:index + 12])
    if char and (index == 0 or not (source[index - 1].isalnum() or source[index - 1] == "_")):
        return index + char.end()
    return None


def block_end(source, opening):
    """Index after the brace that closes the one at opening, skipping literals and comments."""
    depth = 0
    index = opening
    while index < len(source):
        skipped = skip_literal(source, index)
        if skipped is not None:
            index = skipped
            continue
        if source[index] == "{":
            depth += 1
        elif source[index] == "}":
            depth -= 1
            if depth == 0:
                return index + 1
        index += 1
    return len(source)


def property_names(source):
    """Test functions declared directly inside each `proptest!` block of a Rust source."""
    names = []
    for match in re.finditer(r"\bproptest!\s*\{", source):
        start = match.end() - 1
        end = block_end(source, start)
        body = source[start + 1:end - 1]
        index, depth = 0, 0
        while index < len(body):
            skipped = skip_literal(body, index)
            if skipped is not None:
                index = skipped
                continue
            char = body[index]
            if char in "{[(":
                depth += 1
            elif char in "}])":
                depth -= 1
            elif depth == 0 and (function := re.match(r"fn\s+(\w+)", body[index:])) and \
                    (index == 0 or not (body[index - 1].isalnum() or body[index - 1] == "_")):
                names.append(function[1])
                index += function.end()
                continue
            index += 1
    return names


def proptest_metric(root=ROOT):
    """proptest properties per crate in the measured commit.

    A property is a test function in a `proptest!` block, or a test that drives its own
    `TestRunner` (the Orzma state model does, to fix its seed and case count).
    """
    crates = {}
    for path in sorted((root / "crates").rglob("*.rs")):
        source = path.read_text(encoding="utf-8", errors="replace")
        if "proptest" not in source:
            continue
        count = len(property_names(source)) + len(MANUAL_RUNNER.findall(source))
        if count:
            crate = path.relative_to(root / "crates").parts[0]
            crates[crate] = crates.get(crate, 0) + count
    if not crates:
        return {}
    return {"proptest": {"properties": sum(crates.values()), "crates": dict(sorted(crates.items()))}}
