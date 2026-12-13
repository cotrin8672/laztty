import os
import subprocess
import unittest
from unittest.mock import patch

import quality_history as history


class QualityHistory(unittest.TestCase):
    def test_scheduled_dev_and_actual_pr_step_are_independent_of_trigger_results(self):
        scheduled = {"workflow_runs": [{"id": 15, "head_sha": "main-trigger", "head_branch": "main",
                                        "updated_at": "2026-12-10T01:00:00Z", "conclusion": "failure"}]}
        windows = {"workflow_runs": [{"id": i, "event": "pull_request", "head_branch": "topic",
                                      "conclusion": "failure"} for i in (14, 13, 12, 11)]}
        skipped = {"jobs": [{"name": "Desktop E2E", "conclusion": "skipped"}]}
        setup = {"jobs": [{"name": "Desktop E2E", "steps": [
            {"name": history.DESKTOP_STEP, "conclusion": "skipped"}]}]}
        verified = {"jobs": [{"name": "Desktop E2E", "id": 72, "steps": [
            {"name": history.DESKTOP_STEP, "conclusion": "success", "completed_at": "2026-12-11T01:00:00Z"}]}]}
        with patch.dict(os.environ, GITHUB_RUN_ID="14"), \
                patch.object(history, "api", side_effect=[scheduled, windows, skipped, setup, verified]) as api:
            results = history.history("owner/repo")
        self.assertIn("event=schedule&status=completed", api.call_args_list[0].args[0])
        self.assertIn("/runs/11/jobs", api.call_args.args[0])
        self.assertEqual(results["runtime"], {"run": 15, "date": "2026-12-10T01:00:00Z",
                                              "result": "failure", "event": "schedule", "branch": "dev"})
        self.assertEqual(results["desktop"], {"run": 11, "job": 72, "date": "2026-12-11T01:00:00Z",
                                              "result": "success", "event": "pull_request", "branch": "topic"})

    def test_no_results_or_api_failure_leave_history_unavailable(self):
        responses = [subprocess.TimeoutExpired("gh", 6), {"workflow_runs": []}]
        with patch.object(history, "api", side_effect=responses) as api, patch("builtins.print"):
            self.assertEqual(history.history("owner/repo"), {"runtime": None, "desktop": None})
            self.assertEqual(api.call_count, 2)
