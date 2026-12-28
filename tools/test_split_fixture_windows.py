"""Check fixture ZIP bytes, trust metadata, and the public-only Scoop entry."""

from contextlib import redirect_stderr, redirect_stdout
import ctypes
import io
import json
from pathlib import Path
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch
from zipfile import ZipFile

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

import build_cef
from build_split_fixture_windows import (
    IMAGES, PAIR_FILES, cargo_argv, cargo_image, main, package_fixture, run_native, verify_installed,
)
from package_windows import RUNTIME_MANIFEST, RUNTIME_SIGNATURE
from windows_rollout_preflight import check_native_runner, native_result, verified_archive


def pe_placeholder(image):
    # A tiny header tests packaging on any OS. It is never executed.
    header = bytearray(0x60)
    struct.pack_into("<I", header, 0x3C, 0x40)
    header[0x40:0x46] = b"PE\x00\x00\x64\x86"
    return header + image


class SplitFixtureTest(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.stage = self.root / "stage"
        self.stage.mkdir()
        self.dest = self.root / "dest"
        self.dest.mkdir()
        self.key = Ed25519PrivateKey.generate()
        for name in IMAGES:
            (self.stage / name).write_bytes(pe_placeholder(name.encode()))

    def stage_cef(self):
        (self.stage / "cef/locales").mkdir(parents=True)
        for name in build_cef.FILES:
            (self.stage / "cef" / name).write_bytes(name.encode())
        with (self.stage / "laztty.exe").open("ab") as client:
            client.write(build_cef.encode({name: build_cef.digest(self.stage / "cef" / name)
                                           for name in build_cef.FILES}))

    def test_stage_bootstrap_and_client_binding(self):
        runtime = self.root / "release"
        runtime.mkdir()
        names = ("laztty-cef.exe", "laztty-cef.dll", "libcef.dll", "locales/ja.pak")
        for name in ("bootstrap.exe", "laztty_cef.dll", "libcef.dll", "locales/ja.pak", "old.dll"):
            source = runtime / name
            source.parent.mkdir(exist_ok=True)
            source.write_bytes(pe_placeholder(name.encode()))
        with patch.object(build_cef, "FILES", names):
            manifest = build_cef.prepare(runtime, self.stage)
            with self.assertRaisesRegex(ValueError, "does not embed"):
                build_cef.stage(manifest, b"old client", self.dest)
            client = b"client" + manifest.read_bytes()
            build_cef.stage(manifest, client, self.dest)
            root = self.dest / "cef"
            self.assertEqual((root / "laztty-cef.exe").read_bytes(), (runtime / "bootstrap.exe").read_bytes())
            self.assertEqual((root / "laztty-cef.dll").read_bytes(), (runtime / "laztty_cef.dll").read_bytes())
            self.assertFalse((root / "old.dll").exists())
            (root / "injected.dll").touch()
            with self.assertRaisesRegex(ValueError, "unexpected CEF layout"):
                build_cef.stage(manifest, client, self.dest)

    def test_development_build_signs_only_with_a_fresh_ephemeral_key(self):
        from unittest.mock import patch
        from build_split_fixture_windows import build_development

        keys = []
        def check(dest, key, version, env):
            self.assertEqual(dest, self.dest)
            self.assertEqual(env, key.public_key().public_bytes_raw().hex())
            keys.append(env)
            return key.public_key()
        with patch("build_split_fixture_windows.build_environment", side_effect=lambda public: public), \
             patch("build_split_fixture_windows.build_fixture", side_effect=check):
            for _ in range(2):
                build_development(self.dest)
        self.assertNotEqual(*keys)

    def test_one_generation_rejects_legacy_zip_before_native_preflight(self):
        argv = [
            "build_split_fixture_windows.py",
            "--out", str(self.root / "out"),
            "--one-generation",
            "--legacy-zip", str(self.root / "old.zip"),
            "--legacy-sha256", "0" * 64,
        ]
        stderr = io.StringIO()
        with patch.object(sys, "argv", argv), \
             patch("build_split_fixture_windows.os.name", "nt"), \
             patch("windows_rollout_preflight.check_native_runner") as preflight, \
             patch("windows_rollout_preflight.verified_archive") as verify_legacy, \
             redirect_stderr(stderr), \
             self.assertRaises(SystemExit) as caught:
            main()
        self.assertEqual(caught.exception.code, 2)
        self.assertIn("--legacy-zip requires two generations", stderr.getvalue())
        preflight.assert_not_called()
        verify_legacy.assert_not_called()

    def test_one_generation_managed_connect_writes_smoke_report(self):
        out = self.root / "one-gen"
        archive = out / "laztty-windows-x64.zip"
        generation_id = "a" * 64
        proof = {"mode": "elevated-job-managed-only", "authenticated_control": True}

        def fake_build(dest):
            self.assertEqual(dest, out.resolve())
            dest.mkdir()
            return archive, {"generation_id": generation_id}

        argv = [
            "build_split_fixture_windows.py",
            "--out", str(out),
            "--one-generation",
            "--check-managed-connect",
            "--expect-source", "deadbeef",
            "--expect-tree", "cafebabe",
        ]
        stdout = io.StringIO()
        shell32 = Mock(IsUserAnAdmin=lambda: True)
        with patch.object(sys, "argv", argv), \
             patch("build_split_fixture_windows.os.name", "nt"), \
             patch.object(ctypes, "windll", Mock(shell32=shell32), create=True), \
             patch("windows_rollout_preflight.windows_in_job", return_value=True), \
             patch("split_managed_smoke.check_runner") as check_runner, \
             patch("split_managed_smoke.verify_source") as verify_source, \
             patch("split_managed_smoke.verify_managed_pair", return_value=proof) as verify_pair, \
             patch("build_split_fixture_windows.build_development", side_effect=fake_build) as build_dev, \
             redirect_stdout(stdout):
            main()
        check_runner.assert_called_once()
        build_dev.assert_called_once_with(out.resolve())
        verify_pair.assert_called_once_with(archive, generation_id)
        self.assertEqual(verify_source.call_count, 2)
        self.assertEqual(json.loads((out / "smoke.json").read_text(encoding="utf-8")), {
            "mode": "elevated-job-managed-only",
            "authenticated_control": True,
            "fixture_only": True,
            "generation_id": generation_id,
            "source_sha": "deadbeef",
            "source_tree": "cafebabe",
        })
        self.assertFalse((out / "fixture-report.json").exists())
        self.assertIn(generation_id, stdout.getvalue())

    def test_archive_contains_signed_pair_without_any_private_key_or_release_update(self):
        self.stage_cef()
        archive, identity = package_fixture(self.stage, self.dest, self.key)
        manifest = json.loads((self.dest / "laztty.json").read_bytes())
        self.assertEqual(identity["layout"], "laztty-split-v1")
        self.assertEqual(manifest["bin"], ["laztty.exe"])
        self.assertNotIn("autoupdate", manifest)
        with ZipFile(archive) as package:
            self.assertCountEqual(package.namelist(), PAIR_FILES)
            body, signature = (package.read(name) for name in (RUNTIME_MANIFEST, RUNTIME_SIGNATURE))
            self.assertEqual(len(signature), 64)
            self.assertTrue(body.endswith(b"\n"))
            self.key.public_key().verify(signature, body)
            with self.assertRaises(InvalidSignature):
                self.key.public_key().verify(signature, body.replace(b"\n", b"\r\n"))
            package.extractall(self.root / "installed")
        shims = self.root / "shims"
        shims.mkdir()
        (shims / "laztty.exe").touch()
        verify_installed(archive, self.root / "installed", shims)
        (shims / "laztty-server.exe").touch()
        with self.assertRaisesRegex(RuntimeError, "public Laztty executable shim"):
            verify_installed(archive, self.root / "installed", shims)
        (shims / "laztty-server.exe").unlink()
        (self.root / "installed/laztty-server.exe").write_bytes(b"wrong")
        with self.assertRaisesRegex(RuntimeError, "Scoop install does not match"):
            verify_installed(archive, self.root / "installed", shims)

    def test_archive_verifier_checks_the_bytes_written_after_signing(self):
        self.stage_cef()

        def sign(body):
            # A freshly staged image must still match the signature after ZIP creation.
            with (self.stage / "laztty-server.exe").open("ab") as stream:
                stream.write(b"changed before ZIP")
            return self.key.sign(body)

        with self.assertRaisesRegex(RuntimeError, "manifest does not describe"):
            package_fixture(self.stage, self.dest, Mock(sign=sign))
        self.assertFalse((self.dest / "laztty.json").exists())

    def test_changed_cef_after_signing_is_rejected(self):
        self.stage_cef()

        def sign(body):
            (self.stage / "cef/laztty-cef.exe").write_bytes(b"changed after staging")
            return self.key.sign(body)

        with self.assertRaisesRegex(ValueError, "CEF payload differs"):
            package_fixture(self.stage, self.dest, Mock(sign=sign))
        self.assertFalse((self.dest / "laztty.json").exists())

    def test_same_binary_for_both_roles_cannot_be_signed(self):
        (self.stage / "laztty-server.exe").write_bytes((self.stage / "laztty.exe").read_bytes())
        with self.assertRaisesRegex(ValueError, "different images"):
            package_fixture(self.stage, self.dest, self.key)
        self.assertEqual(list(self.dest.iterdir()), [])

    def test_native_launch_refuses_administrator_before_using_job_api(self):
        shell32 = Mock()
        shell32.IsUserAnAdmin.return_value = True
        with patch.object(ctypes, "windll", Mock(shell32=shell32), create=True), \
                patch.object(ctypes, "WinDLL", create=True) as create, \
                self.assertRaisesRegex(RuntimeError, "non-elevated"):
            check_native_runner()
        create.assert_not_called()

    def test_native_launch_does_not_attempt_breakaway(self):
        kernel = Mock()
        kernel.GetCurrentProcess.return_value = 42

        def is_in_job(process, job, result):
            self.assertEqual((process, job), (42, None))
            result._obj.value = True
            return True

        kernel.IsProcessInJob.side_effect = is_in_job
        with patch.object(ctypes, "windll", Mock(shell32=Mock(IsUserAnAdmin=lambda: False)), create=True), \
                patch.object(ctypes, "WinDLL", Mock(return_value=kernel), create=True), \
                self.assertRaisesRegex(RuntimeError, "outside a Windows Job Object"):
            check_native_runner()
        self.assertEqual(len(kernel.mock_calls), 2)

    def test_native_pair_calls_pin_both_exact_zip_inputs(self):
        a = self.root / "a.zip"
        b = self.root / "b.zip"
        for file in (a, b):
            file.write_bytes(file.name.encode())
        with patch("build_split_fixture_windows.subprocess.run") as launcher:
            run_native(self.root / "old.zip", a, b, "1" * 64)
        first, second, stop = (call.args[0] for call in launcher.call_args_list)
        self.assertEqual(first[first.index("--previous-sha256") + 1], "1" * 64)
        self.assertEqual(first[first.index("--sha256") + 1], second[second.index("--previous-sha256") + 1])
        self.assertNotEqual(second[second.index("--sha256") + 1], first[first.index("--sha256") + 1])
        self.assertEqual(stop, [*second, "--save-and-exit"])
        self.assertNotIn("--save-and-exit", first)


    def test_vm_result_marks_normal_return_passed_and_refuses_overwrite(self):
        report = self.root / "pass.json"
        with native_result(report, "B-restores-A") as result:
            result["stage"] = "cleanup"
        self.assertEqual(json.loads(report.read_text()), {
            "mode": "B-restores-A", "stage": "cleanup", "status": "passed"})
        with self.assertRaises(FileExistsError), native_result(report, "A-restores-A"):
            self.fail("would overwrite an existing report")

    def test_vm_result_keeps_failed_stage_without_turning_it_into_a_pass(self):
        for stage in ["preflight", "list-saved-workspace", "restore-gui", "cleanup"]:
            report = self.root / f"{stage}.json"
            with self.subTest(stage=stage), self.assertRaisesRegex(RuntimeError, "rejected"):
                with native_result(report, "B-restores-A") as result:
                    result["stage"] = stage
                    raise RuntimeError("rejected")
            self.assertEqual(json.loads(report.read_text()), {
                "mode": "B-restores-A", "stage": stage, "status": "failed",
                "error": {"type": "RuntimeError"}})

    def test_vm_failure_identifies_check_without_exporting_private_path_or_command(self):
        report = self.root / "missing.json"
        with self.assertRaises(FileNotFoundError), native_result(report, "B-restores-A"):
            verified_archive(self.root / "private-path", "0" * 64)
        error = json.loads(report.read_text())["error"]
        self.assertRegex(error.pop("check"), r"^windows_rollout_preflight\.py:\d+$")
        self.assertEqual(error, {"type": "FileNotFoundError", "errno": 2})
        self.assertNotIn("private-path", report.read_text())
        report = self.root / "cli.json"
        with self.assertRaises(subprocess.CalledProcessError), native_result(report, "B-restores-A"):
            raise subprocess.CalledProcessError(7, ["private-argument"], stderr="sensitive-output")
        self.assertEqual(json.loads(report.read_text())["error"], {"type": "CalledProcessError", "exit_code": 7})
        self.assertNotIn("private-argument", report.read_text())
        self.assertNotIn("sensitive-output", report.read_text())

    def test_vm_failure_exports_only_known_assertion_text(self):
        for i, reason in enumerate(["workspace did not return on the running B server", "private-path"]):
            report = self.root / f"assertion-{i}.json"
            with self.assertRaises(AssertionError), native_result(report, "B-restores-A"):
                raise AssertionError(reason)
            error = json.loads(report.read_text())["error"]
            self.assertEqual(error.get("reason"), None if i else reason)
            self.assertNotIn("private-path", report.read_text())

    def test_cargo_image_rejects_a_foreign_target_in_the_cargo_environment(self):
        with self.assertRaises(ValueError):
            cargo_image("laztty", "client", "8.1", {"CARGO_BUILD_TARGET": "aarch64-pc-windows-msvc"})

    def test_debug_build_has_isolated_roles_and_link_versions(self):
        client = cargo_argv("laztty", "client", "8.1")
        server = cargo_argv("laztty-server", "server-bin", "8.2")
        for command, feature in ((client, "client"), (server, "server-bin")):
            self.assertEqual(command[:4], ["cargo", "rustc", "--profile", "fixture"])
            self.assertIn("--no-default-features", command)
            self.assertNotIn("--release", command)
            self.assertNotIn("--target", command)
            self.assertEqual(command[command.index("--features") + 1], feature)
        self.assertNotEqual(client[-1], server[-1])


if __name__ == "__main__":
    unittest.main()
