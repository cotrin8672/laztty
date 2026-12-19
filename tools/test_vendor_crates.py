import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import vendor_crates


class VendorCratesTests(unittest.TestCase):
    def test_archive_urls(self) -> None:
        self.assertEqual(
            vendor_crates.SPECS["portable-pty"].archive_url("0.9.0"),
            "https://static.crates.io/crates/portable-pty/portable-pty-0.9.0.crate",
        )
        self.assertEqual(
            vendor_crates.SPECS["libghostty-vt"].archive_url("deadbeef"),
            "https://github.com/Uzaaft/libghostty-rs/archive/deadbeef.tar.gz",
        )

    def test_prune_tree(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "examples").mkdir()
            (root / "examples" / "demo.rs").write_text("fn main() {}\n", encoding="utf-8")
            (root / "Cargo.lock").write_text("lock\n", encoding="utf-8")
            (root / "src").mkdir()
            (root / "src" / "lib.rs").write_text("pub fn ok() {}\n", encoding="utf-8")

            vendor_crates.prune_tree(root, ("examples", "Cargo.lock", "missing"))

            self.assertFalse((root / "examples").exists())
            self.assertFalse((root / "Cargo.lock").exists())
            self.assertTrue((root / "src" / "lib.rs").is_file())

    def test_compute_apply_and_verify_roundtrip(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            upstream = root / "upstream"
            vendor = root / "vendor"
            rebuilt = root / "rebuilt"
            (upstream / "src").mkdir(parents=True)
            (vendor / "src").mkdir(parents=True)
            (rebuilt / "src").mkdir(parents=True)

            (upstream / "src" / "lib.rs").write_text("pub fn a() -> u32 { 1 }\n", encoding="utf-8")
            (rebuilt / "src" / "lib.rs").write_text("pub fn a() -> u32 { 1 }\n", encoding="utf-8")

            (vendor / "src" / "lib.rs").write_text("pub fn a() -> u32 { 2 }\n", encoding="utf-8")
            (vendor / "src" / "extra.rs").write_text("pub fn b() {}\n", encoding="utf-8")

            patch_text = vendor_crates.compute_patch(upstream, vendor)
            self.assertIn("src/lib.rs", patch_text)
            self.assertIn("src/extra.rs", patch_text)

            patch_file = root / "crate.patch"
            patch_file.write_text(patch_text, encoding="utf-8", newline="\n")
            vendor_crates.apply_patch(rebuilt, patch_file)

            self.assertIsNone(vendor_crates.verify_trees_equal(rebuilt, vendor))

            (rebuilt / "src" / "lib.rs").write_text("pub fn a() -> u32 { 3 }\n", encoding="utf-8")
            self.assertIsNotNone(vendor_crates.verify_trees_equal(rebuilt, vendor))


if __name__ == "__main__":
    unittest.main()
