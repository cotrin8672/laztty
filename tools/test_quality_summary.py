"""Tests for the quality summary, its report and the Pages page."""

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
    def test_changed_coverage_is_specific_to_this_comparison(self):
        delta = {"head": "abc", "base": "def", "status": "partial", "total": 2, "covered": 1,
                 "files": [{"path": "a.rs", "missed": ["9"]},
                           {"path": "b.rs", "status": "unmeasured", "missed": []}]}
        args = argparse.Namespace(sha="abc", ref="dev", event="pull_request", run_url="",
                                  complexity=self.write("cx.json", {}), core_coverage=None,
                                  windows_coverage=None, mutations=None, previous=None,
                                  changed_coverage=self.write("changed.json", delta))
        head = quality_summary.build(args)
        text = quality_summary.report(head, None, {}, None, "品質", "dev")
        self.assertIn("1/2 (partial)", text)
        self.assertIn("未計測", text)
        self.assertIn("a.rs", text)
        next_head = self.build("xyz", {}, previous=self.write("prior.json", head))
        self.assertIsNone(next_head["changed_coverage"])
        args.sha = "xyz"
        with self.assertRaises(ValueError):
            quality_summary.build(args)
        args.changed_coverage = None
        args.checks = json.dumps({"changed-coverage": {"result": "success"}})
        with self.assertRaisesRegex(ValueError, "changed-coverage"):
            quality_summary.build(args)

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
        self.assertEqual(workspace["crates"]["laztty"]["lines_covered"], 3)
        self.assertEqual(workspace["files"], {"crates/laztty/src/b.rs": [3, 10],
                                              "crates/terminal-core/src/a.rs": [8, 10]})


class DetailTest(Fixture):
    def test_survivors_and_complexity_bands(self):
        def outcome(summary, line, replacement):
            return {"summary": summary, "scenario": {"Mutant": {
                "name": f"crates/x/src/a.rs:{line}: {replacement}", "file": "crates/x/src/a.rs",
                "function": {"function_name": "f"}, "span": {"start": {"line": line, "column": 1}},
                "replacement": replacement}}}
        data = {"total_mutants": 3, "caught": 1, "missed": 1, "unviable": 0, "timeout": 1, "outcomes": [
            {"summary": "Success", "scenario": "Baseline"}, outcome("CaughtMutant", 1, "true"),
            outcome("Timeout", 9, "loop"), outcome("MissedMutant", 4, "false")]}
        self.write("m/area/mutants.out/outcomes.json", data)
        functions = {f"crates/x/src/a.rs::f{score}": {"cognitive": score, "cyclomatic": 1, "line": 1}
                     for score in (0, 6, 15, 16, 26)}
        summary = self.build("a" * 40, functions, mutations=self.dir / "m")
        survivors = summary["metrics"]["mutation.area"]["survivors"]
        self.assertEqual([(s["line"], s["outcome"]) for s in survivors], [(4, "missed"), (9, "timeout")])
        crate = summary["metrics"]["complexity"]["crates"]["x"]
        self.assertEqual((crate["bands"], crate["max"]), ([1, 1, 1, 1, 1], 26))


class BuildTest(Fixture):
    def test_successful_job_cannot_silently_carry_an_older_measurement(self):
        old = self.write("previous.json", {"schema": quality_summary.SCHEMA, "metrics": {
            "coverage.host": {"sha": "old"}, "coverage.core": {"sha": "old"}}})
        for job in ("coverage", "host-coverage"):
            args = argparse.Namespace(
                sha="new", ref="dev", event="workflow_dispatch", run_url="", previous=old,
                complexity=self.write("cx.json", {}), core_coverage=None, windows_coverage=None,
                mutations=None, checks=json.dumps({job: {"result": "success"}}))
            with self.subTest(job=job), self.assertRaisesRegex(ValueError, f"{job} succeeded"):
                quality_summary.build(args)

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


class ExistingResultsTest(Fixture):
    def test_deny_timings_unit_coverage_and_job_results(self):
        (self.dir / "deny").mkdir()
        (self.dir / "deny/dependencies.log").write_text(
            "warning[duplicate]: crate x\nwarning[duplicate]: crate y\n\x1b[32madvisories ok, licenses ok, sources ok\x1b[0m\n",
            encoding="utf-8")
        (self.dir / "t/quality").mkdir(parents=True)
        (self.dir / "t/quality/core-test-timings.log").write_text(
            "Initial build wall 41.250s (exit 0)\nWarm build check wall 1.500s (exit 0)\n"
            "cargo test wall median 3.100s (trials 3.000, 3.100, 3.400)\n", encoding="utf-8")
        windows = self.write("win.json", llvm_report([("C:/w/crates/laztty/src/a.rs", 8, 10, 1, 1)]))
        unit = self.write("unit.json", llvm_report([("C:/w/crates/laztty/src/a.rs", 5, 10, 1, 1)]))
        args = argparse.Namespace(
            sha="a" * 40, ref="dev", event="push", run_url="", complexity=self.write("cx.json", {}),
            core_coverage=None, windows_coverage=windows, windows_unit_coverage=unit, mutations=None, previous=None,
            dependency_log=self.dir / "deny", timings_log=self.dir / "t",
            checks=json.dumps({"dependencies": {"result": "success"}, "shear": {"result": "skipped", "outputs": {}}}))
        summary = quality_summary.build(args)
        metrics = summary["metrics"]
        self.assertEqual(metrics["dependencies"]["checks"], {"advisories": "ok", "licenses": "ok", "sources": "ok"})
        self.assertEqual(metrics["dependencies"]["diagnostics"], {"warning": {"duplicate": 2}})
        self.assertEqual(metrics["timings"]["steps"], {"Initial build": 41.25, "Warm build check": 1.5, "cargo test": 3.1})
        self.assertEqual(metrics["timings"]["trials"], {"cargo test": 3})
        self.assertEqual(metrics["coverage.workspace"]["unit_only"]["crates"], {"laztty": [5, 10]})
        self.assertEqual(summary["checks"], {"dependencies": "success", "shear": "skipped"})


