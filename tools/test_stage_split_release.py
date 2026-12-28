import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
import build_cef
import stage_split_release as release


class SplitRelease(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        self.stage = root / "stage"
        self.stage.mkdir()
        self.candidate = root / "candidate"
        self.sig = root / "runtime.sig"
        self.key = Ed25519PrivateKey.generate()
        self.pins = (self.key.public_key().public_bytes_raw(),)
        for name in release.PAYLOAD - {release.RUNTIME_MANIFEST, release.RUNTIME_SIGNATURE}:
            item = self.stage / name
            item.parent.mkdir(exist_ok=True, parents=True)
            item.write_bytes(b"\0" * 60 + b"\x40\0\0\0PE\0\0\x64\x86" + name.encode())
        with (self.stage / "laztty.exe").open("ab") as client:
            client.write(build_cef.encode({name: build_cef.digest(self.stage / "cef" / name)
                                           for name in build_cef.FILES}))
        self.body = release.runtime_body(lambda name: (self.stage / name).read_bytes())
        (self.stage / release.RUNTIME_MANIFEST).write_bytes(self.body)
        self.sig.write_bytes(self.key.sign(self.body))

    def assemble(self):
        return release.assemble(self.stage, self.sig, self.candidate, "0.6.0", self.pins)

    def test_exact_candidate_passes(self):
        digest = self.assemble()
        self.assertEqual(release.verify(self.candidate, "0.6.0", digest, self.pins), digest)
        manifest = json.loads((self.candidate / "laztty.json").read_bytes())
        self.assertEqual(manifest["bin"], ["laztty.exe"])
        self.assertEqual(manifest["architecture"]["64bit"]["hash"], digest)

    def test_release_routes(self):
        for v in ("0.4.0", "0.5.0", "0.5.42"):
            with self.assertRaises(ValueError):
                release.version_url(v)
        for v in ("0.6.0-rc1", "0.6.0", "0.12.0", "1.0.0", "2.0.0-alpha.1"):
            self.assertTrue(release.version_url(v).endswith("/v" + v))
        for v in ("0.5", "0.05.0", "0.6.0-01", "0.6.0/unsafe"):
            with self.assertRaises(ValueError):
                release.version_url(v)

    def test_rc_candidate_stages_and_verifies_under_its_own_version(self):
        v = "0.6.0-rc1"
        digest = release.assemble(self.stage, self.sig, self.candidate, v, self.pins)
        self.assertEqual(release.verify(self.candidate, v, digest, self.pins), digest)
        with self.assertRaisesRegex(ValueError, "Scoop manifest"):
            release.verify(self.candidate, "0.6.0", digest, self.pins)

    def test_wrong_key_fails_before_package(self):
        self.sig.write_bytes(Ed25519PrivateKey.generate().sign(self.body))
        with self.assertRaisesRegex(ValueError, "pinned production"):
            self.assemble()
        self.assertFalse(self.candidate.exists())

    def test_staged_runtime_must_match_signed_bytes(self):
        (self.stage / release.IMAGES[0]).write_bytes(b"changed")
        with self.assertRaises(ValueError):
            self.assemble()

    def test_cef_is_bound_by_the_signed_client(self):
        for name in ("laztty-cef.dll", "libcef.dll", "locales/ja.pak", "resources.pak"):
            with self.subTest(name=name):
                item = self.stage / "cef" / name
                data = item.read_bytes()
                try:
                    item.write_bytes(data + b"modified")
                    with self.assertRaisesRegex(ValueError, "CEF payload differs"):
                        self.assemble()
                    self.assertFalse(self.candidate.exists())
                finally:
                    item.write_bytes(data)

    def test_stage_rejects_missing_license(self):
        try:
            from package_windows import REQUIRED_FILES
        except ImportError:
            REQUIRED_FILES = release.REQUIRED_FILES
        for name in ("ConPTY-LICENSE.txt", "Ghostty-VT-LICENSE.txt", "Orzma-LICENSE.txt"):
            with self.subTest(name=name):
                self.assertIn(name, REQUIRED_FILES)
                path = self.stage / name
                data = path.read_bytes()
                try:
                    path.unlink()
                    with self.assertRaisesRegex(ValueError, "unexpected unsigned staging layout"):
                        self.assemble()
                    self.assertFalse(self.candidate.exists())
                finally:
                    path.write_bytes(data)

    def test_stage_rejects_extra_files(self):
        for name in ("laztty-view.exe", "integrations/neovim/Laztty-Server.exe", "cef/extra.dll"):
            with self.subTest(name=name):
                path = self.stage / name
                path.parent.mkdir(parents=True, exist_ok=True)
                try:
                    path.write_bytes(b"extra")
                    with self.assertRaisesRegex(ValueError, "unexpected unsigned staging layout"):
                        self.assemble()
                    self.assertFalse(self.candidate.exists())
                finally:
                    path.unlink()

    def test_zip_and_manifest_cannot_change_after_acceptance(self):
        digest = self.assemble()
        path = self.candidate / "laztty.json"
        path.write_bytes(path.read_bytes() + b"\n")
        with self.assertRaisesRegex(ValueError, "Scoop manifest"):
            release.verify(self.candidate, "0.6.0", digest, self.pins)
        with self.assertRaisesRegex(ValueError, "approved SHA-256"):
            release.verify(self.candidate, "0.6.0", "0" * 64, self.pins)

    def test_production_list_has_no_fallback(self):
        pin_source = self.stage / "build.rs"
        pin_source.write_text("const APPROVED_KEYS: &[[u8; 32]] = &[];")
        with patch.object(release, "PIN_SOURCE", pin_source):
            with self.assertRaisesRegex(ValueError, "no supported production"):
                release.production_keys()
            encoded = ", ".join(map(str, self.pins[0]))
            pin_source.write_text("const APPROVED_KEYS: &[[u8; 32]] = &[[" + encoded + "]];")
            self.assertEqual(release.production_keys(), self.pins)
