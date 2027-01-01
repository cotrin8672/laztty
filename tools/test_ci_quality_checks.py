"""Check CI routing and ensure a skipped required job fails the gate."""

from pathlib import Path
import unittest

from tool_imports import tool_imports
from ci_quality_checks import desktop_required, failed_jobs, required_jobs


QUALITY_WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/quality.yml"


class QualityPlanTest(unittest.TestCase):
    def test_session_proofs_follow_their_inputs(self):
        for path in ("tools/kani_session.rs", "crates/session-wire/src/frame/cell_delta/rows.rs",
                     "crates/laztty/src/persistence/retention/policy.rs", "crates/laztty/src/host/pointer/rows.rs"):
            self.assertIn("kani", required_jobs("all", "pull_request", [path]), path)

    def test_desktop_runs_for_windows_behavior_packaging_and_fixture_changes(self):
        for path in (
            "crates/laztty/src/host/keyboard.rs", "crates/session/src/mux.rs",
            "crates/terminal-api/src/input.rs", "crates/terminal-core/src/lib.rs", "crates/terminal-display/src/lib.rs",
            "crates/terminal-render/src/lib.rs", "crates/session-wire/src/codec.rs",
            "crates/win-ipc/src/lib.rs", "crates/window-geometry/src/grid.rs",
            "crates/laztty/src/session_server/surface/apc.rs", "vendor/ghostty/build.zig", "Cargo.lock",
            "tools/package_windows.py", "tools/session_wire_probe.py",
            "integrations/neovim/lua/laztty/resume.lua",
            "tools/distribution_desktop/pane_input.py", "tests/fixtures/distribution-desktop/scroll.html",
            ".github/actions/windows-build/action.yml", ".github/workflows/windows.yml",
        ):
            for event in ("pull_request", "merge_group"):
                with self.subTest(path=path, event=event):
                    self.assertTrue(desktop_required(event, [path]))

    def test_desktop_runs_for_its_scripts_and_imports(self):
        # Start at the scripts launched as processes. Function-local imports
        # can belong to unrelated scenarios in the same tool.
        modules, imports = tool_imports(top_level_only=True)
        pending = {
            "check_distribution_desktop", "check_session_e2e", "check_program_resume_windows",
            "check_workspace_recovery_windows", "check_ordinary_launch_windows",
            "check_orzma_apc_windows", "check_neovim_resume_windows", "check_ssh_share_parity_windows",
            "program_resume_mixed",  # imported only in the mixed scenario
        }
        pending.update(m for m in modules if m.startswith("distribution_desktop."))
        seen = set()
        while pending:
            module = pending.pop()
            seen.add(module)
            path = "tools/" + module.replace(".", "/") + ".py"
            for event in ("pull_request", "merge_group"):
                with self.subTest(path=path, event=event):
                    self.assertTrue(desktop_required(event, [path]))
            pending.update((imports[module] & modules) - seen)

    def test_instrumented_windows_probes_and_their_imports_run_host_coverage(self):
        modules, imports = tool_imports()
        pending = {
            "check_session_protocol_windows", "check_coverage_panes",
            "check_orzma_apc_windows", "quality_coverage_trace",
        }
        seen = set()
        while pending:
            module = pending.pop()
            seen.add(module)
            path = "tools/" + module.replace(".", "/") + ".py"
            for event in ("pull_request", "merge_group"):
                with self.subTest(path=path, event=event):
                    self.assertIn("host-coverage", required_jobs("all", event, [path]))
            pending.update((imports[module] & modules) - seen)

    def test_desktop_skips_docs_and_non_distribution_changes(self):
        for path in ("README.md", "guide/zensical.toml", "crates/laztty/README.md",
                     "crates/ghostty/src/native.rs", "docs/quality.md"):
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
                        [*expected, "complexity"],
                    )

    def test_host_changes_run_windows_coverage_and_core_changes_run_both(self):
        self.assertEqual(
            required_jobs("all", "pull_request", ["crates/laztty/src/host.rs"]),
            ["mutation", "geometry", "host-coverage", "shear", "complexity", "changed-coverage"],
        )
        for path in (
            "tools/build_windows.py",
            "tools/check_session_protocol_windows.py",
            "tools/check_changed_coverage.py",
            "tools/check_coverage_panes.py",
            "tools/distribution_desktop/pane_input.py",
            "tools/quality_complexity.py",
            "tools/webview_test_artifacts.py",
        ):
            with self.subTest(path=path):
                self.assertEqual(
                    required_jobs("all", "pull_request", [path]),
                    ["mutation", "geometry", "host-coverage", "complexity", "changed-coverage"],
                )
        for path in (
            "crates/terminal-api/src/input.rs", "crates/terminal-core/src/lib.rs",
            "crates/terminal-display/src/frame.rs",
            "crates/ghostty/src/native.rs",
            "crates/window-geometry/src/grid.rs",
        ):
            with self.subTest(path=path):
                expected = ["mutation", "geometry", "coverage", "host-coverage", "shear"]
                if path.startswith("crates/window-geometry/"):
                    expected.insert(2, "kani")
                if not path.startswith("crates/window-geometry/"):
                    expected.append("miri")
                self.assertEqual(required_jobs("all", "pull_request", [path]),
                                 [*expected, "complexity", "changed-coverage", "extended-mutations"])

    def test_key_sequence_proofs_run_on_implementation_adapter_and_harness_changes(self):
        for path in ("keyboard/replay.rs", "keyboard/replay/sequence.rs", "keyboard/replay/kani_tests.rs",
                     "keyboard/shortcuts.rs", "session_window/keyboard.rs"):
            for event in ("pull_request", "merge_group"):
                self.assertIn("kani", required_jobs("all", event, [f"crates/laztty/src/{path}"]))

    def test_wire_changes_run_portable_and_host_coverage_and_mutation_sampling(self):
        jobs = required_jobs("all", "pull_request", ["crates/session-wire/src/frame/cells.rs"])
        for job in ("coverage", "host-coverage", "changed-coverage", "extended-mutations"):
            self.assertIn(job, jobs)

    def test_native_ghostty_build_changes_run_linux_and_windows_coverage(self):
        self.assertEqual(
            required_jobs("all", "pull_request", [".github/actions/ghostty-vt/action.yml"]),
            ["mutation", "geometry", "coverage", "host-coverage", "actions", "complexity", "changed-coverage",
             "extended-mutations"],
        )
        self.assertEqual(
            required_jobs("reused", "push", [".github/actions/ghostty-vt/action.yml"]),
            ["coverage", "host-coverage", "timings"],
        )

    def test_unknown_diff_runs_all_applicable_checks(self):
        self.assertEqual(
            required_jobs("all", "pull_request", None),
            ["mutation", "geometry", "kani", "coverage", "host-coverage", "dependencies", "shear", "miri", "actions",
             "documentation", "complexity", "changed-coverage", "extended-mutations"],
        )

    def test_shear_runs_for_rust_sources_and_cargo_manifests_without_forcing_cargo_deny(self):
        self.assertEqual(
            required_jobs("all", "pull_request", ["crates/laztty/src/session_server/surface/apc.rs"]),
            ["mutation", "geometry", "host-coverage", "shear", "complexity", "changed-coverage"],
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
            ["mutation", "geometry", "dependencies", "complexity"],
        )
        for path in ("crates/laztty/README.md", "vendor/ghostty/README.md"):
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
                    ["mutation", "geometry", "actions", "complexity"],
                )
        self.assertEqual(required_jobs("actions", "workflow_dispatch", None), ["actions"])

    def test_documentation_only_prose_and_pages_publication_use_their_existing_paths(self):
        self.assertEqual(required_jobs("all", "pull_request", ["README.md"]), ["mutation", "geometry", "complexity"])
        self.assertEqual(required_jobs("all", "push", ["guide/docs/index.md"]), ["mutation", "geometry"])

    def test_manual_selection_and_verified_push_reuse(self):
        self.assertEqual(required_jobs("host-coverage", "workflow_dispatch", None), ["host-coverage"])
        self.assertEqual(required_jobs("reused", "push", ["crates/laztty/src/lib.rs"]), [])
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

    def test_skipping_the_new_gates_blocks_rust_changes(self):
        for event in ("pull_request", "merge_group"):
            jobs = required_jobs("all", event, ["crates/session/src/mux.rs"])
            results = {job: {"result": "success"} for job in ["source", *jobs]}
            for job in ("complexity", "changed-coverage", "extended-mutations"):
                with self.subTest(event=event, job=job):
                    self.assertEqual(failed_jobs(jobs, {**results, job: {"result": "skipped"}}), {job: "skipped"})

    def test_missing_failed_or_cancelled_documentation_blocks_the_gate(self):
        results = {"source": {"result": "success"}}
        self.assertEqual(failed_jobs(["documentation"], results), {"documentation": "missing"})
        for result in ("failure", "cancelled"):
            with self.subTest(result=result):
                results["documentation"] = {"result": result}
                self.assertEqual(failed_jobs(["documentation"], results), {"documentation": result})

    def test_failed_source_blocks_even_without_planned_jobs(self):
        self.assertEqual(failed_jobs([], {"source": {"result": "failure"}}), {"source": "failure"})

    def test_failed_host_coverage_blocks_the_gate_without_running_comparison(self):
        jobs = required_jobs("all", "pull_request", ["crates/laztty/src/host.rs"])
        results = {job: {"result": "success"} for job in ["source", *jobs]}
        results["host-coverage"] = {"result": "failure"}
        results["changed-coverage"] = {"result": "skipped"}
        self.assertEqual(failed_jobs(jobs, results), {
            "host-coverage": "failure", "changed-coverage": "skipped"})

    def test_changed_coverage_requires_successful_producers_and_isolated_artifacts(self):
        source = QUALITY_WORKFLOW.read_text(encoding="utf-8")
        job = source.split("\n  changed-coverage:\n", 1)[1].split("\n\n  ", 1)[0]
        condition = job.split("    if: >-", 1)[1].split("    runs-on:", 1)[0]
        for producer in ("source", "complexity", "host-coverage"):
            with self.subTest(producer=producer):
                self.assertIn(f"needs.{producer}.result == 'success'", condition)
        self.assertNotIn("pattern:", job)
        for name in ("complexity", "windows-workspace-coverage"):
            with self.subTest(artifact=name):
                self.assertIn(f"name: {name}-${{{{ needs.source.outputs.sha }}}}", job)
                self.assertIn(f"path: target/quality/inputs/{name}-${{{{ needs.source.outputs.sha }}}}", job)
        self.assertIn('[[ -s "$coverage/coverage.info" ]]', job)
        self.assertIn("::error::host-coverage succeeded but did not export", job)
        self.assertIn('for file in "$complexity/base-complexity.json" "$complexity/complexity.json"', job)


if __name__ == "__main__":
    unittest.main()
