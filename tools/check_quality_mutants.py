#!/usr/bin/env python3
"""Run the targeted mutation checks used by CI."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time


ROOT = Path(__file__).resolve().parents[1]
PERSISTENCE_TEST = "persistence::tests::retention::"
WINDOWS_DIFF_AREAS = {
    # Match both parts of the old registry test inventory, not unrelated server tests.
    "persistence": (
        "persistence::disk::", "persistence::model::", "persistence::owner::",
        "persistence::tests::", "persistence::writer::", "session_server::tests::saved_workspace::",
    ),
    "session_wire": ("session_wire::",),
    "session_frame": ("session_frame::",),
}
WINDOWS_TRIAL_LIMIT = 2
CORE_FILTERS = {
    "program-resume": ("session_server::tests::saved_workspace::programs::",
                       "persistence::tests::candidates::"),
    "retention": (
        PERSISTENCE_TEST + "keeps_latest_ten_across_builds_and_reclaims_old_files_only_after_grace",
        PERSISTENCE_TEST + "removal_rejects_a_new_observation_of_the_same_generation",
    ),
    "recovery": ("session_server::session::recovery::tests::", "session_server::tests::recovery::",
                 "session_server::tests::saved_workspace::"),
    "workspace": WINDOWS_DIFF_AREAS["persistence"],
    "dormant": ("session_server::tests::dormant::", "session_window::scene::tests::"),
    "session": ("mux::tests",),
    "cursors": ("tests::multiple_cursors",),
    "control": ("control_strings::tests::reports_current_attributes",),
    "search": ("search::regression",),
    "scroll": ("fractional_scroll::tests",),
    "apc": ("native::tests::checked_apc",),
    "webview": ("surface::tests",),
    "grid": ("grid::tests",),
    "geometry": ("surface::tests", "grid::tests"),
}
SCOPES = {
    "program-resume": (
        ("laztty", "crates/laztty/src/persistence/writer.rs", ("merge_layout",),
         r"replace != with == in Lease::merge_layout"),
        ("laztty", "crates/laztty/src/session_server/session/recovery.rs",
         ("candidates", "use_shell", "finish_choice"),
         r"replace Live::candidates .* with Default|replace Session::use_shell .* with Ok|replace != with == in Session::finish_choice"),
    ),
    "retention": (
        ("laztty", "crates/laztty/src/persistence/retention.rs",
         ("prune_at", "matches_marker"),
         r"replace < with <= in Store::prune_at$|replace && with \|\| in Candidate::matches_marker$"),
    ),
    "recovery": (
        ("laztty", "crates/laztty/src/session_server/session/recovery.rs",
         ("select", "next_shell", "forget_pending"),
         r"replace Recovery::select with|replace && with \|\| in Live::next_shell|replace Live::forget_pending with"),
    ),
    "workspace": (
        ("laztty", "crates/laztty/src/persistence/disk.rs", ("verify_successor",),
         r"replace verify_successor .* with Ok"),
        ("laztty", "crates/laztty/src/persistence/model.rs", ("claim",),
         r"replace == with != in Workspace::claim"),
    ),
    "dormant": (
        ("laztty", "crates/laztty/src/session_server/session.rs", ("pane_cwd",),
         r"delete ! in Live::pane_cwd"),
        ("laztty", "crates/laztty/src/session_server/input.rs", ("set_focus",),
         r"delete ! in set_focus"),
        ("laztty", "crates/laztty/src/session_window/scene.rs", ("dormant_at", "suppress_press"),
         r"replace Scene::dormant_at .* with Some\(1\)|replace Scene::suppress_press .* with false"),
    ),
    "session": (
        ("laztty-session", "crates/session/src/mux.rs", ("activate",),
         r"replace \|\| with && in .*::activate\b"),
    ),
    "cursors": (
        ("laztty-core", "crates/terminal-core/src/multiple_cursors.rs", ("clear_immediately", "reset"),
         r"replace MultipleCursors::(?:clear_immediately|reset)\b"),
    ),
    "control": (
        ("laztty-core", "crates/terminal-core/src/control_strings.rs", ("unhook",),
         r"replace .*::unhook\b"),
    ),
    "search": (
        ("laztty-core", "crates/terminal-core/src/search.rs", ("count",),
         r"replace HistorySearch::count -> usize with 0"),
    ),
    "scroll": (
        ("laztty-core", "crates/terminal-core/src/fractional_scroll.rs", ("scroll_position",),
         r"replace <= with > in scroll_position"),
    ),
    "webview": (
        ("laztty-geometry", "crates/window-geometry/src/surface.rs", ("place_surface", "pointer_in_viewport"),
         r"replace \|\| with && in place_surface|replace && with \|\| in pointer_in_viewport"),
    ),
    "grid": (
        ("laztty-geometry", "crates/window-geometry/src/grid.rs", ("clip_grid",),
         r"replace && with \|\| in .*\bclip_grid\b"),
    ),
    "apc": (
        ("laztty-ghostty", "crates/ghostty/src/native.rs", ("checked",),
         r"delete ! in .*::checked|replace && with \|\| in .*::checked"),
    ),
}
SCOPES["geometry"] = SCOPES["webview"] + SCOPES["grid"]


def list_mutants(command):
    result = subprocess.run([*command, "--list", "--json"], cwd=ROOT,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8")
    if result.stderr:
        print(result.stderr, file=sys.stderr, end="")
    result.check_returncode()
    # 27.1.0 exits successfully without a JSON array if only test files changed.
    # Never accept missing output for a fixed target, a shard, or an unknown reason.
    if ("--in-diff" in command and "--shard" not in command and not result.stdout.strip()
            and "No mutants to filter" in result.stderr):
        return []
    return json.loads(result.stdout)


def write_scope_diff(path, source, mutants):
    # cargo-mutants 27.1.0 skips name filters for struct field deletions (#666).
    # Use function ranges reported by the tool as added lines in a unified diff,
    # so the same tool can also filter those mutations without hardcoded line numbers.
    ranges = sorted({(mutant["function"]["span"]["start"]["line"],
                      mutant["function"]["span"]["end"]["line"]) for mutant in mutants})
    source_lines = (ROOT / source).read_text(encoding="utf-8").splitlines()
    diff = [f"--- a/{source}", f"+++ b/{source}"]
    added = 0
    for start, end in ranges:
        count = end - start + 1
        diff.append(f"@@ -{start - added - 1},0 +{start},{count} @@")
        diff.extend("+" + line for line in source_lines[start - 1:end])
        added += count
    path.write_text("\n".join(diff) + "\n", encoding="utf-8", newline="\n")


def prepare_scope(package, source, functions, pattern, output, *, shard=None):
    command = ["cargo", "mutants", "--package", package, "--file", source,
               "--re", pattern, "--cargo-arg=--locked"]
    discovered = list_mutants(command)
    selected = [mutant for mutant in discovered if mutant["function"] is not None
                and mutant["function"]["function_name"].split("::")[-1] in functions]
    selected_functions = {mutant["function"]["function_name"].split("::")[-1]
                          for mutant in selected}
    if selected_functions != set(functions):
        raise SystemExit(f"Missing mutation candidates in {source}: {set(functions) - selected_functions}")
    if selected != discovered:
        selection = output / "scope.diff"
        write_scope_diff(selection, source, selected)
        command.extend(["--in-diff", str(selection)])
        if list_mutants(command) != selected:
            raise SystemExit(f"cargo-mutants did not apply the function ranges in {selection}")
    if shard:
        # Check the full function scope above, since a shard can omit an entire function.
        command.extend(["--shard", shard])
        selected = list_mutants(command)
        if not selected:
            raise SystemExit(f"No mutation candidates in {source} for shard {shard}")
    (output / "selection.json").write_text(json.dumps(selected, indent=2) + "\n", encoding="utf-8")
    return command, len(selected)


# Pinned nextest's status lines carry the runner's verdict; match them
# against its captured libtest output, not just cargo-mutants' exit bucket.
NEXT_TEST_STATUS = re.compile(
    r"^[ \t]*(PASS|FAIL) \[[^\]\r\n]+\] \( *\d+/\d+\) (\S+) (\S+)$",
    re.MULTILINE,
)
LIBTEST_FAILED = re.compile(r"^[ \t]+test (\S+) \.\.\. FAILED$", re.MULTILINE)


def verify_nextest_outcomes(report, outcomes, expected_tests, binary="laztty"):
    """Require complete baseline coverage and at least one actual test failure per caught mutant."""
    scenarios = outcomes["outcomes"]
    baseline = [row for row in scenarios if row["scenario"] == "Baseline"]
    if len(baseline) != 1 or not expected_tests:
        raise SystemExit("Expected one nextest baseline and a nonempty test inventory")

    def evidence(row, status):
        phase = row["phase_results"]
        if ([entry["phase"] for entry in phase] != ["Build", "Test"]
                or phase[0]["process_status"] != "Success" or phase[1]["process_status"] != status
                or phase[1]["argv"][1:3] != ["nextest", "run"]):
            raise SystemExit(f"{row['log_path']}: unexpected nextest process outcome")
        log = (report / row["log_path"]).read_text(encoding="utf-8")
        results = [(result, test) for result, target, test in NEXT_TEST_STATUS.findall(log)
                   if target == binary]
        return log, results

    expected = sorted(expected_tests)
    if baseline[0]["summary"] != "Success":
        raise SystemExit("Nextest baseline did not pass")
    _, results = evidence(baseline[0], "Success")
    if sorted(results) != [("PASS", name) for name in expected]:
        raise SystemExit("Nextest baseline did not pass the complete test inventory")

    proof = []
    for row in scenarios:
        if row["summary"] != "CaughtMutant":
            continue
        status = {"Failure": 100}  # Nextest TEST_RUN_FAILED; not build, setup or I/O failure.
        log, results = evidence(row, status)
        printed = set(LIBTEST_FAILED.findall(log))
        failed = sorted({test for result, test in results
                         if result == "FAIL" and test in expected and test in printed})
        # A crash, cancellation or timeout can also make nextest exit 100.
        # None suffices without a completed libtest failure on a selected test.
        if not failed:
            raise SystemExit(f"{row['log_path']}: nextest exited without a confirmed test failure")
        proof.append({"mutation": row["scenario"]["Mutant"]["name"],
                      "process_status": status, "failures": failed})
    if len(proof) != outcomes["caught"]:
        raise SystemExit("Mutation summary does not match confirmed test failures")
    report.joinpath("nextest-proof.json").write_text(
        json.dumps({"baseline_passed": expected, "caught": proof}, indent=2) + "\n",
        encoding="utf-8",
    )


def describe_outcome(package, output, elapsed, *, nextest_tests=None, nextest_binary="laztty"):
    report = output / "mutants.out"
    outcomes = json.loads((report / "outcomes.json").read_text(encoding="utf-8"))
    if nextest_tests is not None:
        verify_nextest_outcomes(report, outcomes, nextest_tests, nextest_binary)
    survivors = (report / "missed.txt").read_text(encoding="utf-8").splitlines()
    summary = (
        f"### {package} mutations\n\n"
        f"{outcomes['total_mutants']} tested in {elapsed:.1f} s. "
        f"{outcomes['caught']} caught, {outcomes['missed']} survived, "
        f"{outcomes['unviable']} unviable, {outcomes['timeout']} timed out.\n\n"
    )
    for survivor in survivors:
        summary += f"- `{survivor}`\n"
        if os.environ.get("GITHUB_ACTIONS") == "true":
            escaped = survivor.replace("%", "%25")
            print(f"::warning title=Surviving mutation::{escaped}")
    print(summary, end="\n", flush=True)
    if step_summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(step_summary).open("a", encoding="utf-8") as stream:
            stream.write(summary + "\n")
    return outcomes


def require_tests(command, filters):
    listed = subprocess.run([*command, "--", "--list", *filters], cwd=ROOT, check=True,
                            stdout=subprocess.PIPE, encoding="utf-8")
    names = [line.removesuffix(": test") for line in listed.stdout.splitlines()
             if line.endswith(": test")]
    missing = [filter_name for filter_name in filters if not any(filter_name in test for test in names)]
    if missing:
        raise SystemExit(f"No baseline tests match {', '.join(missing)}")
    print(f"Selected {len(names)} baseline tests", flush=True)
    return names


def run_mutants(command, output, label, planned, in_place, filters=(), *,
                target="--lib", nextest_tests=None, nextest_binary="laztty"):
    if in_place:
        command.extend(["--in-place", "--cap-lints=false"])
    else:
        command.extend(["--jobs", "1", "--copy-target=false"])
    command.extend(["--build-timeout", "300", "--output", str(output), f"--cargo-arg={target}"])
    if nextest_tests is not None:
        # The unmodified baseline still runs every test. A confirmed assertion
        # failure in a mutant need not wait for other tests in that case.
        # Leave the safety deadline to cargo-mutants' measured baseline.
        command.extend(["--test-tool", "nextest"])
        command.extend(f"--cargo-test-arg={arg}" for arg in (
            "--max-fail=1:immediate", "--color=never", "--no-tests=fail", "--retries=0",
            "--status-level=pass", "--final-status-level=none", "--failure-output=immediate",
        ))
        command.extend(["--", *filters])
    else:
        command.extend(["--timeout", "60"])
        if filters:
            command.extend(["--", "--", *filters])

    start = time.monotonic()
    result = subprocess.run(command, cwd=ROOT, check=False)
    elapsed = time.monotonic() - start
    if (output / "mutants.out" / "outcomes.json").is_file():
        outcomes = describe_outcome(
            label, output, elapsed, nextest_tests=nextest_tests if result.returncode in (0, 2) else None,
            nextest_binary=nextest_binary,
        )
    elif result.returncode in (0, 2):
        raise SystemExit(f"Missing mutation outcomes for {label}")
    if result.returncode not in (0, 2):
        raise SystemExit(result.returncode)
    if outcomes["total_mutants"] != planned:
        raise SystemExit(f"Mutation results for {label} did not cover all {planned} planned candidates")
    return outcomes


def run_windows_sample(name, in_place, filters, *, nextest_tests=None):
    # The sentinels share one binary and one unmodified baseline.
    scope = SCOPES[name]
    command = ["cargo", "mutants", "--package", "laztty", "--cargo-arg=--locked"]
    for _, source, _, pattern in scope:
        command.extend(["--file", source, "--re", pattern])
    selected = list_mutants(command)
    expected = sorted((source, name) for _, source, names, _ in scope for name in names)
    actual = sorted((m["file"], m["function"]["function_name"].split("::")[-1])
                    for m in selected if m["function"] is not None)
    if actual != expected or len(selected) != len(expected):
        raise SystemExit(f"Unexpected {name} candidates: expected {expected}, found {actual}")

    label = f"laztty-{name}"
    output = ROOT / "target" / "quality" / f"{name}-mutation" / label
    output.mkdir(parents=True, exist_ok=True)
    (output / "selection.json").write_text(json.dumps(selected, indent=2) + "\n", encoding="utf-8")
    outcomes = run_mutants(command, output, label, len(selected), in_place, filters,
                           target="--lib", nextest_tests=nextest_tests)
    if outcomes["caught"] != len(selected):
        raise SystemExit(f"{label}: {outcomes['caught']} of {len(selected)} required mutations caught")


def report_exploration(message):
    print(message, flush=True)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a", encoding="utf-8") as stream:
            stream.write(message + "\n\n")


def windows_diff(base, trial, in_place):
    output = ROOT / "target" / "quality" / "windows-mutation-exploration"
    output.mkdir(parents=True, exist_ok=True)
    candidates = None
    selected = []
    if trial and not base:
        raise SystemExit("A Windows mutation trial requires a comparison base.")
    command = ["cargo", "mutants", "--package", "laztty", "--cargo-arg=--locked"]
    if base:
        diff = output / "changed.diff"
        paths = [f"crates/laztty/src/{area}{suffix}" for area in WINDOWS_DIFF_AREAS for suffix in (".rs", "/")]
        with diff.open("wb") as stream:
            subprocess.run(
                ["git", "diff", "--no-renames", "--no-color", "--no-ext-diff", "--no-textconv",
                 "--unified=0", base, "HEAD", "--", *paths],
                cwd=ROOT, check=True, stdout=stream,
            )
        command.extend(["--in-diff", str(diff)])
        candidates = list_mutants(command) if diff.stat().st_size else []
        if any(not any(in_windows_area(mutant["file"], area) for area in WINDOWS_DIFF_AREAS)
               for mutant in candidates):
            raise SystemExit("Windows mutation discovery left its declared scope")
        if trial and candidates:
            selected = select_windows_trial(command, candidates)
    (output / "discovery.json").write_text(json.dumps({
        "base": base or None, "trial": trial, "candidates": candidates, "selected": selected,
    }, indent=2) + "\n", encoding="utf-8")
    if candidates is None:
        report_exploration("Windows changed-line mutations: no comparison base, not enumerated or tested.")
    elif not selected:
        report_exploration(f"Windows changed-line mutations: {len(candidates)} discovered; none run.")
    else:
        report_exploration(f"Windows changed-line mutation trial: selected {len(selected)} of {len(candidates)} to test.")
        filters = tuple(test for area, tests in WINDOWS_DIFF_AREAS.items()
                        if any(in_windows_area(mutant["file"], area) for mutant in selected)
                        for test in tests)
        require_tests(["cargo", "test", "--locked", "-p", "laztty", "--lib"], filters)
        # Exploration reports survivors instead of requiring that they be killed.
        run_mutants(command, output, "windows-diff", len(selected), in_place, filters, target="--lib")


def in_windows_area(file, area):
    prefix = f"crates/laztty/src/{area}"
    return file == prefix + ".rs" or file.startswith(prefix + "/")


def select_windows_trial(command, candidates):
    if len(candidates) <= WINDOWS_TRIAL_LIMIT:
        return candidates
    shards = (len(candidates) + WINDOWS_TRIAL_LIMIT - 1) // WINDOWS_TRIAL_LIMIT
    command.extend(["--shard", f"0/{shards}", "--sharding", "round-robin"])
    selected = list_mutants(command)
    if not 0 < len(selected) <= WINDOWS_TRIAL_LIMIT or any(mutant not in candidates for mutant in selected):
        raise SystemExit("Unexpected Windows mutation trial selection")
    return selected


def explore(args):
    output = ROOT / "target" / "quality" / "exploration"
    output.mkdir(parents=True, exist_ok=True)
    command = ["cargo", "mutants", "--cargo-arg=--locked"]
    if args.scope == "diff":
        paths = ["crates/" + crate + "/src/*.rs"
                 for crate in ("terminal-api", "terminal-core", "terminal-display", "session", "session-wire", "ghostty", "window-geometry")]
        diff = output / "changed.diff"
        with diff.open("wb") as stream:
            subprocess.run(["git", "diff", "--no-renames", "--no-color", "--no-ext-diff",
                            args.base, "HEAD", "--", *paths], cwd=ROOT, check=True, stdout=stream)
        command.extend(["--in-diff", str(diff)])
        for package in ("laztty-terminal-api", "laztty-core", "laztty-display", "laztty-session", "laztty-wire", "laztty-ghostty", "laztty-geometry"):
            command.extend(["--package", package])
    else:
        for scope in ("session", "cursors", "control", "search"):
            package, source, *_ = SCOPES[scope][0]
            command.extend(["--file", source])
        command.extend(["--package", "laztty-core", "--package", "laztty-session"])

    candidates = [] if args.scope == "diff" and not diff.stat().st_size else list_mutants(command)
    selected = candidates
    if len(candidates) > args.limit:
        shards = (len(candidates) + args.limit - 1) // args.limit
        # Rotate the sample across scheduled runs, keeping PR selections reproducible.
        index = int(os.environ.get("GITHUB_RUN_NUMBER", 0)) % shards if args.scope == "explore" else 0
        command.extend(["--shard", f"{index}/{shards}", "--sharding", "round-robin"])
        selected = list_mutants(command)
        if not 0 < len(selected) <= args.limit:
            raise SystemExit("Unexpected mutation shard size")
    (output / "selection.json").write_text(json.dumps(selected, indent=2) + "\n", encoding="utf-8")
    report_exploration(f"{args.scope}: selected {len(selected)} of {len(candidates)} mutation candidates.")
    if selected:
        # Survivors are reported for review. Build, baseline and timeout errors still fail.
        run_mutants(command, output, args.scope, len(selected), args.in_place)
    elif args.scope == "explore":
        raise SystemExit("No mutation candidates in exploration files")


ORZMA_PATHS = (
    "crates/terminal-core/src/orzma_v2",
    "crates/terminal-core/src/ghostty/orzma.rs",
)
ORZMA_GATE_INPUTS = {
    ".github/workflows/extended-mutations.yml",
    "tools/check_quality_mutants.py",
    "tools/orzma_mutant_equivalents.json",
    "tools/test_quality_mutants.py",
}


def orzma_target(path):
    return path.startswith(ORZMA_PATHS[0] + "/") or path == ORZMA_PATHS[1]


def orzma_mode(paths):
    # A gate change must recheck the whole scope and its allowlist, even
    # when it ships together with a production change.
    if ORZMA_GATE_INPUTS.intersection(paths):
        return "full"
    targets = [path for path in paths if orzma_target(path)]
    test_targets = [path for path in targets if "/tests/" in path or "/test_support/" in path
                    or path.endswith(("/tests.rs", "_tests.rs"))]
    if len(targets) > len(test_targets):
        return "diff"
    # A stacked test-only PR would otherwise have no mutable changed lines.
    return "full" if test_targets or "crates/terminal-core/src/ghostty/tests.rs" in paths else "none"


def orzma_identity(candidate, root):
    span = candidate["span"]
    start, end = span["start"], span["end"]
    if start["line"] != end["line"] or not candidate["function"]:
        return None
    path = candidate["file"]
    text = (root / path).read_text(encoding="utf-8").splitlines()[start["line"] - 1]
    return (path, candidate["function"]["function_name"], text.strip(),
            start["column"] - 1 - (len(text) - len(text.lstrip())), candidate["replacement"])


def require_orzma_mutants(outcomes, root, equivalent):
    allowed = {
        (entry["path"], entry["function"], entry["source"], entry["offset"], entry["replacement"])
        for entry in equivalent if entry["because"].strip()
    }
    if len(allowed) != len(equivalent):
        raise SystemExit("Duplicate or undocumented Orzma equivalent mutation")

    survivors = [row["scenario"]["Mutant"] for row in outcomes["outcomes"]
                 if row["summary"] == "MissedMutant"]
    if len(survivors) != outcomes["missed"]:
        raise SystemExit("Incomplete Orzma mutation evidence")
    unknown = [m["name"] for m in survivors if orzma_identity(m, root) not in allowed]
    if unknown:
        raise SystemExit("Non-equivalent Orzma mutations survived:\n" + "\n".join(unknown))
    if outcomes["timeout"]:
        raise SystemExit("Orzma mutation run did not finish every candidate")


def orzma_diff(base, shard, in_place):
    label = "orzma-changed"
    output = ROOT / "target" / "quality" / "orzma-change-mutation" / (shard or "all").replace("/", "-")
    output.mkdir(parents=True, exist_ok=True)
    diff = output / "changed.diff"
    paths = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", base, "HEAD"],
                                    cwd=ROOT, text=True).splitlines()
    full = orzma_mode(paths) == "full"
    if full:
        # Empty tree means all implementation lines; never diff just new tests.
        base = subprocess.check_output(["git", "hash-object", "-t", "tree", "--stdin"],
                                       cwd=ROOT, input=b"").decode().strip()
    with diff.open("wb") as stream:
        subprocess.run(["git", "diff", "--no-renames", "--no-color", "--no-ext-diff",
                        base, "HEAD", "--", *ORZMA_PATHS, ":(exclude,glob)**/tests/**",
                        ":(exclude,glob)**/tests.rs", ":(exclude,glob)**/*_tests.rs",
                        ":(exclude,glob)**/test_support/**"],
                       cwd=ROOT, stdout=stream, check=True)
    if not diff.stat().st_size:
        print("No Orzma files changed.")
        return
    command = ["cargo", "mutants", "--package", "laztty-core", "--cargo-arg=--locked",
               "--in-diff", str(diff)]
    equivalents = json.loads((ROOT / "tools/orzma_mutant_equivalents.json").read_text(encoding="utf-8"))
    if full:
        identities = {orzma_identity(m, ROOT) for m in list_mutants(command)}
        for entry in equivalents:
            if tuple(entry[k] for k in ("path", "function", "source", "offset", "replacement")) not in identities:
                raise SystemExit(f"Stale Orzma equivalent: {entry['source']}")
    if shard:
        command.extend(["--shard", shard, "--sharding", "round-robin"])
    candidates = list_mutants(command)
    (output / "selection.json").write_text(json.dumps(candidates, indent=2) + "\n", encoding="utf-8")
    if not candidates:
        if full:
            raise SystemExit("Unexpected empty full Orzma mutation shard")
        print("No mutable Orzma lines in this diff/shard.")
        return
    if any(not orzma_target(c["file"]) for c in candidates):
        raise SystemExit("Orzma mutation discovery escaped its changed file scope")
    inventory = require_tests(["cargo", "test", "--locked", "-p", "laztty-core", "--lib"], ())
    outcomes = run_mutants(command, output, label, len(candidates), in_place,
                           nextest_tests=inventory, nextest_binary="laztty-core")
    require_orzma_mutants(outcomes, ROOT, equivalents)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scope", choices=[*SCOPES, "diff", "explore", "windows-diff", "orzma-diff"])
    parser.add_argument("--base", default="HEAD^1", help="Compare this revision to HEAD in diff modes")
    parser.add_argument("--limit", type=int, default=6, help="Maximum candidates for diff or explore")
    parser.add_argument("--mode", choices=("sample", "full"), default="full")
    parser.add_argument("--shard", help="Run a cargo-mutants shard as zero-based INDEX/COUNT")
    parser.add_argument("--in-place", action="store_true", help="Reuse builds in a disposable checkout")
    parser.add_argument("--trial", action="store_true", help="Test up to two windows-diff candidates on Windows")
    args = parser.parse_args()
    if args.trial and (args.scope != "windows-diff" or sys.platform != "win32"):
        parser.error("--trial is only supported for windows-diff on Windows")
    if args.scope == "orzma-diff":
        if args.mode != "full" or (args.shard and not re.fullmatch(r"\d+/[1-9]\d*", args.shard)):
            parser.error("orzma-diff runs all changed candidates in an optional valid shard")
        return orzma_diff(args.base, args.shard, args.in_place)
    if args.scope == "windows-diff":
        if args.shard or args.mode != "full":
            parser.error("windows-diff manages its own sample and sharding")
        return windows_diff(args.base, args.trial, args.in_place)
    if args.scope in ("diff", "explore"):
        if args.limit < 1 or args.shard or args.mode != "full":
            parser.error("diff and explore require a positive --limit and manage their own sharding")
        return explore(args)

    filters = CORE_FILTERS[args.scope]
    packages = []
    for package, *_ in SCOPES[args.scope]:
        if package not in packages:
            packages.append(package)
    inventory = {}
    for package in packages:
        inventory[package] = require_tests(
            ["cargo", "test", "--locked", "-p", package, "--lib"], filters,
        )
    nextest = args.scope == "program-resume"

    if args.scope in ("program-resume", "retention") and args.mode == "sample" and not args.shard:
        return run_windows_sample(
            args.scope, args.in_place, filters,
            nextest_tests=inventory["laztty"] if nextest else None,
        )

    incomplete = []
    for package, source, functions, sample in SCOPES[args.scope]:
        report_scope = "geometry" if args.scope in ("geometry", "webview", "grid") else args.scope
        label = f"{package}-{Path(source).stem}"
        output = ROOT / "target" / "quality" / f"{report_scope}-mutation" / label
        output.mkdir(parents=True, exist_ok=True)
        pattern = sample if args.mode == "sample" else r"\b(?:" + "|".join(functions) + r")\b"
        command, planned = prepare_scope(package, source, functions, pattern, output, shard=args.shard)
        outcomes = run_mutants(command, output, label, planned, args.in_place, filters,
                               target="--lib",
                               nextest_tests=inventory[package] if nextest else None)
        if outcomes["caught"] + outcomes["missed"] == 0:
            raise SystemExit(f"Mutation results for {label} did not test the planned viable scope")
        # A generated change that Rust rejects cannot produce a testable binary.
        # The small hand-picked sample also checks that its sentinels still compile.
        required = planned if args.mode == "sample" else planned - outcomes["unviable"]
        if outcomes["caught"] != required:
            incomplete.append(f"{label}: {outcomes['caught']} of {required} required mutations caught")
    if incomplete:
        raise SystemExit("\n".join(incomplete))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
