"""Collect recent independent Actions results for the quality page."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import io
import json
import os
from pathlib import Path
import subprocess
import zipfile

from quality_cache import cache_history
from quality_methods import runtime_methods_from_logs


# Runtime quality uploads its Loom, corpus, fuzz and ASan logs under this name prefix.
RUNTIME_LOGS = "runtime-quality-logs"

DESKTOP_STEP = "Verify scroll, WebView clicks and pane input using the packaged ZIP"
PREVIOUS_DESKTOP_STEP = "Verify scroll, WebView clicks and pane input on private desktops"
DESKTOP_REPORTS = "Collect all desktop reports"
RUNTIME_CORPUS_STEP = "Replay geometry, APC, OSC 7577 and pane navigation corpora"
PREVIOUS_RUNTIME_CORPUS_STEPS = (
    "Replay geometry, terminal stream and pane navigation corpora",
    "Replay the geometry, registered-pane APC and pane navigation corpora",
)
RUNTIME_CHECKS = {
    "address-sanitizer": {
        "ASan": "Test the terminal core and Ghostty wrapper with Rust AddressSanitizer",
    },
    "loom-and-fuzz": {
        "Corpus": RUNTIME_CORPUS_STEP,
        "Loom": "Model the session server wake",
        "fuzz · grid_placement": "Generate bounded geometry cases",
        "fuzz · apc_stream": "Vary chunk boundaries for valid registered-pane APC operations",
        "fuzz · orzma_wire / orzma_deflate": "Fuzz Orzma APC control headers and compressed documents",
        "fuzz · resume_stream": "Vary OSC 7577 read boundaries alongside normal terminal output",
        "fuzz · pane_navigation": "Compare pane navigation with a cell grid after layout and focus changes",
        "fuzz · session_wire": "Exercise session deltas, recovery and image caches over both codecs",
    },
}
LOOKUP_ERRORS = (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError)


def api(endpoint, binary=False, *, timeout=None):
    result = subprocess.run(["gh", "api", endpoint], capture_output=True, check=True, timeout=timeout or (60 if binary else 15))
    return result.stdout if binary else json.loads(result.stdout)


def runtime_logs(actions, run_id):
    """Parsed results from the log artifacts of one Runtime quality run."""
    artifacts = api(f"{actions}/runs/{run_id}/artifacts?per_page=100")["artifacts"]
    logs = {}
    found = False
    for artifact in artifacts:
        if not artifact["name"].startswith(RUNTIME_LOGS) or artifact.get("expired"):
            continue
        found = True
        data = api(f"{actions}/artifacts/{artifact['id']}/zip", binary=True)
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            for info in archive.infolist():
                if info.is_dir() or not info.filename.endswith(".log"):
                    continue
                logs[Path(info.filename).name] = archive.read(info).decode("utf-8", errors="replace")
    return runtime_methods_from_logs(logs) if found else None


def runtime_jobs(actions, run_id):
    response = api(f"{actions}/runs/{run_id}/jobs?per_page=100")
    jobs = {job["name"]: job for job in response["jobs"]}
    results = {}
    for name, checks in RUNTIME_CHECKS.items():
        job = jobs.get(name, {})
        steps = {step["name"]: step["conclusion"] for step in job.get("steps", [])}
        if name == "loom-and-fuzz":
            # The most recent scheduled/manual run may predate the step rename.
            for previous in PREVIOUS_RUNTIME_CORPUS_STEPS:
                if previous in steps:
                    steps.setdefault(RUNTIME_CORPUS_STEP, steps[previous])
        missing = "skipped" if job.get("conclusion") == "skipped" else None
        results[name] = {"id": job.get("id"), "result": job.get("conclusion"),
                         "steps": {label: steps.get(step, missing) for label, step in checks.items()}}
    return results


def runtime(actions, event="schedule"):
    # Scheduled runs resolve dev themselves. head_sha describes the trigger on main.
    endpoint = f"{actions}/workflows/runtime-quality.yml/runs?event={event}"
    runs = api(f"{endpoint}&status=completed&per_page=1")["workflow_runs"]
    if not runs:
        pending = api(f"{endpoint}&per_page=1")["workflow_runs"]
        return {"result": "no_completed_runs" if pending else "no_runs"}
    run = runs[0]
    entry = {"run": run["id"], "date": run["updated_at"], "result": run["conclusion"],
             "event": event, "branch": "dev" if event == "schedule" else run["head_branch"]}
    if event == "workflow_dispatch":
        entry["sha"] = run["head_sha"]
    try:
        entry["jobs"] = runtime_jobs(actions, run["id"])
    except LOOKUP_ERRORS as error:
        print(f"::warning::Could not read {event} jobs ({type(error).__name__})")
    try:
        if (methods := runtime_logs(actions, run["id"])) is not None:
            entry["methods"] = methods
    except (*LOOKUP_ERRORS, zipfile.BadZipFile) as error:
        print(f"::warning::Could not read {event} logs ({type(error).__name__})")
    return entry


def desktop(actions):
    # A skipped job or a failure during setup gives no evidence about the ZIP.
    runs = api(f"{actions}/workflows/windows.yml/runs?status=completed&per_page=10")
    for run in runs["workflow_runs"]:
        if str(run["id"]) == os.getenv("GITHUB_RUN_ID"):
            continue
        jobs = api(f"{actions}/runs/{run['id']}/jobs?per_page=100")["jobs"]
        by_name = {job["name"]: job for job in jobs}
        sharded = "Desktop E2E (session)" in by_name
        job = by_name.get("Desktop E2E (session)" if sharded else "Desktop E2E", {})
        step = next((s for s in job.get("steps", []) if s["name"] in (DESKTOP_STEP, PREVIOUS_DESKTOP_STEP)), {})
        if step.get("conclusion") not in ("success", "failure"):
            continue
        if sharded:
            # Only the report step covers all the runners. The enclosing check
            # job also includes unrelated Rust and distribution checks.
            job = by_name.get("check", {})
            step = next((s for s in job.get("steps", []) if s["name"] == DESKTOP_REPORTS), {})
            if step.get("conclusion") not in ("success", "failure"):
                continue
        return {"run": run["id"], "job": job["id"], "date": step["completed_at"],
                "result": step["conclusion"], "event": run["event"], "branch": run["head_branch"]}


def history(repo):
    results = {}
    for name, lookup in (("runtime", runtime), ("manual", lambda a: runtime(a, "workflow_dispatch")),
                         ("desktop", desktop)):
        try:
            results[name] = lookup(f"repos/{repo}/actions")
        except LOOKUP_ERRORS as error:
            print(f"::warning::Could not read {name} history ({type(error).__name__})")
            results[name] = None
    return results


def cache_api(endpoint, binary=False):
    """Fail fast on JSON, but leave log archives (up to 64 MiB) the usual binary time."""
    return api(endpoint, binary, timeout=None if binary else 10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with ThreadPoolExecutor(max_workers=1) as pool:
        cache = pool.submit(cache_history, f"repos/{args.repo}/actions", cache_api)
        results = history(args.repo)
        results["cache"] = cache.result()
    args.output.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