class PageTest(Fixture):
    def test_page_embeds_the_figures_it_draws(self):
        windows = self.write("win.json", llvm_report([
            ("C:/w/crates/laztty/src/big.rs", 0, 300, 0, 9),
            ("C:/w/crates/session/src/a.rs", 95, 100, 1, 1),
        ]))
        head = self.build("b" * 40, {"crates/laztty/src/big.rs::Big::run": {"cognitive": 40, "cyclomatic": 9, "line": 7}},
                          windows=windows)
        html = quality_page.render(head, "o/r", True)
        data = json.loads(html.split("const DATA = ", 1)[1].split(";\n", 1)[0])
        self.assertEqual(data["goal"], 80.0)
        self.assertTrue(data["preview"])
        self.assertEqual(set(data["floors"]), {"core", "host", "workspace"})
        workspace = data["summary"]["metrics"]["coverage.workspace"]
        self.assertEqual(workspace["crates"]["laztty"]["lines_total"], 300)
        self.assertEqual(workspace["files"]["crates/laztty/src/big.rs"], [0, 300])
        self.assertEqual(data["summary"]["metrics"]["complexity"]["crates"]["laztty"]["bands"], [0, 0, 0, 0, 1])
        self.assertNotIn("complexity_functions", data["summary"])

    def test_inline_data_cannot_close_the_script(self):
        head = self.build("b" * 40, {"f.rs::</script><b>": {"cognitive": 99, "cyclomatic": 1, "line": 1}})
        html = quality_page.render(head, "o/r", False)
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
            return {"kind": "function", "name": name, "start_line": line, "end_line": line, "spaces": [],
                    "metrics": {"cognitive": {"sum": 1.0}, "cyclomatic": {"sum": 1.0}}}

        rca = self.dir / "rca"
        self.write("rca/crates/demo/src/lib.rs.json", {"name": "crates/demo/src/lib.rs", "spaces": [
            space("product", 1), {"kind": "namespace", "name": "tests", "spaces": [space("helper", 4)]},
            space("lone", 7)]})
        self.write("rca/crates/demo/src/tests.rs.json", {"name": "crates/demo/src/tests.rs",
                                                         "spaces": [space("other", 1)]})
        self.assertEqual(list(quality_complexity.collect(root, rca)), ["crates/demo/src/lib.rs::product"])


class ComplexityGateTest(unittest.TestCase):
    def test_moved_method_uses_the_same_baseline_in_gate_and_report(self):
        old = "crates/demo/src/lib.rs::Host::perform"
        new = "crates/demo/src/actions.rs::Host::perform"
        for score in (30, 40, 41):
            with self.subTest(score=score):
                errors = list(quality_complexity.regressions(
                    {new: {"cognitive": score, "line": 7}}, {old: {"cognitive": 40}}))
                self.assertEqual(errors, [f"{new} (line 7): 40 -> 41"] if score == 41 else [])
                self.assertEqual(quality_summary.complexity_changes({new: score}, {old: 40}),
                                 ([(new, 40, 41)] if score == 41 else [], [], [], int(score == 30)))

    def test_copy_ambiguous_move_and_different_owner_get_no_allowance(self):
        old = "crates/demo/src/lib.rs::Host::perform"
        new = "crates/demo/src/actions.rs::Host::perform"
        other = "crates/demo/src/other.rs::Host::perform"
        for before, after in [
            ([old], [old, new]), ([old, other], [new]), ([old], [new, other]),
            ([old.replace("demo", "second")], [new]), ([old.replace("Host", "Window")], [new]),
            ([old.replace("perform", "dispatch")], [new]),
        ]:
            with self.subTest(before=before, after=after):
                errors = list(quality_complexity.regressions(
                    dict.fromkeys(after, {"cognitive": 30, "line": 1}),
                    dict.fromkeys(before, {"cognitive": 40})))
                self.assertIn(f"{new} (line 1): new -> 30", errors)

    def test_only_new_or_increased_scores_above_25_fail(self):
        def scores(**values):
            return {key: {"cognitive": score, "line": 7} for key, score in values.items()}

        before = scores(same=42, improved=40, allowed=24, crossed=25, worse=28, removed=55)
        after = scores(same=42, improved=32, allowed=25, crossed=26, worse=29, new=26, small=25)
        self.assertEqual(list(quality_complexity.regressions(after, before)), [
            "crossed (line 7): 25 -> 26", "new (line 7): new -> 26", "worse (line 7): 28 -> 29",
        ])
        with self.assertRaises(ValueError):
            list(quality_complexity.regressions(after, {}))


if __name__ == "__main__":
    unittest.main()
