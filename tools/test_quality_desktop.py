"""Check the desktop matrix against the unsharded standard-user suite."""

from io import BytesIO, StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import unittest
from unittest.mock import Mock, patch
from urllib.error import HTTPError

from check_session_e2e import SHARDS, collect_reports, run_suite
from check_windows_native import download_asset
from distribution_desktop import link_trace, recovery


class SshPaletteTraceTest(unittest.TestCase):
    def test_only_reload_and_snapshot_colors_are_recorded(self):
        bg = {"r": 57, "g": 88, "b": 121}
        settings = {"style": {"background": bg}, "palette_changed": True, "default_command": ["ignored"]}
        msg = {"Command": {"layout": None, "command": {"Reload": settings}}}
        self.assertEqual(link_trace.reload_evidence(msg), {"background": [57, 88, 121], "changed": True})
        pane = {"id": 7, "frame": {"default_bg": bg, "cells": b"not evidence"}}
        self.assertEqual(link_trace.pane_backgrounds({"Snapshot": {"panes": [pane]}}), {7: [57, 88, 121]})
        self.assertIsNone(link_trace.reload_evidence({"Command": {"command": "UseShell"}}))
        self.assertIsNone(link_trace.reload_evidence({"Command": {"command": {"Reload": {}}}}))
        self.assertIsNone(link_trace.reload_evidence("StartWindow"))
        self.assertEqual(link_trace.pane_backgrounds({"Snapshot": {"panes": [None]}}), {})
        self.assertIsNone(link_trace.pane_backgrounds("Unchanged"))


class RecoveryReadinessTest(unittest.TestCase):
    APP = (240, 32, 240)
    CMD = (32, 240, 64)

    def frame(self, left=None, right=None):
        frame = Mock(size=(200, 100))

        def crop(box):
            self.assertIn(box, [(0, 0, 100, 50), (100, 0, 200, 50)])
            half = Mock(width=100, height=50)
            color = right if box[0] else left
            half.getcolors.return_value = [(100, color)] if color else []
            return half

        frame.crop.side_effect = crop
        return frame

    def test_mixed_first_paint_and_cmd_are_not_interchangeable(self):
        client = Mock()
        client.image.side_effect = [self.frame(self.CMD), self.frame(self.APP)]
        with patch.object(recovery.time, "sleep"):
            recovery.wait_first_paint(Mock(), client)
        self.assertEqual(client.image.call_count, 2)
        self.assertFalse(recovery._visible(self.frame(self.APP, self.CMD)))
        self.assertTrue(recovery._visible(self.frame(self.APP, self.CMD), right=True))

    def test_recovered_shell_waits_before_input_and_checks_its_actual_directory(self):
        client = Mock(hwnd=42)
        cwd = Path("workspace/復旧 work")
        client.image.side_effect = [self.frame(), self.frame(self.APP), self.frame(self.CMD)]
        with patch.object(recovery.time, "sleep"), patch.object(recovery, "command") as send, \
                patch.object(recovery, "wait_file", return_value="7") as read:
            send.side_effect = lambda *_: self.assertEqual(client.image.call_count, 3)
            self.assertEqual(recovery.ready_pane(Mock(), client, "restored", cwd=cwd), 7)
        send.assert_called_once_with(42, ">restored.txt echo %LAZTTY_PANE_ID%")
        read.assert_called_once_with(cwd / "restored.txt")


