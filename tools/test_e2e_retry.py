"""Focused checks for one-shot timeout retries and their diagnostics."""

from contextlib import redirect_stdout
from io import StringIO
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from e2e_retry import retry_timeout
from win32_harness import ProbeTimeout


class RetryTimeoutTests(unittest.TestCase):
    def test_retries_probe_timeout_keeps_attempt_one_and_publishes_success(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "out"
            output.mkdir()
            (output / "keep.txt").write_text("existing")
            attempts = []

            def run(directory):
                attempts.append(directory)
                if len(attempts) == 1:
                    (directory / "first.txt").write_text("attempt one")
                    raise ProbeTimeout("slow probe")
                (directory / "result.txt").write_text("passed")
                return 7

            summary = Path(tmp) / "summary.md"
            with mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}), \
                    redirect_stdout(StringIO()) as log:
                self.assertEqual(retry_timeout(output, run), 7)

            self.assertEqual(len(attempts), 2)
            self.assertNotEqual(attempts[0], attempts[1])
            for directory in attempts:
                self.assertEqual(directory.parent, output)
            self.assertEqual((attempts[0] / "first.txt").read_text(), "attempt one")
            self.assertIn("ProbeTimeout", (attempts[0] / "traceback.txt").read_text())
            self.assertEqual((output / "result.txt").read_text(), "passed")
            self.assertEqual((output / "keep.txt").read_text(), "existing")
            self.assertFalse((output / "first.txt").exists())
            self.assertIn("FLAKY (passed on retry)", log.getvalue())
            self.assertIn("FLAKY (passed on retry)", summary.read_text())

    def test_does_not_retry_other_errors_and_retries_at_most_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            for error in (AssertionError("bad assert"), RuntimeError("unmatched")):
                calls = []

                def fail(directory, error=error):
                    calls.append(directory)
                    raise error

                with self.subTest(error=type(error).__name__):
                    with self.assertRaises(type(error)):
                        retry_timeout(Path(tmp) / type(error).__name__, fail)
                    self.assertEqual(len(calls), 1)

            calls = []

            def always_timeout(directory):
                calls.append(directory)
                raise ProbeTimeout("still slow")

            output = Path(tmp) / "timeout"
            with self.assertRaises(ProbeTimeout):
                retry_timeout(output, always_timeout)
            self.assertEqual(len(calls), 2)
            for directory in calls:
                self.assertIn("ProbeTimeout", (directory / "traceback.txt").read_text())


if __name__ == "__main__":
    unittest.main()
