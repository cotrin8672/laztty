import hashlib
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

from check_scoop_release import reconcile


class ScoopTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.zip = Path(tmp.name) / "test.zip"

    def manifests(self, names, version, old, new):
        with ZipFile(self.zip, "w") as archive:
            for name in names:
                archive.writestr(name, b"fixture")
        return tuple(
            {"version": version, "bin": bins, "architecture": {"64bit": {
                "url": f"https://github.com/o/r/releases/download/v{version}/laztty-windows-x64.zip",
                "hash": hashlib.sha256(self.zip.read_bytes()).hexdigest(),
            }}} for bins in (old, new)
        )

    def test_stable_legacy_retains_viewer(self):
        old, new = self.manifests(["laztty.exe", "laztty-view.exe"], "0.4.0",
                                  ["laztty.exe", "laztty-view.exe"], ["laztty.exe", "laztty-view.exe"])
        self.assertEqual(reconcile(old, new, self.zip, "o/r"), old)

    def test_cutover_and_idempotence(self):
        old, new = self.manifests(["laztty.exe", "laztty-server.exe",
                                   "laztty-runtime.json", "laztty-runtime.sig"], "0.6.0",
                                  ["laztty.exe", "laztty-view.exe"], ["laztty.exe"])
        result = reconcile(old, new, self.zip, "o/r")
        self.assertEqual(result, new)
        self.assertEqual(reconcile(result, new, self.zip, "o/r"), result)

    def test_stale_launcher_or_mismatched_release_fails(self):
        old, new = self.manifests(["laztty.exe"], "0.4.1",
                                  ["laztty.exe"], ["laztty.exe", "laztty-view.exe"])
        with self.assertRaisesRegex(ValueError, "bin list"):
            reconcile(old, new, self.zip, "o/r")
        new["version"] = "1.0.1"
        with self.assertRaisesRegex(ValueError, "selected release"):
            reconcile(old, new, self.zip, "o/r")

    def test_bad_digest_and_incomplete_split_rejected(self):
        old, new = self.manifests(["laztty.exe", "laztty-server.exe"], "0.6.0",
                                  ["laztty.exe"], ["laztty.exe"])
        with self.assertRaisesRegex(ValueError, "split ZIP"):
            reconcile(old, new, self.zip, "o/r")
        new["architecture"]["64bit"]["hash"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "ZIP bytes"):
            reconcile(old, new, self.zip, "o/r")

    def test_monolithic_packages_in_split_era_are_rejected(self):
        for version in ("0.6.0", "0.10.1", "1.0.0", "2.0.0"):
            with self.subTest(version=version):
                old, new = self.manifests(["laztty.exe"], version, ["laztty.exe"], ["laztty.exe"])
                with self.assertRaisesRegex(ValueError, "expected a split ZIP"):
                    reconcile(old, new, self.zip, "o/r")

    def test_legacy_monolith_allows_runtime_manifest_but_not_signature(self):
        files = ["laztty.exe", "laztty-runtime.json"]
        old, new = self.manifests(files, "0.4.1", ["laztty.exe"], ["laztty.exe"])
        self.assertEqual(reconcile(old, new, self.zip, "o/r"), old)
        old, new = self.manifests(files + ["laztty-runtime.sig"], "0.4.1",
                                  ["laztty.exe"], ["laztty.exe"])
        with self.assertRaisesRegex(ValueError, "orphan split signature"):
            reconcile(old, new, self.zip, "o/r")

    def test_05_removes_only_the_viewer_shim(self):
        bins = ["laztty.exe"]
        names = bins + ["laztty-runtime.json"]
        old, new = self.manifests(names, "0.5.0", bins + ["laztty-view.exe"], bins)
        self.assertEqual(reconcile(old, new, self.zip, "o/r"), new)
        old, new = self.manifests(names + ["laztty-view.exe"], "0.5.1", bins, bins + ["laztty-view.exe"])
        with self.assertRaisesRegex(ValueError, "one application"):
            reconcile(old, new, self.zip, "o/r")

    def test_split_zip_before_cutover_is_rejected(self):
        files = ["laztty.exe", "laztty-server.exe", "laztty-runtime.json", "laztty-runtime.sig"]
        old, new = self.manifests(files, "0.5.2", ["laztty.exe"], ["laztty.exe"])
        with self.assertRaisesRegex(ValueError, "monolithic ZIP"):
            reconcile(old, new, self.zip, "o/r")

    def test_prerelease_never_advances_the_stable_bucket(self):
        files = ["laztty.exe", "laztty-server.exe", "laztty-runtime.json", "laztty-runtime.sig"]
        old, new = self.manifests(files, "0.6.0-rc1", ["laztty.exe"], ["laztty.exe"])
        with self.assertRaisesRegex(ValueError, "stable release"):
            reconcile(old, new, self.zip, "o/r")
