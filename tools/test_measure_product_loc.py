# /// script
# requires-python = ">=3.12"
# dependencies = ["tree-sitter==0.25.2", "tree-sitter-rust==0.24.2"]
# ///
"""Focused checks for the post-release LOC counter."""

import unittest

from measure_product_loc import totals


class ProductLocTests(unittest.TestCase):
    def count(self, source):
        return totals({"crates/c/src/lib.rs": source.encode()})["TOTAL"]

    def test_only_code_lines_including_strings_and_mixed_comments(self):
        self.assertEqual(self.count('''
            //! docs
            /* outside /* nested */ */
            fn x() {
                let s = r#"/* literal */"#; // outside
                /* comment */ let c = '/';
                let _ = s; /* multiline
                comment */
            }
            '''), [5, 0])

    def test_inline_test_support_and_negative_cfg(self):
        self.assertEqual(self.count('''
            #[cfg(not(test))]
            fn product() {}
            #[cfg(any(windows, test))]
            fn also_product() {}
            #[cfg(all(unix, not(feature = "gpu-audit")))]
            fn another_product() {}
            #[cfg(any(test, feature = "test-support"))]
            fn helper() {}
            #[cfg(all(test, feature = "x"))]
            #[allow(dead_code)]
            mod tests {
                fn nested() {}
            }
            #[test]
            fn a_test() {}
            '''), [6, 9])

    def test_kani_harness_is_test_code_but_not_kani_is_product(self):
        self.assertEqual(self.count("""
            #[cfg(kani)]
            mod proofs {
                fn check() {}
            }
            #[cfg(not(kani))]
            fn normal() {}
            """), [2, 4])

    def test_enabled_test_features_are_explicit(self):
        for feature in ("test-support", "gpu-audit", "apc-fuzzing", "resume-fuzzing"):
            with self.subTest(feature=feature):
                self.assertEqual(self.count(f'''
                    #[cfg(feature = "{feature}")]
                    fn helper() {{}}
                    #[cfg(feature = "production-test-mode")]
                    fn opt_in_product() {{}}
                    '''), [2, 2])

    def test_test_module_excludes_descendants_not_lookalikes(self):
        self.assertEqual(totals({
            "crates/c/src/lib.rs": b"mod probe_support_live;\n#[cfg(test)]\nmod probe_support;\n",
            "crates/c/src/probe_support/mod.rs": b"mod branch;\nfn fixture() {}\n",
            "crates/c/src/probe_support/branch.rs": b"mod leaf;\nfn sample() {}\n",
            "crates/c/src/probe_support/branch/leaf.rs": b"fn case() {}\n",
            "crates/c/src/probe_support_live.rs": b"fn live() {}\n",
        })["TOTAL"], [2, 7])

    def test_can_move_inline_test_to_a_named_nonstandard_file(self):
        main = "crates/c/src/lib.rs"
        before = totals({main: b"fn live() {}\n#[cfg(test)]\nmod checks { fn check() {} }\n"})
        after = totals({
            main: b'fn live() {}\n#[cfg(test)]\n#[path = "fixtures.rs"]\nmod checks;\n',
            "crates/c/src/fixtures.rs": b"mod nested;\nfn check() {}\n",
            "crates/c/src/fixtures/nested.rs": b"fn fixture() {}\n",
        })
        self.assertEqual(before["TOTAL"][0], 1)
        self.assertEqual(after["TOTAL"], [1, 6])

    def test_module_move_between_crates_does_not_change_product_total(self):
        before = {"crates/a/src/lib.rs": b"fn model() {}\n"}
        after = {"crates/b/src/lib.rs": b"fn model() {}\n"}
        self.assertEqual(totals(before)["TOTAL"], totals(after)["TOTAL"])

    def test_inner_cfg_and_integration_target(self):
        self.assertEqual(totals({
            "crates/a/src/lib.rs": b"#![cfg(test)]\nfn fixture() {}\n",
            "crates/a/tests/integration.rs": b"fn test() {}\n",
        })["TOTAL"], [0, 3])

    def test_cfg_on_field_does_not_leave_a_production_comma(self):
        self.assertEqual(self.count("""
            struct X {
                #[cfg(test)]
                helper: bool,
                value: bool,
            }
            """), [3, 2])

    def test_shared_line_is_not_subtracted_from_product(self):
        self.assertEqual(self.count("fn f() {} #[test] fn test() {}\n"), [1, 0])

    def test_parse_errors_do_not_silently_lower_product_count(self):
        with self.assertRaisesRegex(ValueError, "syntax error"):
            self.count("fn")


if __name__ == "__main__":
    unittest.main()
