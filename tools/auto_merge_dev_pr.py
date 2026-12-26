"""Auto-merge eligible owner PRs into dev after verified Windows CI success."""

import json
import os
import re
import subprocess
import sys
import time
from urllib.parse import urlencode

REPO = "cotrin8672/laztty"
OWNER = "cotrin8672"
ALLOWED_REPO_ID = 1481106377
ALLOWED_AUTHOR_ID = 64402144
TARGET_BASE = "dev"
WINDOWS_WORKFLOW = "windows.yml"
CHECK_JOB_NAME = "check"
ALLOWED_WORKFLOW_PATHS = {".github/workflows/windows.yml", ".github/workflows/auto-merge-ready.yml"}
MANUAL_REVIEW_PREFIXES = (".github/workflows/", ".github/actions/")
MANUAL_REVIEW_FILES = {
    ".github/renovate.json",
    "tools/ci_quality_checks.py",
    "tools/check_line_coverage.py",
    "tools/check_changed_coverage.py",
    "tools/quality_complexity.py",
    "tools/quality_summary.py",
    "tools/check_quality_mutants.py",
    "tools/test_inventory.py",
    "tools/check_windows_native.py",
    "tools/e2e_retry.py",
    "tools/check_test_execution.py",
    "tools/check_coverage_panes.py",
    "tools/distribution_desktop/pane_input.py",
    "tools/distribution_desktop/server.py",
    "tools/build_split_fixture_windows.py",
    "tools/split_managed_smoke.py",
    "tools/verified_pr_quality.py",
    "tools/auto_merge_dev_pr.py",
}
POST_MERGE_DISPATCHES = (
    ("windows-cargo-sources.yml", {"ref": TARGET_BASE}),
    ("windows-build-cache.yml", {"ref": TARGET_BASE}),
    ("quality.yml", {"ref": TARGET_BASE, "inputs": {"reuse_verified_merge": True}}),
)


class GhApiError(RuntimeError):
    def __init__(self, message, status=None):
        super().__init__(message)
        self.status = status


def gh_json(path, *, method="GET", payload=None, paginate=False):
    cmd = ["gh", "api", path]
    if method != "GET":
        cmd.extend(["--method", method])
    if paginate:
        cmd.extend(["--paginate", "--slurp"])
    stdin_data = json.dumps(payload) if payload is not None else None
    if payload is not None:
        cmd.extend(["--input", "-"])
    proc = subprocess.run(cmd, input=stdin_data, capture_output=True, text=True, encoding="utf-8", timeout=30)
    if proc.returncode != 0:
        status = None
        match = re.search(r"\bHTTP (\d{3})\b", proc.stderr or "")
        if match:
            status = int(match.group(1))
        elif proc.stdout:
            try:
                body = json.loads(proc.stdout)
                if isinstance(body, dict) and str(body.get("status", "")).isdigit():
                    status = int(body["status"])
            except ValueError:
                pass
        raise GhApiError((proc.stderr or proc.stdout or f"gh api failed ({proc.returncode})").strip(), status=status)
    return json.loads(proc.stdout) if proc.stdout.strip() else None


def parse_workflow_run_event(event):
    run = event.get("workflow_run")
    if not isinstance(run, dict):
        return None, "missing workflow_run payload"
    if run.get("event") != "pull_request":
        return None, f"unsupported triggering event: {run.get('event')}"
    if run.get("conclusion") != "success":
        return None, f"workflow_run conclusion is {run.get('conclusion')}"

    event_repo = event.get("repository")
    if isinstance(event_repo, dict) and event_repo.get("id") != ALLOWED_REPO_ID:
        return None, "event repository id mismatch"
    repo = run.get("repository") or event_repo or {}
    head_repo = run.get("head_repository") or {}
    if repo.get("id") != ALLOWED_REPO_ID or head_repo.get("id") != ALLOWED_REPO_ID:
        return None, "repository or head_repository id mismatch"
    if repo.get("full_name") and repo["full_name"] != REPO:
        return None, f"unexpected repository: {repo['full_name']}"

    raw_path = run.get("path") or (event.get("workflow") or {}).get("path") or ""
    if raw_path.split("@", 1)[0] not in ALLOWED_WORKFLOW_PATHS:
        return None, f"unsupported workflow path: {raw_path}"
    head_branch, head_sha = run.get("head_branch"), run.get("head_sha")
    if not head_branch or not head_sha:
        return None, "missing head_branch or head_sha"
    return (head_branch, head_sha), None


