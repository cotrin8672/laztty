"""Tests for the verification method results shown in the quality summary."""

import argparse
import json
import re
import subprocess
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import quality_methods  # noqa: E402
import quality_page  # noqa: E402
import quality_summary  # noqa: E402

KANI_TERSE = """\
Checking harness replay::kani_tests::bounded_sequence...
VERIFICATION:- SUCCESSFUL
Verification Time: 0.8s
Checking harness replay::kani_tests::native_input...
VERIFICATION:- FAILED
Complete - 1 successfully verified harnesses, 1 failures, 2 total.
"""
KANI_SUMMARY_ONLY = "Complete - 7 successfully verified harnesses, 0 failures, 7 total.\n"
LIBTEST = """\
running 3 tests
test a ... ok
test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 12 filtered out; finished in 0.1s

running 2 tests
test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s
"""
LIBFUZZER = """\
INFO: Seed: 1
#2\tINITED cov: 50 ft: 60 corp: 2/10b exec/s: 0 rss: 30Mb
#2000\tNEW    cov: 140 ft: 300 corp: 40/900b lim: 32 exec/s: 1000 rss: 40Mb
#2000\tDONE   cov: 141 ft: 301 corp: 41/920b lim: 32 exec/s: 1000 rss: 40Mb
Done 2000 runs in 2 second(s)
"""


