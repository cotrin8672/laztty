"""Verify recorded pointer failures cannot become successful gestures."""

import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from ci_quality_checks import desktop_required, required_jobs
from distribution_desktop.pointer_evidence import (
    enable_native_pointer_log, use_hosted_cursor_alignment, verify_click, verify_placement_hits,
)


class PointerEvidence(unittest.TestCase):
    EXPECTED = [24, 13]
    HOST = (267, 145)
    CLIPPED = {"point": [24, 13], "target": "probe", "trusted": True}
    CANCELLED = {"point": [-1, -1], "target": "", "trusted": True}

    @staticmethod
    def state(clicks=(), pointer=(), document="same-doc"):
        return {"documentId": document, "clicks": list(clicks), "pointerEvents": list(pointer)}

    def setUp(self):
        self.old_press = {"sequence": 1, "kind": "mousedown", "point": [24, 13]}
        self.down = {"sequence": 2, "kind": "mousedown", "point": [24, 13]}
        self.up = {"sequence": 3, "kind": "mouseup", "point": [-1, -1]}
        self.bef = self.state([self.CLIPPED], [self.old_press])
        self.window = Mock()
        self.window.click.return_value = (512, 513, 514)
        self.window.until.side_effect = lambda fn, _: fn()
        self.browser = Mock()
        self.record = {}

    def click(self, expected=EXPECTED):
        verify_click(self.window, self.browser, self.bef, self.record,
                     "restored-webview", self.HOST, expected)

    def test_cursor_alignment_requires_explicit_opt_in_and_hosted_actions(self):
        examples = (
            ({}, False),
            ({"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "self-hosted"}, False),
            ({"RUNNER_ENVIRONMENT": "github-hosted"}, False),
            ({"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted"}, True),
        )
        for env, expected in examples:
            with self.subTest(env=env), patch.dict(os.environ, env, clear=True):
                self.assertIs(use_hosted_cursor_alignment(True), expected)
                self.assertFalse(use_hosted_cursor_alignment(False))

    def test_click_after_explicit_native_leave_does_not_turn_no_forwarding_into_success(self):
        self.browser.state.return_value = self.state([self.CLIPPED], [self.old_press])
        post = Mock(return_value=(512, 675, 513, 514))

        def time_out(predicate, _description):
            self.assertIsNone(predicate())
            raise TimeoutError("missing WebView click after explicit native leave")

        self.window.until.side_effect = time_out
        with self.assertRaisesRegex(TimeoutError, "explicit native leave"):
            verify_click(self.window, self.browser, self.bef, self.record,
                         "fractional-webview", self.HOST, self.EXPECTED, click=post)
        post.assert_called_once_with(self.HOST)
        self.window.click.assert_not_called()
        self.assertEqual(self.record["fractional-webview"]["win32_messages"], (512, 675, 513, 514))
        self.assertEqual(self.record["fractional-webview"]["events"], [])

    def test_alignment_error_is_not_retried_as_a_regular_click(self):
        post = Mock(side_effect=RuntimeError("window ownership check failed"))
        with self.assertRaisesRegex(RuntimeError, "ownership"):
            verify_click(self.window, self.browser, self.bef, self.record,
                         "fractional-webview", self.HOST, self.EXPECTED, click=post)
        self.window.click.assert_not_called()
        self.window.until.assert_not_called()

    def test_native_success_keeps_the_current_window_events(self):
        self.browser.state.return_value = self.state(
            [self.CLIPPED, self.CLIPPED], [self.old_press, self.down],
        )
        self.click()
        self.window.click.assert_called_once_with(self.HOST)
        row = self.record["restored-webview"]
        self.assertEqual(row["events"], [self.CLIPPED])
        self.assertEqual(row["pointer_events"], [self.down])
        self.assertEqual(row["win32_messages"], (512, 513, 514))

    def test_trusted_cancelled_click_still_fails_and_records_dom_down_up(self):
        self.browser.state.return_value = self.state(
            [self.CLIPPED, self.CANCELLED], [self.old_press, self.down, self.up],
        )
        with self.assertRaisesRegex(RuntimeError, r"one trusted DOM click.*\[-1, -1\]"):
            self.click()
        row = self.record["restored-webview"]
        self.assertEqual(row["events"], [self.CANCELLED])
        self.assertEqual(row["pointer_events"], [self.down, self.up])

    def test_missing_up_retains_last_observed_event_and_original_timeout(self):
        self.browser.state.return_value = self.state([self.CLIPPED], [self.old_press, self.down])
        original = TimeoutError("missing WebView click")

        def wait(fn, _):
            self.assertIsNone(fn())
            raise original

        self.window.until.side_effect = wait
        with self.assertRaises(TimeoutError) as stopped:
            self.click()
        self.assertIs(stopped.exception, original)
        self.assertEqual(self.record["restored-webview"]["pointer_events"], [self.down])
        self.assertEqual(self.record["restored-webview"]["events"], [])

    def test_blocked_point_and_document_identity_are_still_required(self):
        self.browser.state.return_value = self.state([self.CLIPPED, self.CLIPPED], [self.down])
        with patch("distribution_desktop.pointer_evidence.time.sleep") as sleep:
            with self.assertRaisesRegex(RuntimeError, "previous WebView position"):
                self.click(None)
            sleep.assert_called_once_with(.2)
        self.browser.state.return_value = self.state(
            [self.CLIPPED, self.CLIPPED], [self.down], document="other-doc",
        )
        with self.assertRaisesRegex(RuntimeError, "document changed"):
            self.click()

    def test_placement_keeps_negative_parent_and_still_requires_the_correct_order(self):
        child = {"x": 63, "y": 57, "n": 1}
        again = {"x": 63, "y": 57, "n": 2}
        parent = {"x": -1, "y": -1, "n": 1, "pointer_events": [self.down, self.up]}
        record = Mock()
        with self.assertRaises(AssertionError):
            verify_placement_hits(record, [child, parent, again])
        record.assert_called_once_with("placement DOM replies", hits=[child, parent, again])
        verify_placement_hits(record, [child, parent | {"x": 83, "y": 98}, again])

    def test_bootstrap_fixture_runs_under_its_isolated_python_flags(self):
        script = Path(__file__).resolve().with_name("check_shared_webview_windows.py")
        with TemporaryDirectory() as directory:
            root = Path(directory)
            python = sys._base_executable
            # A second Python stands in for laztty: "session attach" emits
            # the expected rejection and "view" returns immediately.
            (root / "session").write_text(
                "import sys; print('session is unavailable', file=sys.stderr); sys.exit(1)\n",
                encoding="utf-8",
            )
            (root / "view").touch()
            (root / "window-ready").touch()
            result = subprocess.run(
                [python, "-I", "-S", script, "--fixture", python, "--read-keys"],
                cwd=root, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
            )
            launch = root / "launch.json"
            self.assertTrue(launch.is_file(), result.stderr)
            status, diagnostic = json.loads(launch.read_text(encoding="utf-8"))
            self.assertEqual((status, diagnostic.strip()), (1, "session is unavailable"))
            # EOF on the fixture terminal input stops the subprocess promptly.
            self.assertIn("EOFError", result.stderr)

    def test_native_trace_is_narrow_and_ci_runs_both_users_of_the_helper(self):
        env = {"unrelated": "unchanged", "LAZTTY_LOG_FILE": "previous"}
        enable_native_pointer_log(env, Path("owned") / "window.log", "laztty::webview=debug")
        self.assertEqual(env, {
            "unrelated": "unchanged", "LAZTTY_LOG_FILE": str(Path("owned") / "window.log"),
            "RUST_LOG": "laztty::webview=debug,laztty::webview_input=debug",
        })
        candidate = ["tools/distribution_desktop/pointer_evidence.py"]
        for event in ("pull_request", "merge_group"):
            self.assertTrue(desktop_required(event, candidate))
            self.assertIn("host-coverage", required_jobs("all", event, candidate))


if __name__ == "__main__":
    unittest.main()
