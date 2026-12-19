"""Unit tests for tools/auto_merge_dev_pr.py."""

import unittest

import auto_merge_dev_pr as am

HEAD_SHA, DEV_SHA, MERGE_SHA = "a" * 40, "b" * 40, "c" * 40


def make_event(**overrides):
    run = {
        "event": "pull_request", "conclusion": "success",
        "path": ".github/workflows/windows.yml@refs/heads/dev",
        "head_branch": "codex/topic", "head_sha": HEAD_SHA,
        "repository": {"id": am.ALLOWED_REPO_ID, "full_name": am.REPO},
        "head_repository": {"id": am.ALLOWED_REPO_ID, "full_name": am.REPO},
    }
    run.update(overrides)
    return {"workflow_run": run, "repository": {"id": am.ALLOWED_REPO_ID}}


def make_pr(**overrides):
    pr = {
        "number": 42, "state": "open", "draft": False, "user": {"id": am.ALLOWED_AUTHOR_ID},
        "base": {"ref": "dev", "sha": DEV_SHA, "repo": {"id": am.ALLOWED_REPO_ID}},
        "head": {"ref": "codex/topic", "sha": HEAD_SHA, "repo": {"id": am.ALLOWED_REPO_ID}},
        "mergeable": True, "mergeable_state": "clean", "changed_files": 2,
    }
    pr.update(overrides)
    return pr


def make_run(run_id=900, conclusion="success", pr_number=42, base_ref="dev", base_sha=DEV_SHA):
    return {
        "id": run_id, "event": "pull_request", "status": "completed", "conclusion": conclusion,
        "head_sha": HEAD_SHA, "head_repository": {"id": am.ALLOWED_REPO_ID},
        "pull_requests": [{
            "number": pr_number,
            "base": {"ref": base_ref, "sha": base_sha, "repo": {"id": am.ALLOWED_REPO_ID}},
            "head": {"sha": HEAD_SHA},
        }],
    }


def make_gh(*, pulls=None, pr_responses=None, runs=None, dev_sha=DEV_SHA, jobs=None,
            file_pages=None, merge_result=None, dispatch_errors=None):
    calls, pr_queue = [], list(pr_responses if pr_responses is not None else [make_pr()])
    dispatch_errors = dict(dispatch_errors or {})

    def gh(path, *, method="GET", payload=None, paginate=False):
        calls.append((method, path, payload, paginate))
        if method == "GET" and "/pulls?" in path:
            return pulls if pulls is not None else [make_pr()]
        if method == "GET" and path.endswith("/pulls/42"):
            return pr_queue.pop(0) if len(pr_queue) > 1 else pr_queue[0]
        if method == "GET" and "/actions/workflows/windows.yml/runs?" in path:
            return {"workflow_runs": runs if runs is not None else [make_run()]}
        if method == "GET" and path.endswith("/git/ref/heads/dev"):
            return {"object": {"sha": dev_sha}}
        if method == "GET" and "/actions/runs/" in path and "/jobs" in path:
            return {"jobs": jobs if jobs is not None else [{"name": "check", "status": "completed", "conclusion": "success"}]}
        if method == "GET" and path.endswith("/pulls/42/files?per_page=100"):
            return file_pages if file_pages is not None else [[{"filename": "src/a.rs"}], [{"filename": "src/b.rs"}]]
        if method == "PUT" and path.endswith("/pulls/42/merge"):
            if isinstance(merge_result, Exception):
                raise merge_result
            return merge_result if merge_result is not None else {"merged": True, "sha": MERGE_SHA}
        if method == "POST" and "/dispatches" in path:
            for wf, err in dispatch_errors.items():
                if wf in path:
                    raise err
            return None
        raise AssertionError(f"unexpected gh call: {method} {path}")

    return gh, calls