class Fixture(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.dir = Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def write(self, name, text):
        path = self.dir / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        return path


class ParserTest(Fixture):
    def test_kani_counts_each_harness_verdict(self):
        self.assertEqual(quality_methods.kani_results(KANI_TERSE), {"verified": 1, "failed": 1})
        self.assertEqual(quality_methods.kani_results(KANI_SUMMARY_ONLY), {"verified": 7, "failed": 0})
        self.assertIsNone(quality_methods.kani_results("error: could not compile\n"))

    def test_libtest_totals_add_up_every_binary(self):
        self.assertEqual(quality_methods.test_results("\x1b[32m" + LIBTEST),
                         {"passed": 4, "failed": 1, "ignored": 1})
        self.assertIsNone(quality_methods.test_results("error[E0425]\n"))

    def test_libfuzzer_end_of_run(self):
        result = quality_methods.fuzz_results(LIBFUZZER)
        self.assertEqual(result, {"executions": 2000, "cov": 141, "ft": 301, "corpus": 41,
                                  "runs": 2000, "seconds": 2, "crashed": False})
        crash = quality_methods.fuzz_results(LIBFUZZER + "==12== ERROR: libFuzzer: deadly signal\n")
        self.assertTrue(crash["crashed"])
        # Real crashes can exit before libFuzzer writes DONE or any run count.
        self.assertEqual(quality_methods.fuzz_results("==12== ERROR: libFuzzer: deadly signal\n"),
                         {"crashed": True})
        self.assertIsNone(quality_methods.fuzz_results("not started"))

    def test_runtime_logs_by_file_name(self):
        self.write("a/loom.log", LIBTEST)
        self.write("a/corpus-replay.log", LIBTEST)
        self.write("a/grid-placement-fuzz.log", LIBFUZZER)
        self.write("a/orzma_wire-fuzz.log", LIBFUZZER)
        self.write("b/address-sanitizer.log", "build failed\n")
        methods = quality_methods.runtime_methods(self.dir)
        self.assertEqual(methods["loom"]["failed"], 1)
        self.assertEqual(set(methods["fuzz"]), {"grid_placement", "orzma_wire"})
        self.assertNotIn("asan", methods)


class MethodDisplayTest(unittest.TestCase):
    def render(self, summary, *ids):
        # Exercise the published script, including the KPI cards, without a browser dependency.
        script = quality_page.render(summary, "o/r", False).split("<script>", 1)[1].split("</script>", 1)[0]
        driver = """
const nodes = {};
const document = { getElementById: id => nodes[id] ??= { querySelectorAll: () => [] } };
require('node:vm').runInNewContext(require('node:fs').readFileSync(0, 'utf8'),
  { document, console: {error: (_, e) => {throw e;}} });
process.stdout.write(JSON.stringify(process.argv.slice(1).map(id => nodes[id]?.innerHTML || '')));
"""
        result = subprocess.run(["node", "-e", driver, *(ids or ("method-table", "figs", "fuzz-box"))], input=script, capture_output=True, text=True,
                                encoding="utf-8", check=True)
        return json.loads(result.stdout)

    def test_cache_headline_counts_only_build_restores_including_partial_hits(self):
        cache = {"runs": [123], "groups": {
            "windows.sources": dict(exact=4, partial=0, miss=0, median_s=42),
            "windows.debug": dict(exact=1, partial=1, miss=1, median_s=9.5),
            "windows.coverage": dict(exact=0, partial=0, miss=1, median_s=None),
        }}
        table, links = self.render({"checks": {}, "metrics": {}, "history": {"cache": cache}},
                                   "cache-results", "cache-runs")
        self.assertIn("50.0%（2 / 4 件）", table)
        self.assertIn("9.5 秒", table)
        self.assertIn("https://github.com/o/r/actions/runs/123", links)

    def display(self, verdict, fuzz_steps, fuzz, newer=None):
        summary = {"checks": {"kani": verdict, "miri": verdict},
                   "metrics": {"kani": {"verified": 4, "failed": 0}, "miri": {"passed": 4, "failed": 0}},
                   "history": {"runtime": {"date": "2026-12-21", "jobs": {"loom-and-fuzz": {
                       "steps": {"fuzz · " + k: v for k, v in fuzz_steps.items()}, "result": verdict}},
                       "methods": {"fuzz": fuzz}}, "manual": newer}}
        return self.render(summary)

    def test_partial_counts_do_not_override_check_conclusions(self):
        for verdict, word in (("failure", "失敗"), ("cancelled", "取り消し"), ("timed_out", "時間切れ"),
                              ("skipped", "スキップ"), ("success", "成功")):
            with self.subTest(verdict=verdict):
                table, figures, _ = self.display(verdict, {"A": "success", "B": verdict}, {"A": {"runs": 20}})
                for method in ("Kani（有界モデル検査）", "Miri"):
                    self.assertRegex(table, re.escape(method) + r"</td><td><span[^>]*>" + word)
                for label in ("Kani で証明したハーネス", "Miri を通ったテスト"):
                    block = next(part for part in figures.split('<div class="fig">') if label in part)
                    self.assertRegex(block, r"</b><span[^>]*>[^<]*" + word)
                if verdict != "success":
                    self.assertNotIn("100.0%", table)
                if verdict != "skipped":
                    fuzz_word = "異常なし" if verdict == "success" else word
                    self.assertRegex(table, r"<td>fuzz</td><td><span[^>]*>" + fuzz_word)
                    self.assertRegex(figures, r"fuzz の実行回数.*?</b><span[^>]*>[^<]*" + fuzz_word)
                else:
                    self.assertNotRegex(table, r"<td>fuzz</td><td><span class=" + '"st good"')

    def test_crash_without_counts_and_newer_run_without_logs(self):
        steps = {"A": "success", "B": "failure"}
        fuzz = {"A": {"runs": 20, "crashed": False}, "B": {"crashed": True}}
        table, figures, targets = self.display("failure", steps, fuzz)
        self.assertIn("1 ターゲットで異常", table)
        self.assertIn("1 ターゲットで異常", figures)
        self.assertRegex(targets, r"<code>B</code>.*?異常あり")
        newer = {"date": "2026-12-22", "jobs": {"loom-and-fuzz": {"result": "failure", "steps": {}}}}
        table, figures, _ = self.display("success", {"A": "success"}, {"A": {"runs": 20}}, newer)
        self.assertRegex(table, r"<td>fuzz</td><td><span[^>]*>失敗")
        self.assertNotIn("fuzz の実行回数", figures)

    def test_no_fuzz_targets_ran(self):
        table, _, _ = self.display("success", {"A": "skipped", "B": "skipped"}, {})
        self.assertRegex(table, r"<td>fuzz</td><td><span[^>]*>スキップ")

    def test_no_runtime_history_shows_unrecorded_for_fuzz(self):
        for history in ({}, {"runtime": {"result": "no_runs"}, "manual": {"result": "no_completed_runs"}}):
            with self.subTest(history=history):
                table, figures, _ = self.render({"checks": {}, "metrics": {}, "history": history})
                self.assertRegex(table, r'<td>fuzz</td><td><span class="st skip"[^>]*>記録なし</span>')
                self.assertNotIn("取得不能", table)
                self.assertNotIn("fuzz の実行回数", figures)


class ProptestInventoryTest(Fixture):
    def test_counts_functions_of_each_block(self):
        source = """
proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn first(x in 0u8..4) {
        let text = "fn not_a_property() { {";
        let brace = '{';
        fn helper() {}
        prop_assert!(x < 4);
    }

    // fn commented_out() {}
    #[test]
    fn second(v in proptest::collection::vec(any::<u8>(), 1..4)) {}
}
fn outside() {}
#[test]
fn manual() {
    let mut runner = TestRunner::new(Config::default());
}
"""
        self.assertEqual(quality_methods.property_names(source), ["first", "second"])
        root = self.dir / "repo"
        self.write("repo/crates/demo/src/lib.rs", source)
        self.write("repo/crates/other/src/lib.rs", "fn main() {}\n")
        self.assertEqual(quality_methods.proptest_metric(root),
                         {"proptest": {"properties": 3, "crates": {"demo": 3}}})


class SummaryTest(Fixture):
    def build(self, sha, previous=None, kani=None, miri=None, checks=None):
        args = argparse.Namespace(
            sha=sha, ref="dev", event="push", run_url="", complexity=self.write(f"{sha}.json", "{}"),
            core_coverage=None, windows_coverage=None, mutations=None, previous=previous,
            kani_log=kani, miri_log=miri, source_root=self.dir / "repo", checks=checks)
        return quality_summary.build(args)

    def test_kani_and_miri_are_measured_then_carried_over(self):
        self.write("repo/crates/demo/src/lib.rs", "proptest! {\n    #[test]\n    fn p(x in 0..1) {}\n}\n")
        kani = self.dir / "kani"
        self.write("kani/geometry.log", KANI_SUMMARY_ONLY)
        self.write("kani/keyboard-replay.log", KANI_TERSE)
        self.write("miri/laztty-ghostty-checked_apc.log", LIBTEST)
        head = self.build("a" * 40, kani=kani, miri=self.dir / "miri",
                          checks=json.dumps({"kani": {"result": "success"}, "miri": {"result": "success"}}))
        metrics = head["metrics"]
        self.assertEqual((metrics["kani"]["verified"], metrics["kani"]["failed"]), (8, 1))
        self.assertEqual(metrics["kani"]["steps"]["geometry"], {"verified": 7, "failed": 0})
        self.assertEqual(metrics["miri"]["passed"], 4)
        self.assertEqual(metrics["proptest"]["properties"], 1)

        later = self.build("b" * 40, previous=self.write("prev.json", json.dumps(head)))
        self.assertFalse(later["metrics"]["kani"]["measured"])
        self.assertEqual(later["metrics"]["kani"]["sha"], "a" * 40)
        self.assertTrue(later["metrics"]["proptest"]["measured"])

        text = quality_summary.report(later, head, {}, None, "品質", "dev")
        self.assertIn("| Kani の証明 | 8 成功 / 1 失敗 | 8 成功 / 1 失敗 ※ | +0 ハーネス |", text)
        self.assertIn("| Miri のテスト |", text)
        self.assertIn("| proptest の性質 | 1 | 1 | +0 |", text)

    def test_successful_kani_or_miri_without_log_result_raises(self):
        self.write("repo/crates/demo/src/lib.rs", "")
        self.write("kani-good/geometry.log", KANI_SUMMARY_ONLY)
        self.write("miri-good/core.log", LIBTEST)
        prev = self.write("prev.json", json.dumps(self.build(
            "a" * 40, kani=self.dir / "kani-good", miri=self.dir / "miri-good",
            checks=json.dumps({"kani": {"result": "success"}, "miri": {"result": "success"}}))))
        empty_log = self.write("empty/run.log", "")
        for job in ("kani", "miri"):
            for log in (None, empty_log.parent):
                with self.subTest(job=job, log=log), self.assertRaisesRegex(
                        ValueError, f"{job} succeeded but its log has no result"):
                    self.build("b" * 40, previous=prev, **{job: log},
                               checks=json.dumps({job: {"result": "success"}}))

    def test_failed_or_cancelled_kani_and_miri_do_not_overwrite_baseline(self):
        self.write("repo/crates/demo/src/lib.rs", "")
        self.write("kani-good/geometry.log", KANI_SUMMARY_ONLY)
        self.write("miri-good/core.log", LIBTEST)
        baseline = self.build("a" * 40, kani=self.dir / "kani-good", miri=self.dir / "miri-good",
                              checks=json.dumps({"kani": {"result": "success"}, "miri": {"result": "success"}}))
        prev = self.write("prev.json", json.dumps(baseline))
        self.write("kani-partial/keyboard.log", KANI_TERSE)
        self.write("miri-partial/core.log",
                   "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n")
        for status in ("failure", "cancelled"):
            checks = json.dumps({"kani": {"result": status}, "miri": {"result": status}})
            with self.subTest(status=status, previous=True):
                summary = self.build("b" * 40, previous=prev, kani=self.dir / "kani-partial",
                                     miri=self.dir / "miri-partial", checks=checks)
                self.assertFalse(summary["metrics"]["kani"]["measured"])
                self.assertEqual(summary["metrics"]["kani"]["sha"], "a" * 40)
                self.assertEqual((summary["metrics"]["kani"]["verified"], summary["metrics"]["kani"]["failed"]), (7, 0))
                self.assertFalse(summary["metrics"]["miri"]["measured"])
                self.assertEqual(summary["metrics"]["miri"]["sha"], "a" * 40)
                self.assertEqual((summary["metrics"]["miri"]["passed"], summary["metrics"]["miri"]["failed"]), (4, 1))
            with self.subTest(status=status, previous=False):
                summary = self.build("c" * 40, kani=self.dir / "kani-partial",
                                     miri=self.dir / "miri-partial", checks=checks)
                self.assertNotIn("kani", summary["metrics"])
                self.assertNotIn("miri", summary["metrics"])

    def test_page_embeds_method_results(self):
        self.write("repo/crates/demo/src/lib.rs", "")
        self.write("kani/geometry.log", KANI_SUMMARY_ONLY)
        head = self.build("c" * 40, kani=self.dir / "kani")
        head["history"] = {"runtime": {"run": 1, "date": "2026-12-01T00:00:00Z", "result": "success",
                                       "event": "schedule", "methods": {"fuzz": {"apc_stream": {"runs": 9}}}}}
        html = quality_page.render(head, "o/r", False)
        data = json.loads(html.split("const DATA = ", 1)[1].split(";\n", 1)[0])
        self.assertEqual(data["summary"]["metrics"]["kani"]["verified"], 7)
        self.assertEqual(data["summary"]["history"]["runtime"]["methods"]["fuzz"]["apc_stream"]["runs"], 9)
        self.assertNotIn("どう確かめているか", html)


if __name__ == "__main__":
    unittest.main()