def pr_matches_policy(pr, head_branch, head_sha):
    base, head = pr.get("base") or {}, pr.get("head") or {}
    return (
        pr.get("state") == "open"
        and pr.get("draft") is False
        and (pr.get("user") or {}).get("id") == ALLOWED_AUTHOR_ID
        and base.get("ref") == TARGET_BASE
        and (base.get("repo") or {}).get("id") == ALLOWED_REPO_ID
        and (head.get("repo") or {}).get("id") == ALLOWED_REPO_ID
        and head.get("ref") == head_branch
        and head.get("sha") == head_sha
    )


def find_candidate_pr(gh, head_branch, head_sha):
    query = urlencode({
        "state": "open", "base": TARGET_BASE, "head": f"{OWNER}:{head_branch}",
        "sort": "updated", "direction": "desc", "per_page": 10,
    })
    for pr in gh(f"repos/{REPO}/pulls?{query}") or []:
        if pr_matches_policy(pr, head_branch, head_sha):
            return pr
    return None


def fetch_mergeable_pr(gh, number, head_branch, head_sha, *, retries=4, delay=2.0, sleep=time.sleep):
    pr = None
    for attempt in range(retries):
        pr = gh(f"repos/{REPO}/pulls/{number}")
        if not pr_matches_policy(pr, head_branch, head_sha):
            return None, f"PR #{number} no longer satisfies policy"
        if pr.get("mergeable") is not None and pr.get("mergeable_state") != "unknown":
            break
        if attempt + 1 < retries:
            sleep(delay)
    if pr is None or pr.get("mergeable") is None or pr.get("mergeable_state") == "unknown":
        return None, f"PR #{number} mergeability remained unknown"
    if pr.get("mergeable") is not True or pr.get("mergeable_state") not in {"clean", "unstable"}:
        return None, f"PR #{number} not cleanly mergeable ({pr.get('mergeable')}, {pr.get('mergeable_state')})"
    return pr, None


def verify_windows_run(gh, pr_number, head_sha):
    query = urlencode({"event": "pull_request", "head_sha": head_sha, "per_page": 20})
    runs = gh(f"repos/{REPO}/actions/workflows/{WINDOWS_WORKFLOW}/runs?{query}")
    latest_match = None
    for run in (runs or {}).get("workflow_runs") or []:
        if run.get("event") != "pull_request" or run.get("head_sha") != head_sha:
            continue
        if (run.get("head_repository") or {}).get("id") != ALLOWED_REPO_ID:
            continue
        for assoc in run.get("pull_requests") or []:
            if (
                assoc.get("number") == pr_number
                and (assoc.get("base") or {}).get("ref") == TARGET_BASE
                and ((assoc.get("base") or {}).get("repo") or {}).get("id") == ALLOWED_REPO_ID
                and (assoc.get("head") or {}).get("sha") == head_sha
            ):
                latest_match = (run, assoc)
                break
        if latest_match is not None:
            break
    if latest_match is None:
        return f"no Windows PR run associated with PR #{pr_number} at {head_sha}"

    run, assoc = latest_match
    if run.get("status") != "completed" or run.get("conclusion") != "success":
        return f"latest Windows PR run {run.get('id')} is not green ({run.get('conclusion')})"

    dev_sha = ((gh(f"repos/{REPO}/git/ref/heads/{TARGET_BASE}") or {}).get("object") or {}).get("sha")
    tested_base_sha = (assoc.get("base") or {}).get("sha")
    if not dev_sha or tested_base_sha != dev_sha:
        return f"Windows run tested base {tested_base_sha}, current {TARGET_BASE} is {dev_sha}"

    jobs = (gh(f"repos/{REPO}/actions/runs/{run['id']}/jobs?per_page=100") or {}).get("jobs") or []
    check_jobs = [job for job in jobs if job.get("name") == CHECK_JOB_NAME]
    if not check_jobs or any(
        job.get("status") != "completed" or job.get("conclusion") != "success"
        for job in check_jobs
    ):
        return f"aggregate '{CHECK_JOB_NAME}' job did not succeed in run {run.get('id')}"
    return None


