#!/usr/bin/env python3
"""Run the scroll and Windows geometry mutation checks used by CI."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]
HOST_FILTERS = ("host::pointer::tests", "host::wheel::tests", "host::webview::tests")
SCOPES = {
    "scroll": (
        ("laztty-core", "crates/terminal-core/src/fractional_scroll.rs", ("scroll_position",),
         r"replace <= with > in scroll_position"),
    ),
    "geometry": (
        ("laztty", "crates/laztty/src/host/webview.rs", ("placement", "pointer_in_viewport"),
         r"replace \|\| with && in placement|replace && with \|\| in pointer_in_viewport"),
        ("laztty-render", "crates/terminal-render/src/geometry.rs", ("clip_grid",),
         r"replace && with \|\| in .*\bclip_grid\b"),
    ),
}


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


def prepare_scope(package, source, functions, pattern, output):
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scope", choices=SCOPES)
    parser.add_argument("--mode", choices=("sample", "full"), default="full")
    parser.add_argument("--in-place", action="store_true", help="Reuse builds in a disposable checkout")
    args = parser.parse_args()

    geometry = args.scope == "geometry"
    if geometry:
        # cargo-mutants 27.1.0 uses the mutated package for its baseline even
        # with --test-package (#662). Build the exact test binary here first.
        subprocess.run(["cargo", "test", "--locked", "-p", "laztty", "--bin", "laztty",
                        "--", *HOST_FILTERS], cwd=ROOT, check=True)

    for package, source, functions, sample in SCOPES[args.scope]:
        output = ROOT / "target" / "quality" / f"{args.scope}-mutation" / package
        output.mkdir(parents=True, exist_ok=True)
        pattern = sample if args.mode == "sample" else r"\b(?:" + "|".join(functions) + r")\b"
        command, planned = prepare_scope(package, source, functions, pattern, output)
        if args.in_place:
            command.extend(["--in-place", "--cap-lints=false"])
        else:
            command.extend(["--jobs", "1", "--copy-target=false"])
        command.extend(["--build-timeout", "300", "--timeout", "60", "--output", str(output)])
        if geometry:
            command.extend(["--baseline", "skip", "--test-package", "laztty", "--",
                            "--bin", "laztty", "--", *HOST_FILTERS])
        else:
            command.extend(["--", "--lib", "fractional_scroll::tests"])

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
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
