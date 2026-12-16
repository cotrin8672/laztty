"""Check discovery and acceptance of the cargo-mutants samples."""

import io
import json
import subprocess
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from check_quality_mutants import SCOPES, list_mutants, main, windows_diff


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


class WindowsMutations(unittest.TestCase):
    PREFIX = "crates/laztty/src/"
    PATHS = (
        PREFIX + "session_server/persistence/retention.rs",
        PREFIX + "session_wire/codec.rs",
        PREFIX + "session_frame.rs",
    )

    def test_retention_requires_both_sentinels_and_their_intended_tests(self):
        _, file, names, _ = SCOPES["retention"][0]
        selected = [{"file": file, "function": {"function_name": name}} for name in names]
        with (TemporaryDirectory() as directory,
              patch("check_quality_mutants.ROOT", Path(directory)),
              patch("sys.argv", ["mutants", "retention", "--mode", "sample"]),
              patch("check_quality_mutants.require_tests") as require,
              patch("check_quality_mutants.list_mutants", return_value=selected) as discover,
              patch("check_quality_mutants.run_mutants", return_value={"caught": 2}) as run):
            main()
            require.assert_called_once()
            tests = require.call_args.args[1]
            self.assertEqual([test.split("::")[-1] for test in tests], [
                "keeps_latest_ten_across_builds_and_reclaims_old_files_only_after_grace",
                "removal_rejects_a_new_observation_of_the_same_generation",
            ])
            run.assert_called_once()
            self.assertEqual(run.call_args.kwargs["target"], "--bin=laztty")
            self.assertEqual(run.call_args.args[3], 2)
            self.assertEqual(run.call_args.args[5], tests)
            discover.return_value = [selected[0], selected[0]]
            with self.assertRaisesRegex(SystemExit, "Unexpected retention candidates"):
                main()
            discover.return_value = selected
            run.return_value = {"caught": 1, "unviable": 1}
            with self.assertRaisesRegex(SystemExit, "1 of 2 required"):
                main()

    def make_diff(self, root):
        def git(*args):
            subprocess.run(
                ["git", "-c", "user.name=Mutation Test", "-c", "user.email=tests@example.invalid", *args],
                cwd=root, check=True, capture_output=True,
            )
        git("init")
        paths = [root / path for path in (*self.PATHS, self.PREFIX + "session_bridge.rs")]
        for path in paths:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("fn predicate(x: u8) -> bool { x < 3 }\n", encoding="utf-8")
        git("add", ".")
        git("commit", "-m", "base")
        for path in paths:
            path.write_text("fn predicate(x: u8) -> bool { x < 4 }\n", encoding="utf-8")
        git("commit", "-am", "changed")

    def test_windows_diff_separates_discovery_from_bounded_trials(self):
        candidates = [{"file": path} for path in self.PATHS]
        with (TemporaryDirectory() as directory,
              patch("check_quality_mutants.ROOT", Path(directory)),
              patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}),
              patch("check_quality_mutants.require_tests") as require,
              patch("check_quality_mutants.run_mutants", return_value={"caught": 1, "missed": 1}) as run,
              patch("check_quality_mutants.list_mutants", return_value=candidates) as discover):
            root = Path(directory)
            self.make_diff(root)
            target = root / "target" / "quality" / "windows-mutation-exploration"
            results = target / "discovery.json"
            windows_diff("HEAD^1", False, False)
            diff = (target / "changed.diff").read_text(encoding="utf-8")
            for path in self.PATHS:
                self.assertIn(f"diff --git a/{path} b/{path}", diff)
            self.assertNotIn("session_bridge.rs", diff)
            self.assertEqual(json.loads(results.read_text(encoding="utf-8"))["candidates"], candidates)
            self.assertEqual(json.loads(results.read_text(encoding="utf-8"))["selected"], [])
            require.assert_not_called()
            run.assert_not_called()

            sample = [candidates[0], candidates[2]]
            discover.side_effect = [candidates, sample]
            windows_diff("HEAD^1", True, True)
            self.assertEqual(json.loads(results.read_text(encoding="utf-8"))["selected"], sample)
            command, _, _, planned, in_place, filters = run.call_args.args
            self.assertIn("0/2", command)
            self.assertIn("round-robin", command)
            self.assertEqual(planned, 2)
            self.assertTrue(in_place)
            self.assertEqual(filters, ("session_server::persistence::", "session_frame::"))
            self.assertEqual(run.call_args.kwargs["target"], "--bin=laztty")
            require.assert_called_once()

            discover.side_effect = [candidates, candidates]
            with self.assertRaisesRegex(SystemExit, "Unexpected Windows mutation trial selection"):
                windows_diff("HEAD^1", True, True)

    def test_unknown_comparison_is_not_an_empty_discovery(self):
        with (TemporaryDirectory() as directory,
              patch("check_quality_mutants.ROOT", Path(directory)),
              patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}),
              patch("check_quality_mutants.list_mutants") as discover):
            windows_diff("", False, False)
            target = Path(directory) / "target" / "quality" / "windows-mutation-exploration" / "discovery.json"
            self.assertIsNone(json.loads(target.read_text(encoding="utf-8"))["candidates"])
            discover.assert_not_called()
            with self.assertRaisesRegex(SystemExit, "requires a comparison base"):
                windows_diff("", True, True)
