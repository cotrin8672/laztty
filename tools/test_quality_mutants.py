"""Check discovery and acceptance of the cargo-mutants samples."""

import io
import json
import subprocess
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from check_quality_mutants import (
    SCOPES, list_mutants, main, orzma_mode, require_orzma_mutants, run_mutants,
    verify_nextest_outcomes, windows_diff,
)


class MutationDiscovery(unittest.TestCase):
    def test_orzma_production_changes_cover_both_scopes_without_widening_mixed_prs(self):
        for path in ("orzma_v2/wire.rs", "ghostty/orzma.rs"):
            target = "crates/terminal-core/src/" + path
            self.assertEqual(orzma_mode([target]), "diff")
            self.assertEqual(orzma_mode([target, "crates/terminal-core/src/ghostty/tests.rs"]), "diff")
            self.assertEqual(orzma_mode([target, "tools/orzma_mutant_equivalents.json"]), "full")

    def test_stacked_orzma_tests_and_gate_changes_run_the_whole_scope(self):
        prefix = "crates/terminal-core/src/orzma_v2/"
        for path in ("tools/orzma_mutant_equivalents.json", prefix + "transfer/tests.rs",
                     prefix + "tests/model.rs", prefix + "test_support/fuzz.rs",
                     "crates/terminal-core/src/ghostty/tests.rs"):
            self.assertEqual(orzma_mode([path]), "full", path)
        self.assertEqual(orzma_mode(["docs/quality.md"]), "none")

    def test_program_resume_requires_all_four_sentinels_with_one_baseline(self):
        selected = [{"file": source, "function": {"function_name": name}}
                    for _, source, names, _ in SCOPES["program-resume"] for name in names]
        with (TemporaryDirectory() as directory,
              patch("check_quality_mutants.ROOT", Path(directory)),
              patch("sys.argv", ["mutants", "program-resume", "--mode", "sample", "--in-place"]),
              patch("check_quality_mutants.require_tests", return_value=["resume", "candidate"]),
              patch("check_quality_mutants.list_mutants", return_value=selected) as discover,
              patch("check_quality_mutants.run_mutants", return_value={"caught": 4}) as run):
            main()
            run.assert_called_once()
            command, _, _, planned, _, filters = run.call_args.args
            self.assertEqual(planned, 4)
            self.assertEqual(len(filters), 2)
            self.assertEqual(run.call_args.kwargs["nextest_tests"], ["resume", "candidate"])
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


class OrzmaChangedLineGate(unittest.TestCase):
    def test_only_an_exact_source_operation_can_be_allowed_to_survive(self):
        path = "crates/terminal-core/src/orzma_v2/placeholder.rs"
        line = "    row >= 297 || col >= 297"
        with TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / path
            source.parent.mkdir(parents=True)
            source.write_text(line + "\n")
            candidate = {
                "file": path, "name": "unexpected comparison",
                "function": {"function_name": "Marker::decode"},
                "span": {"start": {"line": 1, "column": 9}, "end": {"line": 1, "column": 11}},
                "replacement": ">",
            }
            data = {"missed": 1, "timeout": 0, "outcomes": [
                {"summary": "MissedMutant", "scenario": {"Mutant": candidate}},
            ]}
            allowed = [dict(path=path, function="Marker::decode", source=line.strip(),
                            offset=4, replacement=">", because="illustrative test entry")]
            require_orzma_mutants(data, root, allowed)
            with self.assertRaisesRegex(SystemExit, "Non-equivalent"):
                require_orzma_mutants(data, root, [])
            with self.assertRaisesRegex(SystemExit, "undocumented"):
                require_orzma_mutants(data, root, [{**allowed[0], "because": ""}])
            candidate["span"]["start"]["column"] = 23
            with self.assertRaisesRegex(SystemExit, "Non-equivalent"):
                require_orzma_mutants(data, root, allowed)
            candidate["span"]["start"]["column"] = 9
            source.write_text(line.replace("row", "new_row") + "\n")
            with self.assertRaisesRegex(SystemExit, "Non-equivalent"):
                require_orzma_mutants(data, root, allowed)

    def test_incomplete_mutation_run_fails_even_when_there_are_no_survivors(self):
        with self.assertRaisesRegex(SystemExit, "Incomplete"):
            require_orzma_mutants({"missed": 1, "timeout": 0, "outcomes": []}, Path("."), [])
        with self.assertRaisesRegex(SystemExit, "did not finish"):
            require_orzma_mutants({"missed": 0, "timeout": 1, "outcomes": []}, Path("."), [])


