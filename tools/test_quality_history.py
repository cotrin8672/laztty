import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

import quality_history as history


class QualityHistory(unittest.TestCase):
    def test_desktop_history_requires_shard_reports_even_if_motion_passed(self):
        runs = {"workflow_runs": [{"id": 35, "event": "pull_request", "head_branch": "topic"}]}
        motion = {"name": "Desktop E2E (session)", "id": 41, "steps": [
            {"name": history.DESKTOP_STEP, "conclusion": "success", "completed_at": "earlier"}]}
        for result in ("success", "failure", "skipped"):
            gate = {"name": "check", "id": 42, "conclusion": "failure", "steps": [
                {"name": history.DESKTOP_REPORTS, "conclusion": result, "completed_at": "later"}]}
            with self.subTest(result=result), patch.object(history, "api", side_effect=[runs, {"jobs": [motion, gate]}]):
                entry = history.desktop("actions")
                if result == "skipped":
                    self.assertIsNone(entry)
                else:
                    self.assertEqual((entry["result"], entry["job"], entry["date"]), (result, 42, "later"))

    def test_scheduled_dev_and_actual_pr_step_are_independent_of_trigger_results(self):
        scheduled = {"workflow_runs": [{"id": 15, "head_sha": "main-trigger", "head_branch": "main",
                                        "updated_at": "2026-12-10T01:00:00Z", "conclusion": "failure"}]}
        windows = {"workflow_runs": [{"id": i, "event": "pull_request", "head_branch": "topic",
                                      "conclusion": "failure"} for i in (14, 13, 12, 11)]}
        skipped = {"jobs": [{"name": "Desktop E2E", "conclusion": "skipped"}]}
        setup = {"jobs": [{"name": "Desktop E2E", "steps": [
            {"name": history.DESKTOP_STEP, "conclusion": "skipped"}]}]}
        verified = {"jobs": [{"name": "Desktop E2E", "id": 72, "steps": [
            {"name": history.PREVIOUS_DESKTOP_STEP, "conclusion": "success", "completed_at": "2026-12-11T01:00:00Z"}]}]}
        empty = {"workflow_runs": []}
        responses = [scheduled, subprocess.TimeoutExpired("gh", 15), empty, empty, windows, skipped, setup, verified]
        with patch.dict(os.environ, GITHUB_RUN_ID="14"), patch("builtins.print"), \
                patch.object(history, "api", side_effect=responses) as api:
            results = history.history("owner/repo")
        self.assertIn("event=schedule&status=completed", api.call_args_list[0].args[0])
        self.assertIn("/runs/11/jobs", api.call_args.args[0])
        self.assertEqual(results["runtime"], {"run": 15, "date": "2026-12-10T01:00:00Z",
                                              "result": "failure", "event": "schedule", "branch": "dev"})
        self.assertEqual(results["desktop"], {"run": 11, "job": 72, "date": "2026-12-11T01:00:00Z",
                                              "result": "success", "event": "pull_request", "branch": "topic"})

    def test_no_scheduled_runs_is_distinct_from_manual_run_or_api_failure(self):
        empty = {"workflow_runs": []}
        manual = {"workflow_runs": [{"id": 16, "head_branch": "topic", "head_sha": "manual-sha",
                                     "updated_at": "2026-12-11T01:00:00Z", "conclusion": "failure"}]}
        jobs = {"jobs": [
            {"name": "address-sanitizer", "id": 12, "conclusion": "skipped"},
            {"name": "loom-and-fuzz", "id": 13, "conclusion": "failure", "steps": [
                {"name": "Model the session server wake", "conclusion": "success"},
                {"name": "Generate bounded geometry cases", "conclusion": "failure"},
                {"name": "Vary chunk boundaries for valid registered-pane APC operations", "conclusion": "skipped"},
            ]},
        ]}
        responses = [empty, empty, manual, jobs, subprocess.TimeoutExpired("gh", 15)]
        with patch.object(history, "api", side_effect=responses) as api, patch("builtins.print"):
            results = history.history("owner/repo")
        self.assertIn("event=workflow_dispatch", api.call_args_list[2].args[0])
        self.assertEqual(results["runtime"], {"result": "no_runs"})
        self.assertIsNone(results["desktop"])
        self.assertEqual(results["manual"]["sha"], "manual-sha")
        details = results["manual"]["jobs"]
        self.assertEqual(details["address-sanitizer"]["steps"]["ASan"], "skipped")
        self.assertEqual(details["loom-and-fuzz"]["result"], "failure")
        self.assertEqual(details["loom-and-fuzz"]["steps"], {
            "Corpus": None, "Loom": "success", "fuzz · grid_placement": "failure",
            "fuzz · apc_stream": "skipped", "fuzz · pane_navigation": None,
        })

    def test_pending_schedule_is_not_reported_as_never_run(self):
        responses = [{"workflow_runs": []}, {"workflow_runs": [{"id": 19}]}]
        with patch.object(history, "api", side_effect=responses):
            self.assertEqual(history.runtime("actions"), {"result": "no_completed_runs"})

    def test_runtime_steps_match_workflow(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/runtime-quality.yml"
        source = workflow.read_text(encoding="utf-8")
        for name, checks in history.RUNTIME_CHECKS.items():
            self.assertIn(f"\n  {name}:\n", source)
            job = source.split(f"\n  {name}:\n", 1)[1].split("\n\n  ", 1)[0]
            for step in checks.values():
                self.assertIn(f"- name: {step}\n", job)
