"""Verify recorded pointer failures cannot become successful gestures."""

import base64
import json
import os
from tempfile import TemporaryDirectory
from pathlib import Path
import unittest
from unittest.mock import Mock, patch

from ci_quality_checks import desktop_required, required_jobs
from distribution_desktop import dom_pixels
from distribution_desktop.pointer_evidence import (
    align_cursor_with_retry, enable_native_pointer_log, record_fixture_click,
    use_hosted_cursor_alignment, verify_click,
)


class DomPixels(unittest.TestCase):
    def test_instrumented_document_stays_in_the_single_apc_chunk(self):
        path = Path(__file__).resolve().parents[1] / "tests/fixtures/distribution-desktop/scroll.html"
        page = dom_pixels.instrument(path.read_bytes())
        self.assertIn(b"ctx.putImageData", page)
        self.assertLessEqual(len(base64.b64encode(page)), 4096)

    def test_pixel_decode_keeps_document_identity_and_cancelled_pointer(self):
        encoded = json.dumps({
            "documentId": "page-1", "clicks": [],
            "trace": [[5, "mouseup", [-1, -1], "", True, 0]],
        }).encode()
        pixels = bytes(
            252 if value & (1 << bit) else 3
            for value in b"\xc5\x2a" + len(encoded).to_bytes(2, "little") + encoded
            for bit in range(9)
        )
        self.assertIsNone(dom_pixels.decode(bytes(len(pixels))))
        with self.assertRaises(RuntimeError):
            dom_pixels.decode(pixels[:-1])
        self.assertEqual(dom_pixels.decode(pixels), {
            "documentId": "page-1", "clicks": [],
            "pointerEvents": [{"sequence": 5, "kind": "mouseup", "point": [-1, -1],
                               "target": "", "trusted": True, "buttons": 0}],
        })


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

    def test_cursor_alignment_retries_transient_lag_and_fails_with_coordinates(self):
        set_pos = Mock()
        get_pos = Mock(side_effect=[(0, 0), (100, 200), (100, 200)])
        verify = Mock(side_effect=[False, True])
        with patch("distribution_desktop.pointer_evidence.time.sleep") as sleep:
            align_cursor_with_retry(
                set_pos,
                get_pos,
                (100, 200),
                deadline_s=1.0,
                interval_s=0.02,
                verify=verify,
                error_message="Windows cursor did not reach the owned test point",
            )
        self.assertEqual(set_pos.call_count, 3)
        self.assertEqual(sleep.call_count, 2)

        with patch("distribution_desktop.pointer_evidence.time.sleep"), \
                patch("distribution_desktop.pointer_evidence.time.monotonic", side_effect=[0.0, 1.0]), \
                self.assertRaisesRegex(RuntimeError, r"expected \(100, 200\), observed \(0, 0\)"):
            align_cursor_with_retry(
                Mock(),
                Mock(return_value=(0, 0)),
                (100, 200),
                deadline_s=1.0,
                error_message="Windows cursor did not reach the owned test point",
            )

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


class OrzmaEvidence(unittest.TestCase):
    def test_failure_keeps_original_error_and_only_this_private_gesture(self):
        with TemporaryDirectory() as root:
            output = Path(root)
            native = output / "owner-client.log"
            native.write_text("older laztty::webview_input: from a prior gesture\n")
            window, report = Mock(), {}
            failure = TimeoutError("owner final page state")
            with patch("builtins.print"), self.assertRaises(TimeoutError) as raised:
                with record_fixture_click(window, output, report, "owner", (11, 22), (1, 2, 21, 42)):
                    with native.open("a") as log:
                        log.write("other: unrelated\nUTC laztty::webview_input: left_down\n")
                    raise failure
            self.assertIs(raised.exception, failure)
            row = report["click_evidence"]["owner"]
            self.assertEqual(row["native_events"], ["UTC laztty::webview_input: left_down"])
            self.assertEqual((row["client_px"], row["placement_px"]), ((11, 22), (1, 2, 21, 42)))
            window.capture.return_value.save.assert_called_once_with(output / row["failure_image"])

    def test_success_never_captures_and_a_failed_capture_does_not_mask_the_failure(self):
        with TemporaryDirectory() as root:
            output, window = Path(root), Mock()
            with record_fixture_click(window, output, {}, "guest", (1, 1), (0, 0, 2, 2)):
                pass
            window.capture.assert_not_called()
            window.capture.side_effect = RuntimeError("window already gone")
            with patch("builtins.print"), self.assertRaisesRegex(ValueError, "original"):
                with record_fixture_click(window, output, {}, "guest", (1, 1), (0, 0, 2, 2)):
                    raise ValueError("original")


if __name__ == "__main__":
    unittest.main()
