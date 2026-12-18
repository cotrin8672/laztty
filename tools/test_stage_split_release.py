import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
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
        self.body = release.runtime_body(lambda name: (self.stage / name).read_bytes())
        (self.stage / release.RUNTIME_MANIFEST).write_bytes(self.body)
        self.sig.write_bytes(self.key.sign(self.body))

    def assemble(self):
        return release.assemble(self.stage, self.sig, self.candidate, "1.0.0", self.pins)

    def test_exact_candidate_passes(self):
        digest = self.assemble()
        self.assertEqual(release.verify(self.candidate, "1.0.0", digest, self.pins), digest)
        manifest = json.loads((self.candidate / "laztty.json").read_bytes())
        self.assertEqual(manifest["bin"], ["laztty.exe"])
        self.assertEqual(manifest["architecture"]["64bit"]["hash"], digest)

    def test_wrong_key_fails_before_package(self):
        self.sig.write_bytes(Ed25519PrivateKey.generate().sign(self.body))
        with self.assertRaisesRegex(ValueError, "pinned production"):
            self.assemble()
        self.assertFalse(self.candidate.exists())

    def test_staged_runtime_must_match_signed_bytes(self):
        (self.stage / release.IMAGES[0]).write_bytes(b"changed")
        with self.assertRaises(ValueError):
            self.assemble()

    def test_zip_and_manifest_cannot_change_after_acceptance(self):
        digest = self.assemble()
        path = self.candidate / "laztty.json"
        path.write_bytes(path.read_bytes() + b"\n")
        with self.assertRaisesRegex(ValueError, "Scoop manifest"):
            release.verify(self.candidate, "1.0.0", digest, self.pins)
        with self.assertRaisesRegex(ValueError, "approved SHA-256"):
            release.verify(self.candidate, "1.0.0", "0" * 64, self.pins)

    def test_production_list_has_no_fallback(self):
        pin_source = self.stage / "build.rs"
        pin_source.write_text("const APPROVED_KEYS: &[[u8; 32]] = &[];")
        with patch.object(release, "PIN_SOURCE", pin_source):
            with self.assertRaisesRegex(ValueError, "no supported production"):
                release.production_keys()
            encoded = ", ".join(map(str, self.pins[0]))
            pin_source.write_text("const APPROVED_KEYS: &[[u8; 32]] = &[[" + encoded + "]];")
            self.assertEqual(release.production_keys(), self.pins)
