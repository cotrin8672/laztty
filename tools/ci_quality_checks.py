"""Select the quality jobs for a change and require their results."""

import argparse
import json
import os
import re
import sys


CHECKS = {"mutation", "geometry", "kani", "extended-mutations", "coverage", "host-coverage", "dependencies",
          "shear", "miri", "actions", "timings"}

# Builds the libghostty-vt archive that Linux and Windows jobs link.
NATIVE_GHOSTTY = r"^\.github/actions/ghostty-vt/"
WINDOWS_ACTIONS = rf"^tools/windows_cargo_cache_key\.py$|^\.github/actions/(windows-build|windows-cargo-build-cache|windows-cargo-sources)/|{NATIVE_GHOSTTY}"
CARGO_INPUTS = r"(^|/)Cargo\.(lock|toml)$"
RUST_CONFIGURATION = r"^(\.cargo/config(\.toml)?|rust-toolchain(\.toml)?)$"
CACHE_WARM_INPUTS = rf"{CARGO_INPUTS}|{RUST_CONFIGURATION}|{NATIVE_GHOSTTY}"
QUALITY_WORKFLOWS = r"^\.github/workflows/(quality|windows)\.yml$"
COVERAGE_INPUTS = rf"{CARGO_INPUTS}|{RUST_CONFIGURATION}|{QUALITY_WORKFLOWS}|^tools/check_line_coverage\.py$|^tests/fixtures/"
QUALITY_HARNESS = (
    rf"{WINDOWS_ACTIONS}|^\.github/workflows/quality\.yml$|"
    r"^tools/(bench_rust_tests|check_quality_mutants|check_vt_reference|ci_quality_checks|test_ci_quality_checks)\.py$"
)
CORE_COVERAGE = (
    rf"{COVERAGE_INPUTS}|^crates/(ghostty|terminal-api|terminal-core|terminal-display|session|session-wire|window-geometry)/((src|tests)/|.*\.rs$)|"
    rf"^tools/check_vt_reference\.py$|{NATIVE_GHOSTTY}"
)
WINDOWS_COVERAGE = (
    rf"{COVERAGE_INPUTS}|^crates/[^/]+/((src|tests)/|.*\.rs$)|^vendor/|{WINDOWS_ACTIONS}|"
    r"^tools/distribution_desktop/|"
    r"^tools/(build_windows|check_session_protocol_windows|session_wire_probe|check_coverage_panes|webview_test_artifacts|"
    r"check_session_server_windows|check_orzma_apc_windows|"
    r"check_kitty_keyboard_windows|check_resize_windows|win32_harness|package_windows|"
    r"check_changed_coverage|quality_coverage_(?:trace|runner)|quality_complexity|e2e_retry)\.py$"
)
MIRI_INPUTS = (
    r"^crates/(ghostty|terminal-api|terminal-core|terminal-display)/(src/.*\.rs|build\.rs|Cargo\.toml)$|^Cargo\.(toml|lock)$|"
    rf"{RUST_CONFIGURATION}|{QUALITY_WORKFLOWS}"
)
GUIDE_INPUTS = r"^guide/|^\.github/workflows/pages\.yml$|^\.github/actions/build-guide/"
ACTIONS_INPUTS = r"^\.github/(workflows/|actions/|zizmor\.yml$)"
SHEAR_INPUTS = rf"{CARGO_INPUTS}|^crates/[^/]+/.*\.rs$|^\.github/workflows/quality\.yml$"
DESKTOP_INPUTS = (
    rf"{CARGO_INPUTS}|{RUST_CONFIGURATION}|{QUALITY_WORKFLOWS}|{WINDOWS_ACTIONS}|"
    r"^crates/(laztty|session|session-wire|terminal-api|terminal-core|terminal-display|terminal-render|win-ipc|window-geometry)/|^vendor/|"
    r"^tests/fixtures/distribution-desktop/|^tools/distribution_desktop/|"
    r"^tools/(check_program_resume_windows|check_workspace_recovery_windows|check_session_server_windows|"
    r"check_kitty_keyboard_windows|win32_harness|check_orzma_apc_windows|check_ssh_share_parity_windows|"
    r"check_windows_native|"
    r"check_resize_windows|check_resume_receiver_windows|"
    r"check_ordinary_launch_windows|check_neovim_resume_windows|check_session_e2e|program_resume_mixed|"
    r"e2e_retry)\.py$|"
    r"^integrations/neovim/|"
    r"^tools/(build_windows|package_windows|check_distribution_desktop|check_session_protocol_windows|session_wire_probe|build_split_fixture_windows|windows_split_build|split_managed_smoke|ci_quality_checks)\.py$"
)