class DesktopShardsTest(unittest.TestCase):
    def run_shards(self, shards, cases, missing=None):
        calls = []

        def record(command, **kwargs):
            self.assertTrue(kwargs["check"])
            tool = command[1]
            if "--case" not in command:
                mode = None
                if tool == "tools/check_orzma_apc_windows.py":
                    self.assertEqual(command[2], Path("laztty.exe"))
                    self.assertNotIn("--hosted", command)
                    self.assertIn("--unicode", command)
                    self.assertEqual(command[command.index("--bridge-fixture") + 1], Path("probe.exe"))
                calls.append((tool, mode))
                return
            for index, option in enumerate(command):
                if option == "--case":
                    case = command[index + 1]
                    calls.append((tool, case))
                    if case != missing:
                        directory = command[command.index("--out") + 1] / case
                        directory.mkdir(parents=True)
                        (directory / "result.json").touch()

        with TemporaryDirectory() as tmp, patch("check_session_e2e.subprocess.run", record):
            for shard in shards:
                run_suite(Path("laztty.exe"), Path(tmp) / (shard or "all"), {}, StringIO(), cases, shard,
                          bridge_fixture=Path("probe.exe"))
        return calls

    def test_shards_cover_full_suite_once_even_with_an_uneven_case_count(self):
        cases = tuple(f"case-{i}" for i in range(13))
        self.assertCountEqual(self.run_shards(SHARDS, cases), self.run_shards([None], cases))

    def test_successful_process_missing_a_result_fails(self):
        with self.assertRaisesRegex(RuntimeError, "missing"):
            self.run_shards(SHARDS, ("a", "missing", "b"), missing="missing")

    def test_duplicate_program_case_fails_even_across_runners(self):
        with self.assertRaisesRegex(ValueError, "unique"):
            self.run_shards(SHARDS, ("a", "b", "a"))

    def test_collect_requires_every_log_the_matrix_and_both_elevated_results(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            logs = root / "standard-user"
            logs.mkdir()
            for shard in SHARDS:
                (logs / f"{shard}.log").write_bytes(shard.encode() + b"\n")
            (root / "result.json").write_text(json.dumps({"passed": True}))
            for mode in ("ask", "off"):
                folder = root / "program-resume" / mode
                folder.mkdir(parents=True)
                (folder / "result.json").write_text(json.dumps({"managed_server": True}))
            collect_reports(root, "success")
            self.assertEqual((logs / "run.log").read_text().splitlines(), list(SHARDS))
            for result in ("failure", "cancelled", "skipped", ""):
                with self.assertRaises(RuntimeError):
                    collect_reports(root, result)
            motion = root / "result.json"
            motion.write_text('{"passed": false}')
            with self.assertRaisesRegex(RuntimeError, "motion"):
                collect_reports(root, "success")
            motion.write_text('{"passed": true}')
            for bad in ({"managed_server": False}, {"managed_server": True, "error": "failure"}):
                (folder / "result.json").write_text(json.dumps(bad))
                with self.assertRaisesRegex(RuntimeError, "elevated"):
                    collect_reports(root, "success")
            (folder / "result.json").unlink()
            with self.assertRaises(FileNotFoundError):
                collect_reports(root, "success")
            (folder / "result.json").write_text('{"managed_server": true}')
            (logs / "resume-2.log").write_bytes(b"")
            with self.assertRaisesRegex(RuntimeError, "resume-2"):
                collect_reports(root, "success")

    def test_rerun_workflow_artifact_uploads_overwrite_stale_attempts(self):
        root = Path(__file__).resolve().parent.parent / ".github" / "workflows"
        for name in ("windows.yml", "quality.yml"):
            text = (root / name).read_text(encoding="utf-8")
            blocks = text.split("uses: actions/upload-artifact@")[1:]
            self.assertTrue(blocks, f"expected upload-artifact steps in {name}")
            for index, block in enumerate(blocks, 1):
                section = block.split("\n      - ", 1)[0].split("\n\n  ", 1)[0]
                with self.subTest(workflow=name, upload=index):
                    self.assertIn("overwrite: true", section)


def http_error(status):
    return HTTPError("https://github.com/asset", status, "error", {}, None)


class ExternalDownloadTest(unittest.TestCase):
    def test_retries_transient_download_failures(self):
        with patch("check_windows_native.urlopen",
                   side_effect=[http_error(504), BytesIO(b"asset")]) as urlopen, \
                patch("check_windows_native.time.sleep") as sleep:
            self.assertEqual(download_asset("asset"), b"asset")
        self.assertEqual(urlopen.call_count, 2)
        sleep.assert_called_once_with(5)

    def test_does_not_retry_non_transient_http_errors(self):
        with patch("check_windows_native.urlopen", side_effect=http_error(404)) as urlopen, \
                patch("check_windows_native.time.sleep") as sleep:
            with self.assertRaises(HTTPError):
                download_asset("asset")
        self.assertEqual(urlopen.call_count, 1)
        sleep.assert_not_called()
