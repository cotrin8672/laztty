"""Exercise the workspace execution gate with Cargo/libtest output."""

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

from check_test_execution import main, parse, verify


UNIT = r"     Running unittests src\lib.rs (target\debug\deps\one-123.exe)"
DOC = "   Doc-tests one"
EMPTY = "0 tests, 0 benchmarks"
SUMMARY = "test result: ok. {} passed; 0 failed; {} ignored; 0 measured; 0 filtered out; finished in 0.00s"
LIST = [UNIT, "a: test", "b: test", "2 tests, 0 benchmarks", DOC, EMPTY]
IGNORED = [UNIT, "b: test", "1 test, 0 benchmarks", DOC, EMPTY]
RUN = [
    UNIT, "running 2 tests", "test b ... ignored, requires fonts", "test a ... ok",
    SUMMARY.format(1, 1), DOC, "running 0 tests", SUMMARY.format(0, 0),
]


def check(run=RUN, listed=LIST, ignored=IGNORED):
    return verify(parse(listed, True), parse(ignored, True), parse(run, False))


class ExecutionTest(unittest.TestCase):
    def test_cli_executes_once_and_replaces_previous_report_on_failure(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            path = Path(tmp) / "quality/test-execution.json"
            with patch("check_test_execution.REPORT", path), patch("check_test_execution.cargo") as cargo:
                cargo.side_effect = [parse(LIST, True), parse(IGNORED, True), parse(RUN, False)]
                self.assertEqual(main(), 0)
                self.assertEqual(cargo.call_args_list, [
                    call("--", "--list"), call("--", "--list", "--ignored"), call(),
                ])
                self.assertEqual(json.loads(path.read_text())["passed"], 1)
                cargo.side_effect = ValueError("failed to build")
                self.assertEqual(main(), 1)
                self.assertEqual(json.loads(path.read_text()), {"error": "failed to build"})

    def test_reordered_results_and_empty_docs(self):
        report = check()
        self.assertEqual((report["passed"], report["ignored"]), (1, 1))
        self.assertEqual(report["targets"]["Doc-tests one"], {})

    def test_missing_target_duplicate_case_and_truncated_output(self):
        for run, message in (
            (RUN[:-3], "inconsistent targets"),
            (RUN + RUN, "duplicate target"),
            (RUN[:3] + [RUN[2]] + RUN[4:], "duplicate test"),
            (RUN[:-1], "missing summary"),
            (RUN[:3] + RUN[4:], "records"),
            (RUN[:3] + [SUMMARY.format(0, 1)] + RUN[5:], "inconsistent tests"),
            (RUN[:4] + [RUN[4].replace("0 filtered", "1 filtered")] + RUN[5:], "filtered"),
        ):
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                check(run)

    def test_swapped_skip_with_correct_counts(self):
        with self.assertRaisesRegex(ValueError, "expected ignored"):
            check(RUN[:2] + ["test b ... ok", "test a ... ignored"] + RUN[4:])

    def test_no_normal_tests(self):
        with self.assertRaisesRegex(ValueError, "no normal"):
            check([DOC, SUMMARY.format(0, 0)], [DOC, EMPTY], [DOC, EMPTY])

    def test_doctest_groups_and_same_name_in_separate_targets(self):
        name = r"src\lib.rs - example (line 14)"
        group = [DOC, f"{name}: test", "1 test, 0 benchmarks", "a: test", "1 test, 0 benchmarks"]
        run = RUN[:-3] + [
            DOC, f"test {name} ... ok", SUMMARY.format(1, 0),
            "test a - should panic ... ok", SUMMARY.format(1, 0),
        ]
        self.assertEqual(check(run, LIST[:-2] + group)["passed"], 3)

    def test_compile_fail_marker_is_only_in_rustdoc_results(self):
        name = r"src\rect.rs - rect::ExtentRect (line 4)"
        listed = [DOC, f"{name}: test", "1 test, 0 benchmarks"]
        run = [DOC, f"test {name} - compile fail ... ok", SUMMARY.format(1, 0)]
        self.assertEqual(check(run, listed, [DOC, EMPTY])["passed"], 1)
        with self.assertRaisesRegex(ValueError, "inconsistent tests"):
            check([DOC, run[1].replace("line 4", "line 5"), run[2]], listed, [DOC, EMPTY])
        with self.assertRaisesRegex(ValueError, "inconsistent tests"):
            check([UNIT, *run[1:]], [UNIT, *listed[1:]], [UNIT, EMPTY])
        with self.assertRaisesRegex(ValueError, "expected ok, got ignored"):
            check([DOC, run[1].replace("... ok", "... ignored"), SUMMARY.format(0, 1)],
                  listed, [DOC, EMPTY])
