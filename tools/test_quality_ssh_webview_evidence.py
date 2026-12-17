"""Exercise the evidence used by the real SSH WebView CI step."""

import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

from ssh_webview_evidence import NAMES_PREFIX, UIA_PREFIX, UIA_STAGES, probe_consent, verify_click
from ci_quality_checks import required_jobs


class SshWebViewEvidenceTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.log = self.root / "uia.log"
        self.record = Mock()

    def write_progress(self, stages, suffix=""):
        self.log.write_text("".join(f"{UIA_PREFIX}{stage}\n" for stage in stages) + suffix,
                            encoding="utf-8")

    def test_denied_helper_timeout_keeps_the_original_failure_and_first_missing_stage(self):
        self.write_progress(UIA_STAGES[:3], UIA_PREFIX + "element_resolved")
        timeout = subprocess.TimeoutExpired("private desktop client", 15)
        process = Mock()
        process.wait.side_effect = [timeout, 1]
        with self.assertRaises(subprocess.TimeoutExpired) as caught:
            probe_consent(lambda: process, self.log, self.record)
        self.assertIs(caught.exception, timeout)
        process.terminate.assert_called_once_with()
        self.assertEqual([c.args for c in process.wait.call_args_list], [(15,), (5,)])
        report = self.record.call_args.kwargs
        self.assertEqual(report["last_stage"], "types_loaded")
        self.assertEqual(report["first_missing"], "element_resolved")
        self.assertIsNone(report["exit_code"])

    def test_helper_timeout_before_script_and_cleanup_error_does_not_replace_it(self):
        initial = subprocess.TimeoutExpired("private desktop client", 15)
        process = Mock()
        process.wait.side_effect = [initial, subprocess.TimeoutExpired("cleanup", 5)]
        with self.assertRaises(subprocess.TimeoutExpired) as caught:
            probe_consent(lambda: process, self.log, self.record)
        self.assertIs(caught.exception, initial)
        report = self.record.call_args.kwargs
        self.assertIsNone(report["last_stage"])
        self.assertEqual(report["first_missing"], "script_started")
        self.assertEqual(report["read_error"], "FileNotFoundError")
        self.assertEqual(report["cleanup_error"], "TimeoutExpired")

    def test_success_requires_real_names_and_records_all_stages(self):
        self.write_progress(UIA_STAGES, NAMES_PREFIX + '["shared SSH session", "JavaScript"]\n')
        process = Mock()
        process.wait.return_value = 0
        names = probe_consent(lambda: process, self.log, self.record)
        self.assertEqual(names, ["shared SSH session", "JavaScript"])
        process.wait.assert_called_once_with(15)
        process.terminate.assert_not_called()
        self.assertEqual(self.record.call_args.kwargs["last_stage"], "names_written")
        self.assertIsNone(self.record.call_args.kwargs["first_missing"])

    def test_bad_exit_or_output_fails_without_uploading_ui_text(self):
        for status, suffix in [(1, "some private text\n"), (0, NAMES_PREFIX + "null")]:
            self.write_progress(UIA_STAGES[:4], suffix)
            process = Mock()
            process.wait.return_value = status
            with self.assertRaisesRegex(RuntimeError, "consent UI Automation helper"):
                probe_consent(lambda: process, self.log, self.record)
            self.assertNotIn(suffix, str(self.record.call_args))

    def test_cancelled_dom_gesture_still_fails_even_when_page_paints_green(self):
        hit = dict(id="accepted", x=-1, y=-1, events=[
            ["mousedown", 108, 57], ["mouseover", -1, -1], ["mouseup", -1, -1],
        ])
        (self.root / "click.json").write_text(json.dumps(hit), encoding="utf-8")
        with self.assertRaises(AssertionError):
            verify_click(lambda: None, self.root, "accepted", self.record)
        self.assertEqual(self.record.call_args.args, ("directory click failed",))
        self.assertTrue(self.record.call_args.kwargs["painted"])
        self.assertEqual(self.record.call_args.kwargs["click"], hit)

    def test_marker_timeout_keeps_current_partial_dom_evidence_but_not_a_stale_click(self):
        stale = dict(id="parallel", x=108, y=57)
        current = dict(id="replacement", events=[["mousedown", 108, 57]])
        for file, data in (("click.json", stale), ("pointer.json", current)):
            (self.root / file).write_text(json.dumps(data), encoding="utf-8")
        error = RuntimeError("Timed out waiting for replacement-click")

        def wait():
            raise error

        with self.assertRaises(RuntimeError) as caught:
            verify_click(wait, self.root, "replacement", self.record)
        self.assertIs(caught.exception, error)
        self.assertEqual(self.record.call_args.kwargs, dict(painted=False, click=None, pointer=current))

    def test_marker_cannot_make_another_guest_or_truncated_rpc_pass(self):
        for invalid in ('{"id":"previous","x":108,"y":57}', '{"id":"current",'):
            (self.root / "click.json").write_text(invalid, encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "missing click RPC"):
                verify_click(lambda: None, self.root, "current", self.record)

    def test_positive_dom_with_correct_id_succeeds(self):
        hit = dict(id="accepted", x=108, y=57, events=[
            ["mousedown", 108, 57], ["mouseup", 108, 57],
        ])
        (self.root / "click.json").write_text(json.dumps(hit), encoding="utf-8")
        verify_click(lambda: None, self.root, "accepted", self.record)
        self.record.assert_called_once_with("directory click", **hit)

    def test_new_harness_module_selects_its_real_windows_ci_job(self):
        for event in ("pull_request", "merge_group"):
            paths = ["tools/ssh_webview_evidence.py"]
            self.assertIn("host-coverage", required_jobs("all", event, paths))
            self.assertIn("changed-coverage", required_jobs("all", event, paths))


if __name__ == "__main__":
    unittest.main()
