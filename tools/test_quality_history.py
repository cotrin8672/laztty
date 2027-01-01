import io
import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch
import zipfile

import quality_history as history


def zipped(files):
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as archive:
        for name, text in files.items():
            archive.writestr(name, text)
    return data.getvalue()


class QualityHistory(unittest.TestCase):
    def test_cache_sample_keeps_the_binary_timeout_for_log_archives(self):
        done = subprocess.CompletedProcess([], 0, stdout=b"{}")
        with patch.object(history.subprocess, "run", return_value=done) as run:
            history.cache_api("repos/o/r/actions/runs/1/logs", binary=True)
            history.cache_api("repos/o/r/actions/cache/usage")
        self.assertEqual([call.kwargs["timeout"] for call in run.call_args_list], [60, 10])

    def test_runtime_logs_are_read_from_every_log_artifact(self):
        artifacts = {"artifacts": [
            {"id": 1, "name": "runtime-quality-logs-loom-and-fuzz"},
            {"id": 2, "name": "runtime-quality-logs-asan"},
            {"id": 3, "name": "fuzz-failure"},
            {"id": 4, "name": "runtime-quality-logs-old", "expired": True},
        ]}
        loom = zipped({"loom.log": "test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured\n",
                       "apc-stream-fuzz.log": "#10\tDONE   cov: 5 ft: 6 corp: 2/3b\nDone 10 runs in 1 second(s)\n"})
        asan = zipped({"address-sanitizer.log": "test result: ok. 90 passed; 0 failed; 2 ignored; 0 measured\n"})
        with patch.object(history, "api", side_effect=[artifacts, loom, asan]) as api:
            methods = history.runtime_logs("actions", 17)
        self.assertEqual([call.args[0] for call in api.call_args_list[1:]],
                         ["actions/artifacts/1/zip", "actions/artifacts/2/zip"])
        self.assertEqual(methods["loom"], {"passed": 6, "failed": 0, "ignored": 0})
        self.assertEqual(methods["asan"]["ignored"], 2)
        self.assertEqual(methods["fuzz"]["apc_stream"]["executions"], 10)
        with patch.object(history, "api", return_value={"artifacts": []}):
            self.assertIsNone(history.runtime_logs("actions", 18))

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
        responses = [scheduled, subprocess.TimeoutExpired("gh", 15), {"artifacts": []}, empty, empty, windows, skipped, setup, verified]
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
        responses = [empty, empty, manual, jobs, {"artifacts": []}, subprocess.TimeoutExpired("gh", 15)]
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
            "fuzz · apc_stream": "skipped", "fuzz · orzma_wire / orzma_deflate": None, "fuzz · resume_stream": None, "fuzz · pane_navigation": None,
            "fuzz · session_wire": None,
        })

    def test_pending_schedule_is_not_reported_as_never_run(self):
        responses = [{"workflow_runs": []}, {"workflow_runs": [{"id": 19}]}]
        with patch.object(history, "api", side_effect=responses):
            self.assertEqual(history.runtime("actions"), {"result": "no_completed_runs"})

    def test_runtime_history_keeps_resume_result_and_sibling_jobs(self):
        steps = [
            ("Replay geometry, APC, OSC 7577 and pane navigation corpora", "success"),
            ("Model the session server wake", "success"),
            ("Generate bounded geometry cases", "success"),
            ("Vary chunk boundaries for valid registered-pane APC operations", "success"),
            ("Fuzz Orzma APC control headers and compressed documents", "success"),
            ("Vary OSC 7577 read boundaries alongside normal terminal output", "failure"),
            ("Compare pane navigation with a cell grid after layout and focus changes", "skipped"),
            ("Exercise session deltas, recovery and image caches over both codecs", "skipped"),
        ]
        jobs = {"jobs": [
            {"name": "address-sanitizer", "id": 12, "conclusion": "success", "steps": [
                {"name": "Test the terminal core and Ghostty wrapper with Rust AddressSanitizer",
                 "conclusion": "success"}]},
            {"name": "loom-and-fuzz", "id": 13, "conclusion": "failure", "steps": [
                {"name": name, "conclusion": status} for name, status in steps]},
        ]}
        with patch.object(history, "api", return_value=jobs):
            result = history.runtime_jobs("actions", 17)
        self.assertEqual(result["address-sanitizer"], {"id": 12, "result": "success", "steps": {"ASan": "success"}})
        self.assertEqual(result["loom-and-fuzz"], {"id": 13, "result": "failure", "steps": {
            "Corpus": "success", "Loom": "success", "fuzz · grid_placement": "success",
            "fuzz · apc_stream": "success", "fuzz · orzma_wire / orzma_deflate": "success",
            "fuzz · resume_stream": "failure",
            "fuzz · pane_navigation": "skipped",
            "fuzz · session_wire": "skipped",
        }})

    def test_previous_corpus_names_do_not_invent_resume_fuzz_results(self):
        for step in (
            "Replay the geometry, registered-pane APC and pane navigation corpora",
            "Replay geometry, terminal stream and pane navigation corpora",
        ):
            jobs = {"jobs": [{"name": "loom-and-fuzz", "id": 13, "conclusion": "success",
                              "steps": [{"name": step, "conclusion": "success"}]}]}
            with self.subTest(step=step), patch.object(history, "api", return_value=jobs):
                details = history.runtime_jobs("actions", 17)["loom-and-fuzz"]["steps"]
            self.assertEqual(details["Corpus"], "success")
            self.assertIsNone(details["fuzz · resume_stream"])

    def test_runtime_steps_match_workflow(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/runtime-quality.yml"
        source = workflow.read_text(encoding="utf-8")
        for name, checks in history.RUNTIME_CHECKS.items():
            self.assertIn(f"\n  {name}:\n", source)
            job = source.split(f"\n  {name}:\n", 1)[1].split("\n\n  ", 1)[0]
            for step in checks.values():
                self.assertIn(f"- name: {step}\n", job)

    def test_runtime_replay_and_failure_artifacts_cover_all_replayed_targets(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/runtime-quality.yml"
        source = workflow.read_text(encoding="utf-8")
        job = source.split("\n  loom-and-fuzz:\n", 1)[1].split("\n\n  ", 1)[0]
        replay = job.split(f"- name: {history.RUNTIME_CORPUS_STEP}\n", 1)[1].split("\n      - ", 1)[0]
        upload = job.split("- uses: actions/upload-artifact@", 1)[1]
        targets = {"grid_placement": "grid_fuzz", "apc_stream": "apc_fuzz",
                   "resume_stream": "resume_fuzz", "pane_navigation": "navigation_fuzz", "session_wire": "wire_fuzz"}
        guard = next(line.strip() for line in replay.splitlines() if line.strip().startswith("for test in "))
        self.assertCountEqual(guard.removeprefix("for test in ").removesuffix("; do").split(),
                              [f"replays_{target}_corpus" for target in targets])
        self.assertIn("name: fuzz-failure", upload)
        for target, step_id in targets.items():
            with self.subTest(target=target):
                self.assertIn(f"steps.{step_id}.outcome == 'failure'", upload)
                self.assertIn(f"fuzz/artifacts/{target}/", upload)
                self.assertIn(f"/{target.replace('_', '-')}-fuzz.log", upload)
