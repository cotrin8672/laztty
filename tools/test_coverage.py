"""Regression tests for the LLVM coverage gates and changed-line report."""

from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import check_changed_coverage as changed
import check_line_coverage as gate


def entry(crate, covered, count):
    return {"filename": f"D:\\a\\repo\\crates\\{crate}\\src\\lib.rs",
            "summary": {"lines": {"covered": covered, "count": count}}}


class CoverageGates(unittest.TestCase):
    def test_thresholds_use_unrounded_counts(self):
        with tempfile.TemporaryDirectory() as directory, redirect_stdout(StringIO()), \
                patch.dict(os.environ, GITHUB_STEP_SUMMARY=""):
            path = Path(directory) / "summary.json"
            for scope, minimum in (("core", 85), ("host", 61), ("workspace", 71)):
                with self.subTest(scope=scope), patch("sys.argv", ["check", scope, str(path)]):
                    files = [entry(crate, minimum * 1000, 100000) for crate in gate.EXPECTED[scope]]
                    path.write_text(json.dumps({"data": [{"files": files}]}), encoding="utf-8")
                    gate.main()
                    files[0]["summary"]["lines"]["covered"] -= 1
                    path.write_text(json.dumps({"data": [{"files": files}]}), encoding="utf-8")
                    with self.assertRaises(SystemExit) as error:
                        gate.main()
                    self.assertEqual(error.exception.code, 1)

    def test_missing_or_empty_crate_cannot_be_masked_by_other_crates(self):
        core = ["terminal-core", "ghostty", "session", "window-geometry"]
        workspace = core + ["laztty", "win-ipc", "composition-probe", "terminal-render", "surface-ipc"]
        for scope, names in (("core", core), ("workspace", workspace), ("host", ["laztty"])):
            for missing in names:
                with self.subTest(scope=scope, missing=missing):
                    files = [entry(c, 1, 1) for c in workspace if c != missing]
                    files.append(entry(missing, 0, 0))
                    with self.assertRaisesRegex(ValueError, missing):
                        gate.line_counts({"data": [{"files": files}]}, scope)