def requires_manual_review(path):
    normalized = path.lstrip("/").casefold()
    return normalized in MANUAL_REVIEW_FILES or normalized.startswith(MANUAL_REVIEW_PREFIXES)


def verify_pr_files(gh, pr_number, expected_count):
    if not isinstance(expected_count, int) or expected_count <= 0:
        return f"invalid changed_files count: {expected_count}"
    pages = gh(f"repos/{REPO}/pulls/{pr_number}/files?per_page=100", paginate=True) or []
    files = [entry for page in pages for entry in page]
    if len(files) != expected_count:
        return f"PR file list incomplete ({len(files)} != {expected_count})"
    for entry in files:
        filename, previous = entry.get("filename"), entry.get("previous_filename")
        if not filename:
            return "PR file entry missing filename"
        if requires_manual_review(filename):
            return f"manual review required for {filename}"
        if previous and requires_manual_review(previous):
            return f"manual review required for renamed path {previous}"
    return None


def merge_and_dispatch(gh, pr_number, head_sha):
    try:
        result = gh(
            f"repos/{REPO}/pulls/{pr_number}/merge",
            method="PUT",
            payload={"sha": head_sha, "merge_method": "merge"},
        )
    except GhApiError as exc:
        if exc.status in (405, 409):
            return False, f"skipped stale merge race (HTTP {exc.status}): {exc}"
        raise
    if not isinstance(result, dict) or result.get("merged") is not True:
        raise RuntimeError(f"merge response did not confirm merged=true: {result!r}")

    merge_sha = result["sha"]
    failures = []
    for workflow, payload in POST_MERGE_DISPATCHES:
        try:
            gh(f"repos/{REPO}/actions/workflows/{workflow}/dispatches", method="POST", payload=payload)
        except Exception as exc:
            failures.append(f"{workflow}: {exc}")
    if failures:
        raise RuntimeError(
            f"PR #{pr_number} merged as {merge_sha}. Post-merge dispatch failed: " + ", ".join(failures)
        )
    return True, f"merged PR #{pr_number} ({merge_sha})"


def auto_merge_dev_pr(event, gh=gh_json, sleep=time.sleep):
    parsed, reason = parse_workflow_run_event(event)
    if reason:
        return False, reason
    head_branch, head_sha = parsed
    candidate = find_candidate_pr(gh, head_branch, head_sha)
    if not candidate:
        return False, f"no eligible open {TARGET_BASE} PR for {OWNER}:{head_branch} at {head_sha}"
    pr_number = candidate["number"]
    pr, reason = fetch_mergeable_pr(gh, pr_number, head_branch, head_sha, sleep=sleep)
    if reason:
        return False, reason
    reason = verify_windows_run(gh, pr_number, head_sha) or verify_pr_files(
        gh, pr_number, pr.get("changed_files")
    )
    if reason:
        return False, reason
    return merge_and_dispatch(gh, pr_number, head_sha)


def main():
    event_path = os.environ.get("GITHUB_EVENT_PATH")
    if not event_path or not os.environ.get("GH_TOKEN"):
        print("GITHUB_EVENT_PATH and GH_TOKEN are required", file=sys.stderr)
        return 1
    try:
        with open(event_path, encoding="utf-8") as fh:
            merged, message = auto_merge_dev_pr(json.load(fh))
        print(f"{'Merged' if merged else 'Skipped'}: {message}")
        return 0
    except Exception as exc:
        print(f"Auto-merge failed: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