class NextestProof(unittest.TestCase):
    EXPECTED = ("recovery::accepted", "candidates::verified")
    TEST = "recovery::accepted"
    BINARY = "laztty"

    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.report = self.root / "mutants.out"
        self.report.mkdir()
        self.passed = self.report / "baseline.log"
        self.mutant = self.report / "mutant.log"
        self.passed.write_text(self.verdict("PASS", self.TEST) +
                               self.verdict("PASS", "candidates::verified"), encoding="utf-8")
        self.mutant.write_text(self.verdict("FAIL", self.TEST) +
                               f"    test {self.TEST} ... FAILED\n" +
                               "  Cancelling due to test failure: immediately terminating 1 test still running\n",
                               encoding="utf-8")
        self.outcomes = {
            "caught": 1,
            "outcomes": [
                self.scenario("Baseline", self.passed, "Success", "Success"),
                self.scenario({"Mutant": {"name": "return empty recovery candidates"}},
                              self.mutant, "CaughtMutant", {"Failure": 100}),
            ],
        }

    def verdict(self, state, case, binary=None):
        return f"      {state} [   0.012s] ( 1/23) {binary or self.BINARY} {case}\n"

    def scenario(self, scenario, path, summary, status):
        return dict(scenario=scenario, log_path=path.name, summary=summary, phase_results=[
            dict(phase="Build", process_status="Success"),
            dict(phase="Test", process_status=status, argv=["cargo", "nextest", "run"]),
        ])

    def verify(self):
        verify_nextest_outcomes(self.report, self.outcomes, self.EXPECTED)

    def test_baseline_is_complete_and_real_failure_is_recorded(self):
        self.verify()
        self.assertEqual(json.loads((self.report / "nextest-proof.json").read_text()), {
            "baseline_passed": sorted(self.EXPECTED),
            "caught": [{"mutation": "return empty recovery candidates",
                        "process_status": {"Failure": 100}, "failures": [self.TEST]}],
        })

    def test_failed_baseline_inventory_is_not_optional(self):
        for invalid in [self.verdict("PASS", self.TEST),  # only one returned
                        self.verdict("PASS", self.TEST) * 2,  # duplicate results
                        self.verdict("PASS", self.TEST) + self.verdict("FAIL", "candidates::verified")]:
            with self.subTest(invalid=invalid):
                self.passed.write_text(invalid, encoding="utf-8")
                with self.assertRaisesRegex(SystemExit, "complete test inventory"):
                    self.verify()

    def test_worker_crash_or_io_failure_cannot_count_as_caught(self):
        for verdict in ("SIGABRT", "ABORT", "EXECFAIL", "TIMEOUT", "SIGTERM", "FAIL"):
            with self.subTest(verdict=verdict):
                # Even a generic FAIL needs the selected libtest's explicit verdict.
                self.mutant.write_text(self.verdict(verdict, self.TEST), encoding="utf-8")
                with self.assertRaisesRegex(SystemExit, "without a confirmed test failure"):
                    self.verify()

    def test_unselected_test_or_binary_cannot_count_as_caught(self):
        for case, binary in [("unrelated::sample", self.BINARY), (self.TEST, "laztty::bin/laztty"), (self.TEST, "another::bin/another")]:
            self.mutant.write_text(self.verdict("FAIL", case, binary) +
                                   f"    test {case} ... FAILED\n", encoding="utf-8")
            with self.assertRaisesRegex(SystemExit, "without a confirmed test failure"):
                self.verify()

    def test_ambiguous_exit_status_rejected_even_with_failure_text(self):
        for status in ({"Failure": 4}, {"Failure": 101}, {"Failure": 102}, "Timeout"):
            self.outcomes["outcomes"][1]["phase_results"][1]["process_status"] = status
            with self.assertRaisesRegex(SystemExit, "unexpected nextest process outcome"):
                self.verify()

    def test_mutation_timeout_keeps_error_exit_and_adaptive_command(self):
        (self.report / "outcomes.json").touch()
        with (patch("check_quality_mutants.subprocess.run", return_value=subprocess.CompletedProcess([], 3)) as run,
              patch("check_quality_mutants.describe_outcome") as describe):
            with self.assertRaises(SystemExit) as failed:
                run_mutants(["cargo", "mutants"], self.root, "resume", 4, True,
                            ("recovery::", "candidates::"), target="--lib",
                            nextest_tests=self.EXPECTED)
            self.assertEqual(failed.exception.code, 3)
            command = run.call_args.args[0]
            self.assertIn("--cargo-arg=--lib", command)
            self.assertNotIn("--timeout", command)
            self.assertIn("--max-fail=1:immediate", " ".join(command))
            self.assertEqual(command[-3:], ["--", "recovery::", "candidates::"])
            self.assertIsNone(describe.call_args.kwargs["nextest_tests"])


class WindowsMutations(unittest.TestCase):
    PREFIX = "crates/laztty/src/"
    PATHS = (
        PREFIX + "persistence/retention.rs",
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
            self.assertEqual(run.call_args.kwargs["target"], "--lib")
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
            self.assertEqual(filters, (
                "persistence::disk::", "persistence::model::", "persistence::owner::",
                "persistence::tests::", "persistence::writer::", "session_server::tests::saved_workspace::",
                "session_frame::",
            ))
            self.assertEqual(run.call_args.kwargs["target"], "--lib")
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