class ChangedCoverage(unittest.TestCase):
    def test_gate_groups_files_but_does_not_offset_one_crate_against_another(self):
        for crate, minimum in [("laztty", 61), ("terminal-render", 71), ("session", 80), ("win-ipc", 80)]:
            with self.subTest(crate=crate):
                path = f"crates/{crate}/src/one.rs"
                extra = f"crates/{crate}/src/two.rs"
                other = "crates/another/src/lib.rs"
                files = {path: {i: i < minimum for i in range(90)}, extra: dict.fromkeys(range(10), False),
                         other: dict.fromkeys(range(200), True)}
                changes = {p: set(rows) for p, rows in files.items()}
                self.assertEqual(changed.evaluate(changed.summarize(changes, files))["failures"], [])
                files[path][0] = False
                failure, = changed.evaluate(changed.summarize(changes, files))["failures"]
                self.assertIn(crate, failure)
                self.assertIn(f"{minimum}%", failure)

    def test_small_changes_are_reported_but_missing_measurements_fail(self):
        path = "crates/session/src/lib.rs"
        coverage = {path: dict.fromkeys(range(5), False)}
        for count in (0, 4, 5):
            report = changed.summarize({path: set(range(count))}, coverage)
            gate = changed.evaluate(report)
            self.assertEqual(bool(gate["failures"]), count == 5)
        self.assertEqual(changed.evaluate(changed.summarize({}, {}))["failures"], [])
        self.assertIn(path, changed.evaluate(changed.summarize({path: {5}}, {}))["failures"][0])

    def test_enforced_cli_preserves_failed_report_for_review(self):
        with tempfile.TemporaryDirectory() as directory:
            lcov, output = (Path(directory) / f for f in ("test.info", "out.json"))
            lcov.write_text("SF:crates/laztty/src/ui.rs\n" + "".join(
                f"DA:{i},0\n" for i in range(1, 6)), encoding="utf-8")
            with patch.object(changed, "git", side_effect=["head", "base"]), redirect_stdout(StringIO()), \
                    patch.object(changed, "changed_lines", return_value={"crates/laztty/src/ui.rs": set(range(1, 6))}), \
                    patch.dict(os.environ, GITHUB_STEP_SUMMARY=""), \
                    patch("sys.argv", ["check", str(lcov), "--base", "base", "--output", str(output), "--enforce"]):
                with self.assertRaisesRegex(SystemExit, "laztty: 0/5"):
                    changed.main()
            self.assertTrue(json.loads(output.read_text())["gate"]["failures"])

    def test_cfg_test_modules_and_inline_tests_do_not_inflate_the_delta(self):
        diff = ("diff --git a/a b/crates/demo/src/search.rs\n+++ b/crates/demo/src/search.rs\n@@ -0,0 +1,7 @@\n"
                "diff --git a/b b/crates/demo/src/search/regression.rs\n"
                "+++ b/crates/demo/src/search/regression.rs\n@@ -0,0 +1 @@\n")
        with tempfile.TemporaryDirectory() as directory, patch.object(changed, "git", return_value=diff):
            root = Path(directory)
            source = root / "crates/demo/src"
            (source / "search").mkdir(parents=True)
            (source / "search/regression.rs").write_text("#[test] fn example() {}")
            (source / "search.rs").write_text(
                "#[cfg(test)]\nmod regression;\nfn product() {}\n#[cfg(test)]\nmod tests {}\n"
                "#[test]\nfn standalone() {}\n")
            self.assertEqual(changed.changed_lines("base", "head", root), {"crates/demo/src/search.rs": {3}})

    def test_separate_test_files_do_not_make_the_product_delta_partial(self):
        diff = "".join(f"diff --git a/{name} b/{name}\n+++ b/{name}\n@@ -0,0 +1 @@\n+line\n"
                       for name in ["crates/a/src/new.rs", "crates/a/src/new/tests.rs", "crates/a/src/tests/x.rs"])
        with patch.object(changed, "git", return_value=diff):
            self.assertEqual(changed.changed_lines("base", "head"), {"crates/a/src/new.rs": {1}})

    def test_export_uses_new_line_numbers_and_only_executable_lines(self):
        diff = """diff --git a/old.rs b/crates/laztty/src/new file.rs
+++ b/crates/laztty/src/new file.rs\t
@@ -1,3 +1,0 @@
@@ -6 +3,5 @@
@@ -15 +16 @@
diff --git a/crates/laztty/src/deleted.rs b/crates/laztty/src/deleted.rs
+++ /dev/null
@@ -1,10 +0,0 @@
"""
        lcov = r"""SF:C:\a\repo\crates\laztty\src\new file.rs
DA:2,1
DA:3,0
DA:4,0
DA:6,0
DA:7,0
DA:16,1
end_of_record
SF:crates/laztty/src/new file.rs
DA:6,2,checksum
end_of_record
"""
        with tempfile.TemporaryDirectory() as directory:
            source, output, summary = (Path(directory) / x for x in ("lcov.info", "out.json", "summary.md"))
            source.write_text(lcov, encoding="utf-8")
            with patch.object(changed, "git", side_effect=["head", "base", diff]) as git, \
                    patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(summary)), redirect_stdout(StringIO()), \
                    patch("sys.argv", ["check", str(source), "--base", "base", "--output", str(output)]):
                changed.main()
            self.assertEqual(git.call_args.args[-4:-1], ("base", "head", "--"))
            report = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual((report["covered"], report["total"]), (2, 5))
            self.assertEqual(report["files"], [{"path": "crates/laztty/src/new file.rs",
                                                "status": "measured", "covered": 2, "total": 5,
                                                "missed": ["3-4", "7"]}])
            self.assertIn("2/5 (40.00%)", summary.read_text(encoding="utf-8"))

    def test_empty_or_incomplete_measurements_never_show_full_coverage(self):
        for changes, status in (({}, "no_changes"), ({"x": {1}}, "unmeasured"),
                                ({"a": {2}}, "no_executable_lines"),
                                ({"a": {1}, "x": {1}}, "partial")):
            with self.subTest(status=status):
                report = changed.summarize(changes, {"a": {1: True}})
                self.assertEqual(report["status"], status)
                self.assertNotIn("%", changed.display(report))
