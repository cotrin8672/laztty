"""Check the desktop matrix against the unsharded standard-user suite."""

from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from check_session_e2e import SHARDS, run_suite


class DesktopShardsTest(unittest.TestCase):
    def run_shards(self, shards, cases, missing=None):
        calls = []

        def record(command, **kwargs):
            self.assertTrue(kwargs["check"])
            tool = command[1]
            if "--case" not in command:
                calls.append((tool, command[-1] if "--view" in command else None))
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
