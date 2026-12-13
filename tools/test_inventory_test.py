"""Drift between the Rust source inventory and the selected test lists."""

from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from test_inventory import check, declarations, inventory


class InventoryTest(unittest.TestCase):
    def test_new_feature_gated_ignore_fails_with_source_location(self):
        with TemporaryDirectory() as directory, redirect_stdout(StringIO()):
            root = Path(directory)
            (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]')
            source = root / "crates/renderer/src/extra.rs"
            source.parent.mkdir(parents=True)
            source.write_text(
                '#[cfg(feature = "audit")]\n#[test]\n#[ignore = "needs GPU"]\nfn pixels() {}'
            )
            with self.assertRaisesRegex(ValueError, "extra.rs:3: unclassified.*extra::pixels"):
                check(inventory(root), [])

    def test_unexplained_and_conditional_ignores_require_review(self):
        for attr in ('#[ignore]', '#[ignore = " "]', '#[cfg_attr(windows, ignore)]'):
            with self.subTest(attr=attr), self.assertRaisesRegex(ValueError, "foo.rs:2"):
                list(declarations("foo.rs", f"#[test]\n{attr}\nfn sample() {{}}"))

    def test_missing_runner_target_fails_even_if_others_match(self):
        with redirect_stdout(StringIO()), self.assertRaisesRegex(ValueError, "example/stale"):
            check(
                [("example", "still_here", "needs GPU", "foo.rs:1")],
                [("example", "still_here", "debug"), ("example", "stale", "manual")],
            )
