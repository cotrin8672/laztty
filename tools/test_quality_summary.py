"""Tests for the quality summary, its report and the Pages history."""

import argparse
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import quality_complexity  # noqa: E402
import quality_page  # noqa: E402
import quality_summary  # noqa: E402


def llvm_report(files):
    return {"data": [{"files": [
        {"filename": name, "summary": {"lines": {"covered": lc, "count": lt},
                                       "functions": {"covered": fc, "count": ft}}}
        for name, lc, lt, fc, ft in files
    ]}]}


class Fixture(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.dir = Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def write(self, name, value):
        path = self.dir / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value), encoding="utf-8")
        return path

    def build(self, sha, functions, previous=None, core=None, windows=None, mutations=None):
        args = argparse.Namespace(
            sha=sha, ref="dev", event="push", run_url="https://example.invalid/run",
            complexity=self.write(f"{sha}-cx.json", functions),
            core_coverage=core, windows_coverage=windows, mutations=mutations, previous=previous)
        return quality_summary.build(args)


class CoverageTest(Fixture):
    def test_scopes_follow_the_floor_script(self):
        report = llvm_report([
            ("/work/crates/terminal-core/src/a.rs", 8, 10, 1, 2),
            ("C:\\w\\crates\\laztty\\src\\b.rs", 3, 10, 1, 1),
            ("/work/crates/laztty/tests/c.rs", 0, 50, 0, 5),
            ("/work/vendor/x/src/d.rs", 0, 50, 0, 5),
        ])
        self.assertEqual(quality_summary.coverage_counts(report, "core")["lines_covered"], 8)
        self.assertEqual(quality_summary.coverage_counts(report, "host")["lines_total"], 10)
        workspace = quality_summary.coverage_counts(report, "workspace")
        self.assertEqual((workspace["lines_covered"], workspace["lines_total"]), (11, 20))
        self.assertEqual((workspace["functions_covered"], workspace["functions_total"]), (2, 3))


class BuildTest(Fixture):
    def test_missing_metrics_are_carried_with_their_commit(self):
        core = self.write("core.json", llvm_report([("crates/session/src/a.rs", 9, 10, 1, 1)]))
        outcomes = {"total_mutants": 4, "caught": 3, "missed": 1, "unviable": 0, "timeout": 0}
        self.write("m/core-mutations-x/scroll-mutation/laztty-core-fractional_scroll/mutants.out/outcomes.json",
                   outcomes)
        first = self.build("a" * 40, {"f.rs::f": {"cognitive": 3, "cyclomatic": 2, "line": 1}},
                           core=core, mutations=self.dir / "m")
        previous = self.write("previous.json", first)
        second = self.build("b" * 40, {"f.rs::f": {"cognitive": 20, "cyclomatic": 9, "line": 1}},
                            previous=previous, core=self.dir / "absent.json", mutations=self.dir / "absent")
        carried = second["metrics"]["coverage.core"]
        self.assertFalse(carried["measured"])
        self.assertEqual(carried["sha"], "a" * 40)
        mutation = second["metrics"]["mutation.laztty-core-fractional_scroll"]
        self.assertEqual((mutation["missed"], mutation["measured"]), (1, False))
        self.assertTrue(second["metrics"]["complexity"]["measured"])
        self.assertEqual(second["metrics"]["complexity"]["over_15"], 1)
        self.assertEqual(second["previous_sha"], "a" * 40)


