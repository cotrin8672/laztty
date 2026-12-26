"""Unit tests for tools/package_windows.py and the canonical Scoop manifest."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch
from zipfile import ZipFile

import package_windows
import windows_rollout_preflight as rollout
from distribution_desktop.bundle import (
    RUNTIME, SERVER_IMAGE, SIGNATURE, SPLIT_FORMAT, extract, verify_generation_manifest,
    verify_runtime_manifest,
)


class RuntimeEvidenceTests(unittest.TestCase):
    def test_legacy_bundle_records_both_roles(self):
        binaries = {name: {"path": name, "sha256": f"{i:064x}"}
                    for i, name in enumerate(RUNTIME, 1)}
        manifest = {name: entry["sha256"] for name, entry in binaries.items()}
        with patch.object(Path, "read_bytes", return_value=json.dumps(manifest).encode()) as read:
            record = verify_runtime_manifest(Path("bundle"), binaries)
        read.assert_called_once_with()
        self.assertEqual(record["generation_id"], manifest["laztty.exe"])
        self.assertEqual(record["client_image"], binaries["laztty.exe"])
        self.assertEqual(record["server_image"], binaries["laztty.exe"])

    def test_incomplete_mixed_or_unknown_runtime_manifest_is_rejected(self):
        binaries = {name: {"path": name, "sha256": f"{i:064x}"}
                    for i, name in enumerate(RUNTIME, 1)}
        manifest = {name: entry["sha256"] for name, entry in binaries.items()}
        for altered in (
            {name: digest for name, digest in manifest.items() if name != "conpty.dll"},
            dict(manifest, **{"laztty.exe": manifest["OpenConsole.exe"]}),
            dict(manifest, **{"laztty-server.exe": manifest["laztty.exe"]}),
        ):
            with self.subTest(manifest=altered), patch.object(
                Path, "read_bytes", return_value=json.dumps(altered).encode()
            ):
                with self.assertRaisesRegex(RuntimeError, "does not describe"):
                    verify_runtime_manifest(Path("bundle"), binaries)


class GenerationBundleTests(unittest.TestCase):
    def package(self, folder, *, remove=(), changes=None, extras=(), manifest=None):
        payloads = {"laztty.exe": b"client", "conpty.dll": b"conpty",
                    "OpenConsole.exe": b"openconsole", SERVER_IMAGE: b"server"}
        payloads.update(changes or {})
        expected = {"format": SPLIT_FORMAT, **{
            name: hashlib.sha256(data).hexdigest() for name, data in payloads.items()
        }}
        # Shape-only fixture. It is not a signature and cannot launch anything.
        # The Windows app, not this archive parser, checks actual signatures.
        files = payloads | {package_windows.RUNTIME_MANIFEST: manifest or json.dumps(expected),
                            SIGNATURE: b"f" * 64}
        path = folder / "fixture.zip"
        with ZipFile(path, "w") as package:
            for name, data in files.items():
                if name not in remove:
                    package.writestr(name, data)
            for name in extras:
                package.writestr(name, b"duplicate")
        return path

    def test_exact_split_archive_selects_distinct_roles_and_an_incompatible_registry_name(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = self.package(root)
            original = path.read_bytes()
            with self.assertRaisesRegex(RuntimeError, "single-executable"):
                extract(path, root / "legacy")
            directory = root / "runtime"
            files = extract(path, directory, allow_split=True)
            identity = verify_generation_manifest(directory, files)
            self.assertEqual(identity["generation_id"],
                             "8e2334b6731aa57b01f2ccba92ec2cd6fd3e3c0cab6b1329fe0ea6c83e5970b6")
            self.assertEqual(identity["directory_key"], "split-v1-" + identity["generation_id"])
            self.assertEqual(identity["client_image"], files["laztty.exe"])
            self.assertEqual(identity["server_image"], files[SERVER_IMAGE])
            self.assertEqual(path.read_bytes(), original)

    def test_incomplete_or_duplicate_split_members_fail_before_extraction(self):
        for kwargs in ({"remove": (SIGNATURE,)}, {"remove": (SERVER_IMAGE,)},
                       {"extras": (SERVER_IMAGE.upper(),)}, {"extras": (SIGNATURE.upper(),)}):
            with self.subTest(kwargs=kwargs), TemporaryDirectory() as tmp:
                root = Path(tmp)
                directory = root / "runtime"
                with self.assertRaisesRegex(RuntimeError, "Expected one ZIP entry"):
                    extract(self.package(root, **kwargs), directory, allow_split=True)
                self.assertFalse(directory.exists())

    def test_bad_split_manifest_or_same_role_image_fails_without_legacy_fallback(self):
        cases = (
            ({"manifest": '{"format":"laztty-split-v2"}'}, "does not describe"),
            ({"manifest": '{"format":"laztty-split-v1","format":"laztty-split-v1"}'}, "Duplicate"),
            ({"changes": {SERVER_IMAGE: b"client"}}, "roles must differ"),
            ({"remove": (SERVER_IMAGE, SIGNATURE)}, "does not describe"),
        )
        for kwargs, reason in cases:
            with self.subTest(kwargs=kwargs), TemporaryDirectory() as tmp:
                root = Path(tmp)
                path = self.package(root, **kwargs)
                directory = root / "runtime"
                files = extract(path, directory, allow_split=True)
                with self.assertRaisesRegex(RuntimeError, reason):
                    verify_generation_manifest(directory, files)


class PackageWindowsTests(unittest.TestCase):
    def test_canonical_manifest_has_official_checkver_and_autoupdate(self):
        manifest = json.loads(package_windows.DEFAULT_MANIFEST.read_text(encoding="utf-8"))
        self.assertEqual(manifest["checkver"], "github")
        self.assertEqual(
            manifest["autoupdate"]["architecture"]["64bit"]["url"],
            "https://github.com/cotrin8672/laztty/releases/download/v$version/laztty-windows-x64.zip",
        )
        self.assertIn("laztty.exe", manifest["bin"])

    def test_split_runtime_bytes_match_the_signed_rust_fixture(self):
        binaries = (*package_windows.X64_BINARIES, package_windows.SPLIT_SERVER)

        def manifest(root):
            hashes = {name: hashlib.sha256((root / name).read_bytes()).hexdigest()
                      for name in binaries}
            return package_windows.encode_runtime_manifest(hashes)

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("laztty.exe", "conpty.dll", "OpenConsole.exe"):
                (root / name).write_bytes(name.encode())
            with self.assertRaises(FileNotFoundError):
                manifest(root)
            server = root / "laztty-server.exe"
            server.write_bytes(b"laztty.exe")
            with self.assertRaisesRegex(ValueError, "different images"):
                manifest(root)
            server.write_bytes(b"laztty-server.exe")
            fixture = package_windows.ROOT / "tests/fixtures/split-runtime-v1.json"
            self.assertEqual(manifest(root), fixture.read_text(encoding="utf-8"))

    def test_render_manifest_updates_release_fields_without_mutating_template(self):
        canonical = json.loads(package_windows.DEFAULT_MANIFEST.read_text(encoding="utf-8"))
        template = json.loads(json.dumps(canonical))
        template["bin"] = ["laztty.exe", "laztty-view.exe"]
        original = json.loads(json.dumps(template))
        rendered = package_windows.render_manifest(
            template,
            version="0.4.0",
            download_base="https://example.invalid/releases/download/v0.4.0/",
            archive_name="laztty-windows-x64.zip",
            digest="0" * 64,
        )
        self.assertEqual(rendered["version"], "0.4.0")
        self.assertEqual(
            rendered["architecture"]["64bit"]["url"],
            "https://example.invalid/releases/download/v0.4.0/laztty-windows-x64.zip",
        )
        self.assertEqual(rendered["architecture"]["64bit"]["hash"], "0" * 64)
        self.assertEqual(rendered["bin"], ["laztty.exe"])
        for key in ("description", "homepage", "license", "shortcuts", "checkver", "autoupdate"):
            self.assertEqual(rendered[key], canonical[key])
        self.assertEqual(template, original)


class NativeRolloutPreflightTests(unittest.TestCase):
    def test_requires_unambiguous_medium_token_without_admin_membership(self):
        def row(sid):
            return f'"test label","test type","{sid}","test, attributes"'.encode()

        medium = row("S-1-16-8192")
        high = row("S-1-16-12288")
        administrators = row("S-1-5-32-544")
        shell32 = Mock(IsUserAnAdmin=lambda: False)
        with patch.object(rollout.ctypes, "windll", Mock(shell32=shell32), create=True), \
                patch.object(rollout, "windows_in_job", return_value=False), \
                patch.object(rollout.subprocess, "check_output", return_value=medium) as whoami:
            rollout.check_native_runner()
            whoami.assert_called_once_with(["whoami.exe", "/groups", "/fo", "csv", "/nh"])
            for groups in (b"", high, medium + b"\n" + high, medium + b"\n" + administrators):
                with self.subTest(groups=groups), self.assertRaisesRegex(RuntimeError, "Medium integrity"):
                    whoami.return_value = groups
                    rollout.check_native_runner()

    def test_optimized_python_cannot_start_native_coverage(self):
        result = subprocess.run(
            [sys.executable, "-O", "-c", "from windows_rollout_preflight import require_assertions; require_assertions()"],
            cwd=Path(__file__).resolve().parent, capture_output=True, text=True, check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("requires enabled Python assertions", result.stderr)

    def test_pinned_zip_checks_actual_bytes(self):
        with TemporaryDirectory() as tmp:
            archive = Path(tmp) / "test.zip"
            archive.write_bytes(b"pinned fixture")
            expected = hashlib.sha256(b"pinned fixture").hexdigest().upper()
            self.assertEqual(rollout.verified_archive(archive, expected), archive.resolve())
            with self.assertRaisesRegex(ValueError, "exact SHA-256"):
                rollout.verified_archive(archive, expected[:12])
            archive.write_bytes(b"different bytes")
            with self.assertRaisesRegex(ValueError, "does not match"):
                rollout.verified_archive(archive, expected)


if __name__ == "__main__":
    unittest.main()
