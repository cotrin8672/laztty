"""Exercise the evidence used by the real SSH WebView CI step."""

import ctypes
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, call, patch

from ssh_webview_evidence import NAMES_PREFIX, UIA_PREFIX, UIA_STAGES, probe_consent, publish_rpc, verify_click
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
        self.assertFalse(self.log.exists())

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
        process.close.assert_called_once_with()

    def test_owned_handle_is_closed_once_even_when_cleanup_wait_times_out(self):
        # Use the real DesktopProcess on Linux, substituting just the native calls.
        window = Mock(WAIT_TIMEOUT=258)
        window.ProcessInfo.return_value = Mock(pid=5, thread=7, process=11)
        with patch.dict(sys.modules, psutil=Mock(), distribution_desktop=Mock(window=window)), \
                patch.object(ctypes, "windll", Mock(), create=True):
            from check_session_server_windows import DesktopProcess
            for last_status in (0, window.WAIT_TIMEOUT):
                with self.subTest(last_status=last_status):
                    window.reset_mock()
                    window.wait_process.side_effect = [window.WAIT_TIMEOUT, window.WAIT_TIMEOUT, last_status]
                    process = DesktopProcess("test", "probe", [], self.root, {}, self.log)
                    with self.assertRaises(subprocess.TimeoutExpired) as caught:
                        probe_consent(lambda: process, self.log, self.record)
                    self.assertEqual(caught.exception.timeout, 15)
                    window.terminate.assert_called_once_with(11, 1)
                    self.assertEqual(window.close_handle.call_args_list, [call(7), call(11)])

    def test_interruption_still_reaps_after_terminate_error_and_removes_private_log(self):
        self.write_progress(UIA_STAGES[:1], "private helper output")
        interrupt = KeyboardInterrupt()
        process = Mock()
        process.wait.side_effect = [interrupt, 1]
        process.terminate.side_effect = PermissionError("private path")
        with self.assertRaises(KeyboardInterrupt) as caught:
            probe_consent(lambda: process, self.log, self.record)
        self.assertIs(caught.exception, interrupt)
        self.assertEqual(process.wait.call_args_list, [call(15), call(5)])
        self.assertEqual(self.record.call_args.kwargs["cleanup_error"], "PermissionError")
        self.assertNotIn("private", str(self.record.call_args))
        self.assertFalse(self.log.exists())

    def test_unlink_and_record_errors_do_not_mask_a_failed_launch(self):
        failure = OSError("launch failed")
        self.record.side_effect = BrokenPipeError("private output")
        with patch.object(Path, "unlink", side_effect=PermissionError("private path")), \
                self.assertRaises(OSError) as caught:
            probe_consent(Mock(side_effect=failure), self.log, self.record)
        self.assertIs(caught.exception, failure)
        self.assertFalse(self.record.call_args.kwargs["started"])
        self.assertEqual(self.record.call_args.kwargs["unlink_error"], "PermissionError")
        self.assertNotIn("private", str(self.record.call_args))

    def test_success_requires_real_names_and_records_all_stages(self):
        self.write_progress(UIA_STAGES, NAMES_PREFIX + '["shared SSH session", "JavaScript"]\n')
        process = Mock()
        process.wait.return_value = 0
        names = probe_consent(lambda: process, self.log, self.record)
        self.assertEqual(names, ["shared SSH session", "JavaScript"])
        process.wait.assert_called_once_with(15)
        process.terminate.assert_not_called()
        self.assertFalse(self.log.exists())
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
            self.assertFalse(self.log.exists())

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
        self.assertEqual(self.record.call_args.kwargs, dict(
            painted=False, click=None, pointer=current, click_error="UnexpectedPage", pointer_error=None,
        ))

    def test_marker_cannot_make_another_guest_or_truncated_rpc_pass(self):
        for invalid in ('{"id":"previous","x":108,"y":57}', '{"id":"current",'):
            (self.root / "click.json").write_text(invalid, encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "missing click RPC"):
                verify_click(lambda: None, self.root, "current", self.record)

    def test_click_diagnostics_keep_the_original_read_error_without_rereading(self):
        # If the click changes after the check, do not report a later valid file.
        with patch.object(Path, "read_text", side_effect=[PermissionError("private path"), '{"id":']) as read:
            with self.assertRaisesRegex(AssertionError, "missing click RPC"):
                verify_click(lambda: None, self.root, "current", self.record)
        self.assertEqual(read.call_count, 2)
        self.assertEqual(self.record.call_args.kwargs, dict(
            painted=True, click=None, pointer=None, click_error="PermissionError", pointer_error="JSONDecodeError",
        ))
        self.assertNotIn("private", str(self.record.call_args))

    def test_report_failure_cannot_mask_paint_timeout(self):
        self.record.side_effect = BrokenPipeError()
        timeout = TimeoutError("paint")
        with self.assertRaises(TimeoutError) as caught:
            verify_click(Mock(side_effect=timeout), self.root, "current", self.record)
        self.assertIs(caught.exception, timeout)

    def test_failed_publication_preserves_previous_complete_file_and_removes_staging_file(self):
        path = self.root / "click.json"
        old = dict(id="old", x=10, y=20)
        new = dict(id="new", x=30, y=40)
        publish_rpc(path, old)

        def fail_replace(source, destination):
            self.assertEqual(Path(source).parent, self.root)
            self.assertEqual(json.loads(Path(source).read_text()), new)
            self.assertEqual(json.loads(Path(destination).read_text()), old)
            raise PermissionError("locked")

        with patch("os.replace", side_effect=fail_replace), self.assertRaises(PermissionError):
            publish_rpc(path, new)
        self.assertEqual(json.loads(path.read_text()), old)
        self.assertEqual(list(self.root.iterdir()), [path])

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
