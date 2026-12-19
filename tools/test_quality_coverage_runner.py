from pathlib import Path
import sys
import unittest
from unittest.mock import patch

from quality_coverage_runner import main, profile_for


class CoverageRunnerTests(unittest.TestCase):
    def test_only_core_unit_suite_uses_exit_counters(self):
        raw = Path("a path") / "%claztty-%8m.profraw"
        self.assertEqual(profile_for("laztty_core-b0b.exe", str(raw)),
                         str(raw.with_name("laztty-core-exit-%8m.profraw")))
        for name in ("laztty-dead.exe", "view_command-ab.exe", "conpty-f0.exe",
                     "laztty.exe", "resume_launch-11.exe", "laztty_core-other.exe"):
            self.assertEqual(profile_for(name, str(raw)), str(raw))

    def test_profile_layout_mismatch_cannot_silently_disable_coverage(self):
        with self.assertRaises(ValueError):
            profile_for("laztty_core-b0b.exe", "changed.profraw")

    def test_runner_preserves_argument_boundaries_and_exit_code(self):
        script = ("import sys, os; assert sys.argv[1:]==['two words']; "
                  "assert os.environ['LLVM_PROFILE_FILE']=='original'; sys.exit(23)")
        with patch.dict("os.environ", LLVM_PROFILE_FILE="original"):
            self.assertEqual(main([sys.executable, "-c", script, "two words"]), 23)
