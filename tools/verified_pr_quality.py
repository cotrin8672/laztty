"""Print the successful PR run for an identical dev merge, or nothing on a miss."""

import json
import re
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def verified_run(repo, merge, before):
    # Requiring exactly one merge on top of before also preserves the path-based
    # coverage and Miri selection used when testing the PR against that base.
    parents = git("show", "-s", "--format=%P", merge).split()
    if len(parents) != 2 or parents[0] != before:
        return None
    head = parents[1]
    tree = git("rev-parse", f"{merge}^{{tree}}")

    def api(path):
        return json.loads(subprocess.check_output(
            ["gh", "api", f"repos/{repo}/{path}"], encoding="utf-8", timeout=15))

    pulls = api(f"commits/{merge}/pulls")
    if not any(pr["merged_at"] and pr["merge_commit_sha"] == merge
               and pr["base"]["ref"] == "dev" and pr["head"]["sha"] == head for pr in pulls):
        return None

    # Actions indexes PR runs by head SHA. The mutation artifact records the
    # synthetic merge SHA actually checked out by the quality workflow.
    runs = api(f"actions/workflows/windows.yml/runs?event=pull_request&head_sha={head}&per_page=5")
    for run in runs["workflow_runs"]:
        if run["conclusion"] != "success":
            continue
        artifacts = api(f"actions/runs/{run['id']}/artifacts?per_page=100")
        for artifact in artifacts["artifacts"]:
            match = re.fullmatch(r"core-mutations-([0-9a-f]{40})", artifact["name"])
            if not match or artifact["expired"]:
                continue
            tested = api(f"git/commits/{match[1]}")
            if [p["sha"] for p in tested["parents"]] == parents and tested["tree"]["sha"] == tree:
                return run["html_url"]
    return None


if __name__ == "__main__":
    try:
        print(verified_run(*sys.argv[1:]) or "")
    except (subprocess.SubprocessError, OSError, ValueError, KeyError, TypeError) as error:
        print(f"PR verification unavailable; running quality checks: {error}", file=sys.stderr)
