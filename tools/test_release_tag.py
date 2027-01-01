from pathlib import Path
import unittest

import release_tag as tag

MAIN = "a" * 40
PACKAGE = '[package]\nname = "laztty"\nversion = "0.7.0"\nedition.workspace = true\n'


class TagVersion(unittest.TestCase):
    def test_reads_the_version_after_the_v_prefix(self):
        self.assertEqual(tag.tag_version("refs/tags/v0.7.0"), "0.7.0")
        self.assertEqual(tag.tag_version("refs/tags/v1.2.3-rc.1"), "1.2.3-rc.1")

    def test_rejects_refs_that_are_not_release_tags(self):
        for ref in ("refs/heads/main", "refs/tags/0.7.0", "refs/tags/v0.7", "refs/tags/v0.7.0.1",
                    "refs/tags/v07.0.0", "refs/tags/v0.7.0-rc.01", "refs/tags/v0.7.0+build", "refs/tags/v"):
            with self.subTest(ref=ref), self.assertRaises(ValueError):
                tag.tag_version(ref)

    def test_rejects_versions_before_the_split_package(self):
        with self.assertRaisesRegex(ValueError, "split"):
            tag.tag_version("refs/tags/v0.5.9")


class PackageVersion(unittest.TestCase):
    def test_reads_the_laztty_package_version(self):
        self.assertEqual(tag.package_version(PACKAGE), "0.7.0")

    def test_requires_the_laztty_package(self):
        for text in ('[package]\nname = "other"\nversion = "0.7.0"\n', '[package]\nname = "laztty"\n',
                     '[package]\nname = "laztty"\nversion.workspace = true\n', ""):
            with self.subTest(text=text), self.assertRaises(ValueError):
                tag.package_version(text)

    def test_the_repository_package_version_parses(self):
        tag.package_version(tag.PACKAGE.read_text(encoding="utf-8"))


class Gate(unittest.TestCase):
    def test_a_main_tip_tag_matching_the_package_and_notes_releases(self):
        self.assertEqual(tag.gate("refs/tags/v0.7.0", MAIN, MAIN, "0.7.0", True), ("0.7.0", False))

    def test_a_prerelease_is_marked(self):
        self.assertEqual(tag.gate("refs/tags/v0.8.0-rc.1", MAIN, MAIN, "0.8.0-rc.1", True), ("0.8.0-rc.1", True))

    def test_a_commit_that_is_not_the_main_tip_stops(self):
        for sha in ("b" * 40, "", MAIN.upper(), MAIN[:-1]):
            with self.subTest(sha=sha), self.assertRaisesRegex(ValueError, "tip of main"):
                tag.gate("refs/tags/v0.7.0", sha, MAIN, "0.7.0", True)

    def test_a_tag_that_differs_from_the_package_version_stops(self):
        for package in ("0.1.0", "0.7.1", "0.7.0-rc.1"):
            with self.subTest(package=package), self.assertRaisesRegex(ValueError, "package version"):
                tag.gate("refs/tags/v0.7.0", MAIN, MAIN, package, True)

    def test_missing_release_notes_stop(self):
        with self.assertRaisesRegex(ValueError, "docs/releases/0.7.0.md"):
            tag.gate("refs/tags/v0.7.0", MAIN, MAIN, "0.7.0", False)


def run(run_id, *, sha=MAIN, created="2026-12-26T10:00:00Z", event="workflow_dispatch", branch="main",
        status="completed", conclusion="success"):
    return {"id": run_id, "head_sha": sha, "created_at": created, "event": event, "head_branch": branch,
            "status": status, "conclusion": conclusion}


class SignerRun(unittest.TestCase):
    digest = "d" * 64
    since = "2026-12-26T09:59:55Z"

    def jobs(self, names):
        return lambda run_id: [{"name": name} for name in names.get(run_id, [])]

    def test_finds_the_run_whose_sign_job_names_this_digest_and_commit(self):
        runs = [run(1), run(2)]
        jobs = self.jobs({1: ["request", f"Sign {'e' * 64} from {MAIN}"],
                          2: ["request", f"Sign {self.digest} from {MAIN}"]})
        self.assertEqual(tag.signer_run(runs, jobs, self.digest, self.since)["id"], 2)

    def test_ignores_older_other_event_and_other_branch_runs(self):
        name = f"Sign {self.digest} from {MAIN}"
        runs = [run(1, created="2026-12-26T09:00:00Z"), run(2, event="push"), run(3, branch="dev")]
        self.assertIsNone(tag.signer_run(runs, self.jobs({1: [name], 2: [name], 3: [name]}), self.digest, self.since))

    def test_a_job_name_for_another_commit_does_not_match(self):
        runs = [run(1)]
        jobs = self.jobs({1: [f"Sign {self.digest} from {'b' * 40}"]})
        self.assertIsNone(tag.signer_run(runs, jobs, self.digest, self.since))

    def test_two_runs_for_the_same_digest_are_refused(self):
        name = f"Sign {self.digest} from {MAIN}"
        with self.assertRaisesRegex(ValueError, "more than one"):
            tag.signer_run([run(1), run(2)], self.jobs({1: [name], 2: [name]}), self.digest, self.since)


class SignerState(unittest.TestCase):
    def test_waits_until_the_run_completes(self):
        for status in ("queued", "waiting", "in_progress"):
            with self.subTest(status=status):
                self.assertEqual(tag.signer_state(run(1, status=status, conclusion=None), MAIN), "wait")

    def test_done_only_after_success(self):
        self.assertEqual(tag.signer_state(run(1), MAIN), "done")
        for conclusion in ("failure", "cancelled", "timed_out", "action_required"):
            with self.subTest(conclusion=conclusion), self.assertRaisesRegex(ValueError, conclusion):
                tag.signer_state(run(1, conclusion=conclusion), MAIN)

    def test_a_run_on_another_commit_is_refused(self):
        with self.assertRaisesRegex(ValueError, "another main commit"):
            tag.signer_state(run(1, sha="b" * 40, status="in_progress", conclusion=None), MAIN)


class Workflow(unittest.TestCase):
    def test_release_workflow_runs_only_on_v_tags_and_signs_through_the_approved_signer(self):
        text = (Path(tag.ROOT) / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("tags: ['v*']", text)
        self.assertNotIn("branches:", text)
        self.assertNotIn("LAZTTY_MANIFEST_SEED_B64", text)
        self.assertNotIn("environment:", text)
        self.assertIn("tools/release_tag.py sign", text)


if __name__ == "__main__":
    unittest.main()
