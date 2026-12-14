"""Check discovery and acceptance of the cargo-mutants samples."""

import io
import json
import subprocess
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from check_quality_mutants import SCOPES, list_mutants, main


class MutationDiscovery(unittest.TestCase):
    def test_program_resume_requires_all_four_sentinels_with_one_baseline(self):
        selected = [{"file": source, "function": {"function_name": name}}
                    for _, source, names, _ in SCOPES["program-resume"] for name in names]
        with (TemporaryDirectory() as directory,
              patch("check_quality_mutants.ROOT", Path(directory)),
              patch("sys.argv", ["mutants", "program-resume", "--mode", "sample", "--in-place"]),
              patch("check_quality_mutants.require_tests"),
              patch("check_quality_mutants.list_mutants", return_value=selected) as discover,
              patch("check_quality_mutants.run_mutants", return_value={"caught": 4}) as run):
            main()
            run.assert_called_once()
            command, _, _, planned, _, filters = run.call_args.args
            self.assertEqual(planned, 4)
            self.assertEqual(len(filters), 2)
            self.assertNotIn("--baseline", command)
            for flag, field in (("--file", 1), ("--re", 3)):
                values = [value for arg, value in zip(command, command[1:]) if arg == flag]
                self.assertCountEqual(values, [scope[field] for scope in SCOPES["program-resume"]])

            run.return_value = {"caught": 3, "unviable": 1}
            with self.assertRaisesRegex(SystemExit, "3 of 4"):
                main()
            # A duplicate must not mask a missing sentinel even if the count matches.
            discover.return_value = [*selected[:-1], selected[0]]
            with self.assertRaisesRegex(SystemExit, "Unexpected program-resume"):
                main()

    def test_empty_test_only_diff_does_not_hide_broken_discovery(self):
        diff = ["cargo", "mutants", "--in-diff", "changed.diff"]
        result = subprocess.CompletedProcess(diff, 0, "", " INFO No mutants to filter\n")
        with patch("check_quality_mutants.subprocess.run", return_value=result), redirect_stderr(io.StringIO()):
            self.assertEqual(list_mutants(diff), [])
            result.returncode = 1
            with self.assertRaises(subprocess.CalledProcessError):
                list_mutants(diff)
            result.returncode = 0
            for command in (diff[:2], [*diff, "--shard", "0/2"]):
                with self.assertRaises(json.JSONDecodeError):
                    list_mutants(command)
            result.stderr = ""
            with self.assertRaises(json.JSONDecodeError):
                list_mutants(diff)
            result.stdout = '[{"file": "source.rs"}]'
            self.assertEqual(list_mutants(diff), [{"file": "source.rs"}])
