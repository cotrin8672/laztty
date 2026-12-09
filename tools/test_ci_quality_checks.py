"""Check CI routing and ensure a skipped required job fails the gate."""

import unittest

from ci_quality_checks import failed_jobs, required_jobs


class QualityPlanTest(unittest.TestCase):
    def test_guide_and_guide_build_changes_require_documentation_on_pull_requests(self):
        for path in ("guide/zensical.toml", ".github/actions/build-guide/action.yml", ".github/workflows/pages.yml"):
            for event in ("pull_request", "merge_group"):
                with self.subTest(path=path, event=event):
                    self.assertEqual(
                        required_jobs("all", event, [path]),
                        ["mutation", "geometry", "documentation"],
                    )

    def test_host_changes_run_windows_coverage_and_core_changes_run_both(self):
        self.assertEqual(
            required_jobs("all", "pull_request", ["crates/laztty/src/host.rs"]),
            ["mutation", "geometry", "host-coverage"],
        )
        for path in ("crates/terminal-core/src/lib.rs", "crates/ghostty/src/native.rs"):
            with self.subTest(path=path):
                self.assertEqual(
                    required_jobs("all", "pull_request", [path]),
                    ["mutation", "geometry", "coverage", "host-coverage", "miri"],
                )

    def test_native_ghostty_build_changes_run_linux_and_windows_coverage(self):
        self.assertEqual(
            required_jobs("all", "pull_request", [".github/actions/ghostty-vt/action.yml"]),
            ["mutation", "geometry", "coverage", "host-coverage"],
        )
        self.assertEqual(
            required_jobs("reused", "push", [".github/actions/ghostty-vt/action.yml"]),
            ["timings"],
        )

    def test_unknown_diff_runs_all_applicable_checks(self):
        self.assertEqual(
            required_jobs("all", "pull_request", None),
            ["mutation", "geometry", "coverage", "host-coverage", "dependencies", "miri", "documentation"],
        )

    def test_documentation_only_prose_and_pages_publication_use_their_existing_paths(self):
        self.assertEqual(required_jobs("all", "pull_request", ["README.md"]), ["mutation", "geometry"])
        self.assertEqual(required_jobs("all", "push", ["guide/docs/index.md"]), ["mutation", "geometry"])

    def test_manual_selection_and_verified_push_reuse(self):
        self.assertEqual(required_jobs("host-coverage", "workflow_dispatch", None), ["host-coverage"])
        self.assertEqual(required_jobs("reused", "push", ["crates/laztty/src/lib.rs"]), [])
        self.assertEqual(required_jobs("reused", "push", ["tools/ci_quality_checks.py"]), ["timings"])

    def test_only_required_jobs_must_succeed(self):
        results = {
            "source": {"result": "success"},
            "documentation": {"result": "success"},
            "coverage": {"result": "skipped"},
        }
        self.assertEqual(failed_jobs(["documentation"], results), {})
        self.assertEqual(failed_jobs(["documentation", "coverage"], results), {"coverage": "skipped"})

    def test_missing_failed_or_cancelled_documentation_blocks_the_gate(self):
        results = {"source": {"result": "success"}}
        self.assertEqual(failed_jobs(["documentation"], results), {"documentation": "missing"})
        for result in ("failure", "cancelled"):
            with self.subTest(result=result):
                results["documentation"] = {"result": result}
                self.assertEqual(failed_jobs(["documentation"], results), {"documentation": result})

    def test_failed_source_blocks_even_without_planned_jobs(self):
        self.assertEqual(failed_jobs([], {"source": {"result": "failure"}}), {"source": "failure"})


if __name__ == "__main__":
    unittest.main()
