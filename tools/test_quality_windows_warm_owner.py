import subprocess
import unittest
from unittest.mock import patch

from windows_warm_owner import owner


class CoverageWarmOwner(unittest.TestCase):
    def test_native_dev_push_with_real_dependency_change_skips_only_optional_build(self):
        env = dict(GITHUB_EVENT_NAME="push", GITHUB_REF="refs/heads/dev", PUSH_BEFORE="a"*40, GITHUB_SHA="b"*40)
        for file, expect in (("Cargo.lock", "quality"), ("crates/laztty/Cargo.toml", "quality"),
                             (".cargo/config.toml", "quality"), ("crates/session/src/lib.rs", "warmer"),
                             ("docs/build.md", "warmer")):
            with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0, (file+"\0").encode())):
                self.assertEqual(owner(env), expect, file)
        with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 128, b"")):
            self.assertEqual(owner(env), "warmer")

    def test_missing_evidence_and_standalone_manual_main_or_feature_runs_never_skip(self):
        for event, ref, before in (("workflow_dispatch", "dev", "a"*40), ("push", "main", "a"*40),
                                   ("push", "dev", "0"*40), ("push", "dev", "missing")):
            with patch("subprocess.run", side_effect=AssertionError):
                self.assertEqual(owner(dict(GITHUB_EVENT_NAME=event, GITHUB_REF="refs/heads/"+ref,
                                            PUSH_BEFORE=before, GITHUB_SHA="b"*40)), "warmer")
