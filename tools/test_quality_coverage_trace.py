"""Check that the coverage observer records timing and preserves Cargo's exit."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from quality_coverage_trace import Trace, sample_slow_run


SCRIPT = Path(__file__).with_name("quality_coverage_trace.py")


def read(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


class CoreTraceTests(unittest.TestCase):
    def test_records_only_core_and_labels_partial_test_timings(self):
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "report.jsonl"
            now = Mock(return_value=0)
            echo = Mock()
            collect = Mock()
            trace = Trace(output, echo, sample=collect, clock=now)
            trace.line(b"test irrelevant has been running for over 60 seconds")
            trace.line(br"     Running unittests src\lib.rs (target\debug\laztty_core-de6ac1254f6c9f78.exe)")
            trace.line(b"running 222 tests")
            now.return_value = 69
            trace.line(b"test control_strings::osc52 has been running for over 60 seconds")
            now.return_value = 300
            trace.line(b"test control_strings::osc52 ... ok")
            trace.line(b"test result: ok. 222 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 300.00s")
            trace.line(b"test later has been running for over 60 seconds")
            trace.finish(0)

            records = read(output)
            self.assertEqual([r["kind"] for r in records], [
                "coverage-config", "core-start", "core-count", "core-test-slow",
                "core-test-after-notice", "core-result", "cargo-exit",
            ])
            self.assertEqual(records[2]["count"], 222)
            self.assertEqual(records[3]["libtest_min_s"], 60)
            self.assertEqual(records[4]["since_first_notice_s"], 231)
            self.assertEqual(records[5]["libtest_wall_s"], 300)
            self.assertEqual(records[6]["still_announced"], [])
            collect.assert_not_called()
            self.assertEqual(echo.call_count, 1)  # no second copy of libtest's warning

    def test_hashes_core_executable_only_inside_target(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            exe = root / "laztty_core-0123.exe"
            exe.write_bytes(b"binary identity")
            for target, expected in [
                (root, hashlib.sha256(exe.read_bytes()).hexdigest()),
                (root / "not-the-target", None),
            ]:
                with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target)}):
                    output = root / "report.jsonl"
                    trace = Trace(output, Mock())
                    trace.line(f"Running unittests src/lib.rs ({exe})".encode())
                    trace.finish(0)
                    self.assertEqual(read(output)[-1]["core_sha256"], expected)

    def test_sampling_is_bounded_and_stops_on_result_or_unavailable_provider(self):
        stop = Mock()
        stop.wait.return_value = False
        stop.is_set.return_value = False
        emit = Mock()
        collect = Mock(return_value={"cpu_percent": 8})
        sample_slow_run(stop, collect, emit, interval=5, limit=2)
        self.assertEqual(collect.call_count, 2)
        emit.assert_called_with("host-sample", counters={"cpu_percent": 8})
        stop.wait.assert_called_with(5)

        stop.wait.return_value = True
        collect.reset_mock()
        sample_slow_run(stop, collect, emit)
        collect.assert_not_called()

        stop.wait.return_value = False
        collect.side_effect = subprocess.TimeoutExpired("pwsh", 5)
        sample_slow_run(stop, collect, emit)
        collect.assert_called_once_with()
        emit.assert_called_with("host-sample-unavailable", reason="TimeoutExpired")

    def test_command_preserves_environment_output_and_failure(self):
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "report.jsonl"
            env = {**os.environ, "RUST_TEST_THREADS": "4"}
            code = (
                "import os, sys; "
                "assert sys.argv[1:] == ['a value']; "
                "assert os.environ['RUST_TEST_THREADS'] == '4'; "
                "sys.stdout.buffer.write(b'stdout \\xff\\n'); sys.stdout.buffer.flush(); "
                "sys.stderr.buffer.write(b'stderr\\n'); sys.stderr.buffer.flush(); "
                "sys.exit(23)"
            )
            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--out", str(output), "--", sys.executable, "-c", code, "a value"],
                env=env, capture_output=True, check=False,
            )
            self.assertEqual(result.returncode, 23)
            self.assertEqual(result.stdout.replace(b"\r\n", b"\n"), b"stdout \xff\nstderr\n")
            self.assertEqual(read(output)[-1]["exit_code"], 23)

    def test_unwritable_report_does_not_prevent_running_the_checks(self):
        with TemporaryDirectory() as tmp:
            # A directory cannot be overwritten by an output file.
            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--out", tmp, "--", sys.executable, "-c", "raise SystemExit(17)"],
                capture_output=True, check=False,
            )
            self.assertEqual(result.returncode, 17)
            self.assertIn(b"could not open diagnostic file", result.stdout)


if __name__ == "__main__":
    unittest.main()
