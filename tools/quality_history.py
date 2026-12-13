"""Collect recent independent Actions results for the quality page."""

import argparse
import json
import os
from pathlib import Path
import subprocess


DESKTOP_STEP = "Verify scroll, WebView clicks and pane input using the packaged ZIP"


def api(endpoint):
    result = subprocess.run(["gh", "api", endpoint], capture_output=True, check=True, timeout=15)
    return json.loads(result.stdout)


def runtime(actions):
    # Scheduled runs resolve dev themselves. head_sha describes the trigger on main.
    runs = api(f"{actions}/workflows/runtime-quality.yml/runs?event=schedule&status=completed&per_page=1")
    for run in runs["workflow_runs"]:
        return {"run": run["id"], "date": run["updated_at"], "result": run["conclusion"],
                "event": "schedule", "branch": "dev"}


def desktop(actions):
    # A skipped job or a failure during setup gives no evidence about the ZIP.
    runs = api(f"{actions}/workflows/windows.yml/runs?status=completed&per_page=10")
    for run in runs["workflow_runs"]:
        if str(run["id"]) == os.getenv("GITHUB_RUN_ID"):
            continue
        jobs = api(f"{actions}/runs/{run['id']}/jobs?per_page=100")
        for job in jobs["jobs"]:
            if job["name"] != "Desktop E2E":
                continue
            for step in job.get("steps", []):
                if step["name"] == DESKTOP_STEP and step["conclusion"] in ("success", "failure"):
                    return {"run": run["id"], "job": job["id"], "date": step["completed_at"],
                            "result": step["conclusion"], "event": run["event"], "branch": run["head_branch"]}


def history(repo):
    results = {}
    for name, lookup in (("runtime", runtime), ("desktop", desktop)):
        try:
            results[name] = lookup(f"repos/{repo}/actions")
        except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as error:
            print(f"::warning::Could not read {name} history ({type(error).__name__})")
            results[name] = None
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(history(args.repo), indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
