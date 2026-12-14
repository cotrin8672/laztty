"""Check the desktop matrix against the unsharded standard-user suite."""

from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import unittest
from unittest.mock import patch

from check_session_e2e import SHARDS, collect_reports, run_suite


class DesktopShardsTest(unittest.TestCase):
    def run_shards(self, shards, cases, missing=None):
        calls = []

        def record(command, **kwargs):
            self.assertTrue(kwargs["check"])
            tool = command[1]
            if "--case" not in command:
                mode = None
                if tool == "tools/check_shared_webview_windows.py":
                    self.assertNotIn("--view", command)
                    self.assertEqual(command[command.index("--binary") + 1], Path("laztty.exe"))
                    mode, = (flag for flag in ("--blur", "--split-blur") if flag in command)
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
                run_suite(Path("laztty.exe"), Path(tmp) / (shard or "all"), {}, StringIO(), cases, shard)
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
