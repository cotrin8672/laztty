"""Regression tests for the LLVM coverage gates and changed-line report."""

from contextlib import chdir, redirect_stdout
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
        core = ["terminal-api", "terminal-core", "terminal-display", "ghostty", "session", "session-wire", "window-geometry"]
        workspace = core + ["laztty", "win-ipc", "terminal-render", "surface-ipc"]
        for scope, names in (("core", core), ("workspace", workspace), ("host", ["laztty"])):
            for missing in names:
                with self.subTest(scope=scope, missing=missing):
                    files = [entry(c, 1, 1) for c in workspace if c != missing]
                    files.append(entry(missing, 0, 0))
                    with self.assertRaisesRegex(ValueError, missing):
                        gate.line_counts({"data": [{"files": files}]}, scope)


class ChangedCoverage(unittest.TestCase):
    @patch.dict(os.environ, GIT_CONFIG_COUNT="0", GIT_CONFIG_GLOBAL=os.devnull)
    def test_file_split_excludes_unchanged_lines_but_gates_edits_and_copies(self):
        with tempfile.TemporaryDirectory() as directory, chdir(directory):
            changed.git("init", "-q")
            src = Path("crates/laztty/src")
            src.mkdir(parents=True)
            body = "    fn run() {\n" + "".join(f"        step({i});\n" for i in range(10)) + "    }\n"
            original = src / "lib.rs"
            split = src / "part.rs"
            original.write_text("struct Host;\nimpl Host {\n" + body + "}\n")

            def commit():
                changed.git("add", "crates")
                changed.git("-c", "user.name=test", "-c", "user.email=test@example.org",
                            "commit", "--no-gpg-sign", "-qm", "fixture")
                return changed.git("rev-parse", "HEAD").strip()

            base = commit()
            old_key = original.as_posix() + "::Host::run"
            key = split.as_posix() + "::Host::run"
            old = {old_key: {"line": 3, "end_line": 14}}
            moved = {key: {"line": 2, "end_line": 13}}
            coverage = {split.as_posix(): dict.fromkeys(range(3, 13), False)}
            for copy, edits in [(False, 0), (False, 5), (True, 0)]:
                with self.subTest(copy=copy, edits=edits):
                    original.write_text("struct Host;\nmod part;\n" + ("impl Host {\n" + body + "}\n" if copy else ""))
                    split.write_text("impl Host {\n" + body.replace("step(", "edit(", edits) + "}\n")
                    head = commit()
                    changes = changed.changed_lines(base, head)
                    moves = changed.exclude_moves(changes, base, head, old, {**old, **moved} if copy else moved)
                    self.assertEqual(moves, {} if copy else {key: {"from": old_key, "lines": 12 - edits}})
                    report = changed.summarize(changes, {**coverage, original.as_posix(): {100: False}})
                    self.assertEqual(report["total"], 10 if copy else edits)
                    self.assertEqual(report["files"][-1]["missed"], ["3-12"] if copy else ["3-7"] if edits else [])
                    self.assertEqual(bool(changed.evaluate(report)["failures"]), copy or edits == 5)

    def write_measurements(self, directory):
        for name in ("base-complexity.json", "complexity.json"):
            (Path(directory) / name).write_text('{"crates/demo/src/lib.rs::run": {"line": 1, "end_line": 3}}')

    def test_gate_groups_files_but_does_not_offset_one_crate_against_another(self):
        for crate, minimum in [("laztty", 61), ("terminal-render", 71), ("session", 80),
                               ("session-wire", 80), ("win-ipc", 80)]:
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

    def test_llvm_omits_module_facade_but_runtime_still_has_to_pass(self):
        # #169: llvm-cov listed the new runtime but not the mod/use-only crate root.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            facade, runtime = "crates/win-ipc/src/lib.rs", "crates/win-ipc/src/runtime.rs"
            (root / facade).parent.mkdir(parents=True)
            (root / facade).write_text(
                "//! Windows local IPC runtime, security descriptors and named pipes.\n\n"
                "#[cfg(windows)]\npub mod pipe;\n#[cfg(windows)]\nmod runtime;\n"
                "#[cfg(windows)]\npub mod security;\n\n#[cfg(windows)]\npub use runtime::shared_runtime;\n")
            (root / runtime).write_text("pub fn shared_runtime() { initialize(); }\n")
            changes = {facade: {1, 6, 7, 9, 10, 11}, runtime: set(range(1, 19))}
            rows = {i: i != 17 for i in range(7, 18)}
            report = changed.summarize(changes, {runtime: rows}, root)
            self.assertEqual(report["files"][0]["status"], "no_executable_lines")
            self.assertEqual((report["covered"], report["total"]), (10, 11))
            self.assertEqual(report["files"][1]["missed"], ["17"])
            self.assertFalse(changed.evaluate(report)["failures"])
            rows[8] = rows[9] = False
            below = changed.summarize(changes, {runtime: rows}, root)
            self.assertIn("8/11 changed lines covered, need 80%", changed.evaluate(below)["failures"][0])
            missing = changed.summarize(changes, {"crates/win-ipc/src/pipe.rs": {1: True}}, root)
            self.assertEqual(changed.evaluate(missing)["failures"], [f"{runtime}: no LCOV measurement"])

    def test_missing_measurement_requires_a_complete_declaration_file_and_a_measured_crate(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = "crates/demo/src/nested/mod.rs"
            (root / path).parent.mkdir(parents=True)
            measured = {"crates/demo/src/other.rs": {1: True}}
            declarations = "mod worker; // worker entry point\npub(crate) use worker::{\n    start, stop,\n};\n"

            def status(coverage):
                return changed.summarize({path: {1}}, coverage, root)["status"]

            self.assertEqual(status(measured), "unmeasured")
            (root / path).write_text(declarations)
            self.assertEqual(status(measured), "no_executable_lines")
            for coverage in ({}, {"crates/other/src/module.rs": {1: True}},
                             {"crates/demo/src/tests.rs": {1: True}}, {**measured, path: {}}):
                with self.subTest(coverage=coverage):
                    self.assertEqual(status(coverage), "unmeasured")
            for body in ("", "// no declarations", declarations + "fn run() {}",
                         "mod worker; fn run() {}", "mod worker { fn run() {} }", "include!(\"worker.rs\");",
                         "#[generate]\nmod worker;", "pub use worker::start; setup!();"):
                with self.subTest(body=body):
                    (root / path).write_text(body)
                    self.assertEqual(status(measured), "unmeasured")

    def test_literal_table_has_no_code_but_function_initializers_still_need_lcov(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = "crates/core/src/nested/table.rs"
            (root / path).parent.mkdir(parents=True)
            table = "//! Coordinate examples.\n" + (
                "pub(super) const TABLE: [u32; 3] = [0x305,\n0x30d, 781,];\n"
            )
            (root / path).write_text(table)
            region = {path: {2, 3}}
            measured = {"crates/core/src/lib.rs": {1: True}}
            self.assertEqual(changed.summarize(region, measured, root)["status"],
                             "no_executable_lines")
            self.assertEqual(changed.summarize(region, {}, root)["status"], "unmeasured")
            for body in (table + "fn runtime() {}", table.replace("781", "generate()"),
                         table.replace("781", "const { generate() }"),
                         table.replace("781", "{ initialize(); 781 }"),
                         "#[custom_macro]\n" + table):
                with self.subTest(body=body):
                    (root / path).write_text(body)
                    self.assertEqual(changed.summarize(region, measured, root)["status"], "unmeasured")

    def test_uninstrumented_plain_declarations_need_no_runtime_coverage(self):
        constant = "//! A byte limit.\npub(crate) const LIMIT: u64 = 64 * 1_024 * 0x400;\n"
        types = (
            "pub use sibling::{First, Second};\n"
            "pub(crate) type Offset = (u16, u16);\n"
            "struct Empty;\npub struct Coordinates(pub(crate) Offset,);\n"
            "pub(crate) struct Layout { pub anchor: Anchor, pub offset: (u16, u16), }\n"
            "enum Anchor { Active, Relative(Offset), Viewport { col: u16, row: u16 }, }\n"
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = "crates/demo/src/boundary.rs"
            source = root / path
            source.parent.mkdir(parents=True)
            sibling = "crates/demo/src/worker.rs"
            coverage = {sibling: {1: True}}
            diff = {path: {1, 2}, sibling: {1}}
            for declarations in (constant, types, constant + types):
                with self.subTest(declarations=declarations):
                    source.write_text(declarations, encoding="utf-8")
                    report = changed.summarize(diff, coverage, root)
                    self.assertEqual(report["files"][0]["status"], "no_executable_lines")
                    self.assertEqual(report["total"], 1)
                    self.assertEqual(changed.evaluate(report)["failures"], [])
            for executable in (
                "fn run() { initialize(); }",
                "impl Layout { fn run(&self) { initialize(); } }",
                "mod nested { fn run() {} }",
                "make_types!();",
                "#[derive(Debug)] struct Derived;",
                "#[derive(custom::Debug)] struct Derived;",
                "#[generate] struct Generated;",
                "#[cfg_attr(windows, generate)] struct Generated;",
                "type Derived = make_type!();",
                "struct Generated { field: make_type!(), }",
                "enum Explicit { Variant = initialize(), }",
                "const COMPUTED: u64 = 64 * initialize();",
                "const COMPUTED: u64 = const { initialize() };",
                "static VALUE: u64 = 1;",
            ):
                with self.subTest(executable=executable):
                    source.write_text(constant + types + executable, encoding="utf-8")
                    report = changed.summarize(diff, coverage, root)
                    self.assertEqual(report["files"][0]["status"], "unmeasured")
                    self.assertEqual(changed.evaluate(report)["failures"], [f"{path}: no LCOV measurement"])

    def test_wire_facade_literal_constants_do_not_need_lcov_but_runtime_still_does(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = "crates/session-wire/src/lib.rs"
            runtime = "crates/session-wire/src/codec.rs"
            source = root / path
            source.parent.mkdir(parents=True)
            facade = (
                '//! Wire protocol exports.\n#![forbid(unsafe_code)]\nmod codec;\n'
                'pub use codec::{read, write};\n'
                '#[cfg(any(test, feature = "test-support"))]\npub use codec::test_read;\n'
                'pub const VERSION: u32 = 2;\n'
                'pub const FEATURE_BINARY_WIRE: &str = "binary-wire";\n'
            )
            source.write_text(facade)
            diff = {path: {2, 6, 8}, runtime: set(range(1, 6))}
            coverage = {runtime: dict.fromkeys(range(1, 6), True)}
            report = changed.summarize(diff, coverage, root)
            results = {row["path"]: row for row in report["files"]}
            self.assertEqual(results[path]["status"], "no_executable_lines")
            self.assertEqual((report["covered"], report["total"]), (5, 5))
            self.assertFalse(changed.evaluate(report)["failures"])

            coverage[runtime][1] = coverage[runtime][2] = False
            failures = changed.evaluate(changed.summarize(diff, coverage, root))["failures"]
            self.assertEqual(failures, ["crates/session-wire: 3/5 changed lines covered, need 80%"])
            unrelated = {"crates/other/src/codec.rs": {1: True}}
            missing = changed.evaluate(changed.summarize({path: {2}}, unrelated, root))
            self.assertEqual(missing["failures"], [f"{path}: no LCOV measurement"])

            for unsupported in (
                '#[cfg(any(test, feature = "test-support"))]\nmod test_support { fn run() {} }',
                '#[cfg(any(test, feature = "test-support"))]\nfn run() { untested(); }',
                '#[cfg_attr(test, generated)]\nmod generated;',
                '#![unknown]\nmod generated;',
                'pub const OTHER: u32 = compute();',
                'pub const OTHER: u32 = { compute() };',
                'pub const OTHER: &str = build!();',
                'pub static OTHER: u32 = 1;',
            ):
                with self.subTest(unsupported=unsupported):
                    source.write_text(facade + unsupported)
                    report = changed.summarize({path: {2}}, coverage, root)
                    self.assertEqual(changed.evaluate(report)["failures"], [f"{path}: no LCOV measurement"])

    def test_enforced_cli_preserves_failed_report_for_review(self):
        with tempfile.TemporaryDirectory() as directory:
            lcov, output = (Path(directory) / f for f in ("test.info", "out.json"))
            self.write_measurements(directory)
            lcov.write_text("SF:crates/laztty/src/ui.rs\n" + "".join(
                f"DA:{i},0\n" for i in range(1, 6)), encoding="utf-8")
            with patch.object(changed, "git", side_effect=["head", "base"]), redirect_stdout(StringIO()), \
                    patch.object(changed, "changed_lines", return_value={"crates/laztty/src/ui.rs": set(range(1, 6))}), \
                    patch.dict(os.environ, GITHUB_STEP_SUMMARY=""), \
                    patch("sys.argv", ["check", str(lcov), "--base", "base", "--output", str(output),
                                       "--complexity-dir", directory, "--enforce"]):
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
            self.write_measurements(directory)
            with patch.object(changed, "git", side_effect=["head", "base", diff]) as git, \
                    patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(summary)), redirect_stdout(StringIO()), \
                    patch("sys.argv", ["check", str(source), "--base", "base", "--output", str(output),
                                       "--complexity-dir", directory]):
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
