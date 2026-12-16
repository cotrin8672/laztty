"""Test the diagnostic consumed by the real shared WebView coverage probe."""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

from webview_bootstrap_trace import MILESTONES, summarize, verify_bootstrap

INSTANCE = "0123456789abcdef0123456789abcdef"
OTHER = "fedcba9876543210fedcba9876543210"


def line(stage, instance=INSTANCE, time="2026-12-16T10:23:12.764Z"):
    return f'{time} DEBUG laztty::webview_bootstrap: WebView startup stage="{stage}" instance={instance}\n'


class WebViewBootstrapTests(unittest.TestCase):
    def test_every_possible_first_missing_stage(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "session.log"
            for i, missing in enumerate(MILESTONES):
                with self.subTest(missing=missing):
                    # Other pages and a matching message in an unrelated log
                    # target must not fill a gap in this instance.
                    text = "".join(line(s) for s in MILESTONES[:i])
                    text += line(missing, OTHER) if i else ""
                    text += line(missing).replace("webview_bootstrap:", "session_window:")
                    path.write_text(text, encoding="utf-8")
                    result = summarize(path)
                    self.assertEqual(result["first_missing"], missing)
                    self.assertEqual(list(result["stages"]), list(MILESTONES[:i]))

    def test_success_accepts_out_of_order_records_and_keeps_first_timestamp(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "session.log"
            path.write_text(line("gui_ready_sent", time="2026-12-16T10:23:11Z")
                            + "".join(line(s) for s in reversed(MILESTONES)), encoding="utf-8")
            record = Mock()
            verify_bootstrap(lambda: None, path, record)
            args, progress = record.call_args
            self.assertEqual(args, ("WebView startup trace",))
            self.assertIsNone(progress["first_missing"])
            self.assertEqual(progress["instance"], INSTANCE)
            self.assertEqual(progress["stages"]["gui_ready_sent"], "2026-12-16T10:23:11Z")

    def test_same_socket_error_remains_the_test_failure(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "session.log"
            path.write_text(line("cli_registered") + line("cli_apc_written"), encoding="utf-8")
            error = RuntimeError("laztty view: wait for the page (os error 10060)")

            def fail():
                raise error

            record = Mock()
            with self.assertRaises(RuntimeError) as caught:
                verify_bootstrap(fail, path, record)
            self.assertIs(caught.exception, error)
            self.assertEqual(record.call_args.kwargs["first_missing"], "terminal_mounted")

    def test_missing_log_is_reported_and_cannot_silently_pass(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "session.log"
            record = Mock()
            with self.assertRaisesRegex(RuntimeError, "Missing WebView startup trace: cli_registered"):
                verify_bootstrap(lambda: None, path, record)
            self.assertIn("trace_error", record.call_args.kwargs)
