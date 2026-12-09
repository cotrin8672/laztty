#!/usr/bin/env python3
"""Run the targeted mutation checks used by CI."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]
HOST_FILTERS = ("host::pointer::tests", "host::webview::tests", "wheel_curve::tests")
CORE_FILTERS = {
    "scroll": ("fractional_scroll::tests",),
    "apc": ("native::tests::checked_apc",),
}
SCOPES = {
    "scroll": (
        ("laztty-core", "crates/terminal-core/src/fractional_scroll.rs", ("scroll_position",),
         r"replace <= with > in scroll_position"),
    ),
    "webview": (
        ("laztty", "crates/laztty/src/host/webview.rs", ("placement", "pointer_in_viewport"),
         r"replace \|\| with && in placement|replace && with \|\| in pointer_in_viewport"),
    ),
    "grid": (
        ("laztty-render", "crates/terminal-render/src/geometry.rs", ("clip_grid",),
         r"replace && with \|\| in .*\bclip_grid\b"),
    ),
    "apc": (
        ("laztty-ghostty", "crates/ghostty/src/native.rs", ("checked",),
         r"delete ! in .*::checked|replace && with \|\| in .*::checked"),
    ),
}
SCOPES["geometry"] = SCOPES["webview"] + SCOPES["grid"]


def list_mutants(command):
    result = subprocess.run([*command, "--list", "--json"], cwd=ROOT, check=True,
                            stdout=subprocess.PIPE, encoding="utf-8")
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


def describe_outcome(package, output, elapsed):
    report = output / "mutants.out"
    outcomes = json.loads((report / "outcomes.json").read_text(encoding="utf-8"))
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
    names = [line for line in listed.stdout.splitlines() if line.endswith(": test")]
    missing = [filter_name for filter_name in filters if not any(filter_name in test for test in names)]
    if missing:
        raise SystemExit(f"No baseline tests match {', '.join(missing)}")
    print(f"Selected {len(names)} baseline tests", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scope", choices=SCOPES)
    parser.add_argument("--mode", choices=("sample", "full"), default="full")
    parser.add_argument("--shard", help="Run a cargo-mutants shard as zero-based INDEX/COUNT")
    parser.add_argument("--in-place", action="store_true", help="Reuse builds in a disposable checkout")
    args = parser.parse_args()

    geometry = args.scope in ("geometry", "webview", "grid")
    filters = HOST_FILTERS if geometry else CORE_FILTERS[args.scope]
    if geometry:
        # cargo-mutants 27.1.0 uses the mutated package for its baseline even
        # with --test-package (#662). Build the exact test binary here first.
        baseline = ["cargo", "test", "--locked", "-p", "laztty", "--bin", "laztty"]
        require_tests(baseline, filters)
        subprocess.run([*baseline, "--", *filters], cwd=ROOT, check=True)
    else:
        package, *_ = SCOPES[args.scope][0]
        require_tests(["cargo", "test", "--locked", "-p", package, "--lib"], filters)

    incomplete = []
    for package, source, functions, sample in SCOPES[args.scope]:
        report_scope = "geometry" if geometry else args.scope
        output = ROOT / "target" / "quality" / f"{report_scope}-mutation" / package
        output.mkdir(parents=True, exist_ok=True)
        pattern = sample if args.mode == "sample" else r"\b(?:" + "|".join(functions) + r")\b"
        command, planned = prepare_scope(package, source, functions, pattern, output, shard=args.shard)
        if args.in_place:
            command.extend(["--in-place", "--cap-lints=false"])
        else:
            command.extend(["--jobs", "1", "--copy-target=false"])
        command.extend(["--build-timeout", "300", "--timeout", "60", "--output", str(output)])
        # Limit both Cargo's no-run build and its test invocation to the same binary.
        if geometry:
            command.extend(["--cargo-arg=--bin=laztty", "--baseline", "skip",
                            "--test-package", "laztty"])
        else:
            command.append("--cargo-arg=--lib")
        command.extend(["--", "--", *filters])

        start = time.monotonic()
        result = subprocess.run(command, cwd=ROOT, check=False)
        elapsed = time.monotonic() - start
        if (output / "mutants.out" / "outcomes.json").is_file():
            outcomes = describe_outcome(package, output, elapsed)
        elif result.returncode in (0, 2):
            raise SystemExit(f"Missing mutation outcomes for {package}")
        if result.returncode not in (0, 2):
            return result.returncode
        if outcomes["total_mutants"] != planned or outcomes["caught"] + outcomes["missed"] == 0:
            raise SystemExit(f"Mutation results for {package} did not test the planned viable scope")
        # A generated change that Rust rejects cannot produce a testable binary.
        # The small hand-picked sample also checks that its sentinels still compile.
        required = planned if args.mode == "sample" else planned - outcomes["unviable"]
        if outcomes["caught"] != required:
            incomplete.append(f"{package}: {outcomes['caught']} of {required} required mutations caught")
    if incomplete:
        raise SystemExit("\n".join(incomplete))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