class AutoMergeDevPrTests(unittest.TestCase):
    def test_merges_after_unknown_retry_and_dispatches_post_merge_workflows(self):
        slept = []
        gh, calls = make_gh(pr_responses=[make_pr(mergeable=None, mergeable_state="unknown"), make_pr(mergeable_state="unstable")])
        merged, msg = am.auto_merge_dev_pr(
            make_event(path=".github/workflows/auto-merge-ready.yml"), gh=gh, sleep=slept.append
        )
        self.assertTrue(merged, msg)
        self.assertEqual(len(slept), 1)
        self.assertEqual(
            [c for c in calls if c[0] == "PUT"],
            [("PUT", f"repos/{am.REPO}/pulls/42/merge", {"sha": HEAD_SHA, "merge_method": "merge"}, False)],
        )
        self.assertEqual(
            [(c[1].split("/")[-2], c[2]) for c in calls if c[0] == "POST"],
            [
                ("windows-cargo-sources.yml", {"ref": "dev"}),
                ("windows-build-cache.yml", {"ref": "dev"}),
                ("quality.yml", {"ref": "dev", "inputs": {"reuse_verified_merge": True}}),
            ],
        )

    def test_skips_invalid_events_and_ineligible_prs(self):
        gh, calls = make_gh()
        for bad in ({"event": "push"}, {"conclusion": "failure"}, {"head_repository": {"id": 999}}, {"path": ".github/workflows/x.yml"}):
            self.assertFalse(am.auto_merge_dev_pr(make_event(**bad), gh=gh)[0])
        self.assertEqual(calls, [])

        for bad_pr in (
            make_pr(user={"id": 12345}),
            make_pr(draft=True),
            make_pr(head={"ref": "codex/topic", "sha": HEAD_SHA, "repo": {"id": 999}}),
            make_pr(head={"ref": "codex/topic", "sha": "f" * 40, "repo": {"id": am.ALLOWED_REPO_ID}}),
            make_pr(mergeable_state="behind"),
        ):
            gh, calls = make_gh(pulls=[bad_pr], pr_responses=[bad_pr])
            self.assertFalse(am.auto_merge_dev_pr(make_event(), gh=gh, sleep=lambda _: None)[0])
            self.assertFalse(any(c[0] == "PUT" for c in calls))

    def test_windows_run_checks_pr_association_latest_status_dev_sha_and_check_job(self):
        cases = (
            {"runs": [make_run(pr_number=99, base_ref="main")]},
            {"runs": [{**make_run(), "pull_requests": []}]},
            {"runs": [make_run(run_id=902, conclusion="failure"), make_run(run_id=901, conclusion="success")]},
            {"dev_sha": "d" * 40},
            {"jobs": [{"name": "check", "status": "completed", "conclusion": "failure"}]},
        )
        for kwargs in cases:
            gh, calls = make_gh(**kwargs)
            self.assertFalse(am.auto_merge_dev_pr(make_event(), gh=gh)[0])
            self.assertFalse(any(c[0] == "PUT" for c in calls))

    def test_manual_review_paths_and_incomplete_file_list_skip(self):
        for page in (
            [{"filename": ".github/workflows/windows.yml"}, {"filename": "src/a.rs"}],
            [{"filename": ".github/actions/setup/action.yml"}, {"filename": "src/a.rs"}],
            [{"filename": ".github/renovate.json"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/ci_quality_checks.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/check_line_coverage.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/check_test_execution.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/check_coverage_panes.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/e2e_retry.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/distribution_desktop/pane_input.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/quality_complexity.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/check_quality_mutants.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/verified_pr_quality.py"}, {"filename": "src/a.rs"}],
            [{"filename": "tools/auto_merge_dev_pr.py"}, {"filename": "src/a.rs"}],
            [{"filename": "src/renamed.rs", "previous_filename": ".github/workflows/old.yml"}, {"filename": "src/a.rs"}],
            [{"filename": "src/only_one.rs"}],
        ):
            gh, calls = make_gh(file_pages=[page])
            self.assertFalse(am.auto_merge_dev_pr(make_event(), gh=gh)[0])
            self.assertFalse(any(c[0] == "PUT" for c in calls))

    def test_merge_race_skips_auth_error_fails_and_dispatch_reports_both_failures(self):
        for status in (405, 409):
            gh, calls = make_gh(merge_result=am.GhApiError("stale", status=status))
            self.assertFalse(am.auto_merge_dev_pr(make_event(), gh=gh)[0])
            self.assertFalse(any(c[0] == "POST" for c in calls))

        gh, calls = make_gh(merge_result=am.GhApiError("forbidden", status=403))
        with self.assertRaises(am.GhApiError):
            am.auto_merge_dev_pr(make_event(), gh=gh)
        self.assertFalse(any(c[0] == "POST" for c in calls))

        gh, calls = make_gh(dispatch_errors={
            "windows-cargo-sources.yml": am.GhApiError("boom-1", status=500),
            "quality.yml": am.GhApiError("boom-2", status=500),
        })
        with self.assertRaises(RuntimeError) as ctx:
            am.auto_merge_dev_pr(make_event(), gh=gh)
        self.assertIn("windows-cargo-sources.yml", str(ctx.exception))
        self.assertIn("quality.yml", str(ctx.exception))
        self.assertEqual(sum(1 for c in calls if c[0] == "POST"), 3)


if __name__ == "__main__":
    unittest.main()