class ReportTest(Fixture):
    def test_report_flags_regressions_and_new_complex_functions(self):
        base_core = self.write("base.json", llvm_report([("crates/session/src/a.rs", 90, 100, 1, 1)]))
        head_core = self.write("head.json", llvm_report([("crates/session/src/a.rs", 85, 100, 1, 1)]))
        base = self.build("a" * 40, {
            "crates/x/src/a.rs::grow": {"cognitive": 10, "cyclomatic": 1, "line": 1},
            "crates/x/src/a.rs::shrink": {"cognitive": 30, "cyclomatic": 1, "line": 9},
        }, core=base_core)
        head = self.build("b" * 40, {
            "crates/x/src/a.rs::grow": {"cognitive": 18, "cyclomatic": 1, "line": 1},
            "crates/x/src/a.rs::shrink": {"cognitive": 20, "cyclomatic": 1, "line": 9},
            "crates/x/src/b.rs::fresh": {"cognitive": 16, "cyclomatic": 1, "line": 1},
        }, core=head_core)
        text = quality_summary.report(head, base, head["complexity_functions"], base["complexity_functions"],
                                      "品質サマリー", "dev")
        self.assertTrue(text.startswith(quality_summary.COMMENT_MARKER))
        self.assertIn("| コア行カバレッジ (Linux) | 90.00% | 85.00% | -5.00pt ⚠️ 悪化 |", text)
        self.assertIn("| 認知的複雑度 15 超の関数 | 1 | 3 | +2 ⚠️ 悪化 |", text)
        self.assertIn("| `grow` (a.rs) | 10 | 18 ⚠️ |", text)
        self.assertIn("| `fresh` (b.rs) | 新規 | 16 ⚠️ |", text)
        self.assertIn("下がった関数は 1 個", text)

    def test_report_without_base(self):
        head = self.build("b" * 40, {"f.rs::f": {"cognitive": 1, "cyclomatic": 1, "line": 1}})
        text = quality_summary.report(head, None, head["complexity_functions"], None, "品質サマリー", "dev")
        self.assertIn("記録が見つからなかった", text)
        self.assertNotIn("### 複雑度の変化", text)


class PageTest(Fixture):
    def test_history_replaces_the_same_commit_and_keeps_order(self):
        head = self.build("b" * 40, {"f.rs::f": {"cognitive": 1, "cyclomatic": 1, "line": 1}})
        history = [{"sha": "a" * 40}, {"sha": "b" * 40, "stale": True}]
        merged = quality_page.merge_history(history, head)
        self.assertEqual([entry["sha"] for entry in merged], ["a" * 40, "b" * 40])
        self.assertNotIn("stale", merged[-1])

    def test_inline_data_cannot_close_the_script(self):
        head = self.build("b" * 40, {"f.rs::</script><b>": {"cognitive": 99, "cyclomatic": 1, "line": 1}})
        html = quality_page.render(head, quality_page.merge_history([], head), "o/r", False)
        self.assertEqual(html.count("</script>"), 1)
        self.assertNotIn("/*QUALITY_DATA*/", html)


class ComplexityTest(Fixture):
    def test_test_code_is_left_out(self):
        root = self.dir / "repo"
        source = root / "crates/demo/src/lib.rs"
        source.parent.mkdir(parents=True)
        source.write_text("fn product() {}\n#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\n#[test]\nfn lone() {}\n",
                          encoding="utf-8")
        (root / "crates/demo/src/tests.rs").write_text("fn other() {}\n", encoding="utf-8")

        def space(name, line):
            return {"kind": "function", "name": name, "start_line": line, "spaces": [],
                    "metrics": {"cognitive": {"sum": 1.0}, "cyclomatic": {"sum": 1.0}}}

        rca = self.dir / "rca"
        self.write("rca/crates/demo/src/lib.rs.json", {"name": "crates/demo/src/lib.rs", "spaces": [
            space("product", 1), {"kind": "namespace", "name": "tests", "spaces": [space("helper", 4)]},
            space("lone", 7)]})
        self.write("rca/crates/demo/src/tests.rs.json", {"name": "crates/demo/src/tests.rs",
                                                         "spaces": [space("other", 1)]})
        self.assertEqual(list(quality_complexity.collect(root, rca)), ["crates/demo/src/lib.rs::product"])


if __name__ == "__main__":
    unittest.main()
