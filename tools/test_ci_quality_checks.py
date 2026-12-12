"""Check CI routing and ensure a skipped required job fails the gate."""

import unittest

from ci_quality_checks import desktop_required, failed_jobs, required_jobs


class QualityPlanTest(unittest.TestCase):
    def test_desktop_runs_for_windows_behavior_packaging_and_fixture_changes(self):
        for path in (
            "crates/laztty/src/host/keyboard.rs", "crates/session/src/mux.rs",
            "crates/terminal-core/src/lib.rs", "crates/terminal-render/src/lib.rs",
            "crates/window-geometry/src/grid.rs",
            "crates/surface-ipc/src/lib.rs", "vendor/ghostty/build.zig", "Cargo.lock",
            "tools/build_windows.py", "tools/package_windows.py",
            "tools/distribution_desktop/pane_input.py", "tests/fixtures/distribution-desktop/scroll.html",
            ".github/actions/windows-build/action.yml", ".github/workflows/windows.yml",
        ):
            for event in ("pull_request", "merge_group"):
                with self.subTest(path=path, event=event):
                    self.assertTrue(desktop_required(event, [path]))

    def test_desktop_skips_docs_and_non_distribution_changes(self):
        for path in ("README.md", "guide/zensical.toml", "crates/laztty/README.md",
                     "crates/composition-probe/src/main.rs", "docs/quality.md"):
            with self.subTest(path=path):
                self.assertFalse(desktop_required("pull_request", [path]))
        self.assertFalse(desktop_required("pull_request", []))

    def test_desktop_requires_a_run_if_the_pr_diff_is_unknown(self):
        self.assertTrue(desktop_required("pull_request", None))
        self.assertTrue(desktop_required("merge_group", None))
        self.assertFalse(desktop_required("push", None))
        self.assertFalse(desktop_required("workflow_dispatch", None))

    def test_guide_and_guide_build_changes_require_documentation_on_pull_requests(self):
        for path in ("guide/zensical.toml", ".github/actions/build-guide/action.yml", ".github/workflows/pages.yml"):
            for event in ("pull_request", "merge_group"):
                expected = ["mutation", "geometry", "documentation"]
                if path.startswith(".github/"):
                    expected = ["mutation", "geometry", "actions", "documentation"]
                with self.subTest(path=path, event=event):
                    self.assertEqual(
                        required_jobs("all", event, [path]),
                        expected,
                    )

    def test_host_changes_run_windows_coverage_and_core_changes_run_both(self):
        # Windows workspace coverage runs after merge, so these use dev pushes.
        self.assertEqual(
            required_jobs("all", "push", ["crates/laztty/src/host.rs"]),
            ["mutation", "geometry", "host-coverage", "shear"],
        )
        for path in (
            "tools/build_windows.py",
            "tools/check_session_protocol_windows.py",
            "tools/webview_test_artifacts.py",
        ):
            with self.subTest(path=path):
                self.assertEqual(
                    required_jobs("all", "push", [path]),
                    ["mutation", "geometry", "host-coverage"],
                )
        for path in (
            "crates/terminal-core/src/lib.rs",
            "crates/ghostty/src/native.rs",
            "crates/window-geometry/src/grid.rs",
        ):
            with self.subTest(path=path):
                expected = ["mutation", "geometry", "coverage", "host-coverage", "shear"]
                if not path.startswith("crates/window-geometry/"):
                    expected.append("miri")
                self.assertEqual(required_jobs("all", "push", [path]), expected)

    def test_pull_requests_leave_windows_coverage_to_the_merge(self):
        for path in ("crates/laztty/src/host.rs", "tools/build_windows.py", "Cargo.lock"):
            for event in ("pull_request", "merge_group"):
                with self.subTest(path=path, event=event):
                    self.assertNotIn("host-coverage", required_jobs("all", event, [path]))
        self.assertIn("coverage", required_jobs("all", "pull_request", ["crates/terminal-core/src/lib.rs"]))
        self.assertIn("host-coverage", required_jobs("all", "schedule", None))
        self.assertIn("host-coverage", required_jobs("all", "push", None))

    def test_native_ghostty_build_changes_run_linux_and_windows_coverage(self):
        self.assertEqual(
            required_jobs("all", "pull_request", [".github/actions/ghostty-vt/action.yml"]),
            ["mutation", "geometry", "coverage", "actions"],
        )
        self.assertEqual(
            required_jobs("all", "push", [".github/actions/ghostty-vt/action.yml"]),
            ["mutation", "geometry", "coverage", "host-coverage", "actions", "timings"],
        )
        self.assertEqual(
            required_jobs("reused", "push", [".github/actions/ghostty-vt/action.yml"]),
            ["coverage", "host-coverage", "timings"],
        )

    def test_unknown_diff_runs_all_applicable_checks(self):
        self.assertEqual(
            required_jobs("all", "pull_request", None),
            ["mutation", "geometry", "coverage", "dependencies", "shear", "miri", "actions", "documentation"],
        )

    def test_shear_runs_for_rust_sources_and_cargo_manifests_without_forcing_cargo_deny(self):
        self.assertEqual(
            required_jobs("all", "pull_request", ["crates/composition-probe/src/main.rs"]),
            ["mutation", "geometry", "shear"],
        )
        self.assertIn("shear", required_jobs("all", "pull_request", ["crates/ghostty/build.rs"]))
        self.assertIn("shear", required_jobs("all", "pull_request", ["crates/session/tests/integration.rs"]))
        for path in ("Cargo.lock", "crates/terminal-render/Cargo.toml"):
            with self.subTest(path=path):
                jobs = required_jobs("all", "pull_request", [path])
                self.assertIn("dependencies", jobs)
                self.assertIn("shear", jobs)
        self.assertEqual(
            required_jobs("all", "pull_request", ["deny.toml"]),
            ["mutation", "geometry", "dependencies"],
        )
        for path in ("crates/laztty/README.md", "vendor/orzma-vt-host-0.6.1/src/lib.rs"):
            with self.subTest(path=path):
                self.assertNotIn("shear", required_jobs("all", "pull_request", [path]))
        self.assertEqual(required_jobs("shear", "workflow_dispatch", None), ["shear"])

    def test_workflow_and_action_changes_run_actions_lint(self):
        for path in (
            ".github/workflows/auto-merge-dev.yml",
            ".github/workflows/scoop-autoupdate.yml",
            ".github/zizmor.yml",
        ):
            with self.subTest(path=path):
                self.assertEqual(
                    required_jobs("all", "pull_request", [path]),
                    ["mutation", "geometry", "actions"],
                )
        self.assertEqual(required_jobs("actions", "workflow_dispatch", None), ["actions"])

    def test_documentation_only_prose_and_pages_publication_use_their_existing_paths(self):
        self.assertEqual(required_jobs("all", "pull_request", ["README.md"]), ["mutation", "geometry"])
        self.assertEqual(required_jobs("all", "push", ["guide/docs/index.md"]), ["mutation", "geometry"])

    def test_manual_selection_and_verified_push_reuse(self):
        self.assertEqual(required_jobs("host-coverage", "workflow_dispatch", None), ["host-coverage"])
        # Pull requests skip Windows coverage, so a merge that reuses their results still runs it.
        self.assertEqual(required_jobs("reused", "push", ["crates/laztty/src/lib.rs"]), ["host-coverage"])
        self.assertEqual(required_jobs("reused", "push", ["docs/quality.md"]), [])
        self.assertEqual(
            required_jobs("reused", "push", ["Cargo.lock"]),
            ["coverage", "host-coverage"],
        )
        self.assertEqual(
            required_jobs("reused", "push", ["crates/terminal-core/Cargo.toml"]),
            ["coverage", "host-coverage"],
        )
        self.assertEqual(
            required_jobs("reused", "push", [".cargo/config.toml"]),
            ["coverage", "host-coverage"],
        )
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
