from pathlib import Path
import unittest
from unittest.mock import patch

import release_candidate as candidate


class Check(unittest.TestCase):
    def run_check(self, version, *, verify_error=None, reconcile_error=None):
        calls = []

        def step(name, error):
            def run(*args):
                if error is not None:
                    raise error
                calls.append(name)
            return run

        with patch.object(candidate.release, "verify", step("verify", verify_error)), \
                patch.object(candidate, "reconcile_candidate", step("reconcile", reconcile_error)):
            result = candidate.check(Path("c"), version, "d" * 64, (b"k",), lambda path: calls.append(path.name))
        return result, calls

    def test_a_stable_release_is_verified_reconciled_then_tried_with_scoop(self):
        self.assertEqual(self.run_check("0.7.0"), (True, ["verify", "reconcile", candidate.release.ARCHIVE]))

    def test_a_prerelease_is_only_verified(self):
        self.assertEqual(self.run_check("0.8.0-rc.1"), (False, ["verify"]))

    def test_a_bad_signature_stops_before_scoop(self):
        with self.assertRaisesRegex(ValueError, "signature"):
            self.run_check("0.7.0", verify_error=ValueError("signature"))

    def test_a_manifest_scoop_would_rewrite_stops_before_scoop(self):
        with self.assertRaisesRegex(ValueError, "reconciliation"):
            self.run_check("0.7.0", reconcile_error=ValueError("reconciliation"))


if __name__ == "__main__":
    unittest.main()