def matches(pattern, paths):
    return paths is None or any(re.search(pattern, path) for path in paths)


def desktop_required(event, paths):
    if event not in {"pull_request", "merge_group"}:
        return False
    return paths is None or any(
        not path.endswith((".md", ".rst", ".adoc")) and re.search(DESKTOP_INPUTS, path)
        for path in paths
    )


def required_jobs(check, event, paths):
    if check in CHECKS:
        return [check]

    timing = event == "workflow_dispatch" or (event == "push" and matches(QUALITY_HARNESS, paths))
    if check == "reused":
        jobs = []
        if matches(CACHE_WARM_INPUTS, paths):
            jobs.extend(["coverage", "host-coverage"])
        if timing:
            jobs.append("timings")
        return jobs
    if check != "all":
        raise ValueError(f"unknown quality check {check!r}")

    jobs = ["mutation", "geometry"]
    session_proofs = r"^tools/kani_session\.rs$|^crates/(session-wire/src/frame/cell_delta|laztty/src/(host/pointer|persistence/retention|session_window/pointer))"
    if matches(session_proofs, paths) or matches(r"^crates/(window-geometry/|terminal-core/(kani/|src/orzma_v2/placeholder)|laztty/src/(keyboard/(replay|shortcuts)|session_window/keyboard\.rs))|^\.github/workflows/quality\.yml$", paths):
        jobs.append("kani")
    coverage_paths = None if paths is None else [
        path for path in paths if not path.endswith((".md", ".rst", ".adoc"))
    ]
    if matches(CORE_COVERAGE, coverage_paths):
        jobs.append("coverage")
    if matches(WINDOWS_COVERAGE, coverage_paths):
        jobs.append("host-coverage")
    if matches(rf"{CARGO_INPUTS}|^(\.github/workflows/quality\.yml|deny\.toml)$", paths):
        jobs.append("dependencies")
    if matches(SHEAR_INPUTS, paths):
        jobs.append("shear")
    if matches(MIRI_INPUTS, paths):
        jobs.append("miri")
    if matches(ACTIONS_INPUTS, paths):
        jobs.append("actions")
    if event in {"pull_request", "merge_group"} and matches(GUIDE_INPUTS, paths):
        jobs.append("documentation")
    if timing:
        jobs.append("timings")
    if event in {"pull_request", "merge_group"}:
        jobs.append("complexity")
        if "host-coverage" in jobs:
            jobs.append("changed-coverage")
    if matches(
        rf"{CORE_COVERAGE}|^\.github/workflows/extended-mutations\.yml$|^tools/(check_quality_mutants\.py|test_quality_mutants\.py|orzma_mutant_equivalents\.json)$",
        coverage_paths,
    ):
        jobs.append("extended-mutations")
    return jobs


def failed_jobs(required, results):
    return {
        job: results.get(job, {}).get("result", "missing")
        for job in ["source", *required]
        if results.get(job, {}).get("result") != "success"
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan")
    plan.add_argument("check")
    plan.add_argument("event")
    plan.add_argument("--all-paths", action="store_true")
    commands.add_parser("verify")
    args = parser.parse_args()
    if args.command == "plan":
        paths = None if args.all_paths else sys.stdin.buffer.read().decode("utf-8", "surrogateescape").split("\0")
        print(f"required={json.dumps(required_jobs(args.check, args.event, paths), separators=(',', ':'))}")
        print(f"desktop_required={json.dumps(desktop_required(args.event, paths))}")
        return

    required = json.loads(os.environ["REQUIRED_JOBS"])
    results = json.loads(os.environ["JOB_RESULTS"])
    print("Required quality jobs:", ", ".join(required) or "source only")
    failures = failed_jobs(required, results)
    if failures:
        for job, result in failures.items():
            print(f"::error::Required job {job} concluded {result}.")
        raise SystemExit(1)


if __name__ == "__main__":
    main()
