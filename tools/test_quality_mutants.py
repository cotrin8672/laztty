"""Check the zero-candidate response of cargo-mutants 27.1.0."""

import io
import json
import subprocess
import unittest
from contextlib import redirect_stderr
from unittest.mock import patch

from check_quality_mutants import list_mutants


class MutationDiscovery(unittest.TestCase):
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
