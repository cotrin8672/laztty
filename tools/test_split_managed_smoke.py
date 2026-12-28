"""Test what qualifies as proof; no fixture below pretends to run a real Windows pair."""

import json
from pathlib import Path
from subprocess import CompletedProcess, TimeoutExpired
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from split_managed_smoke import (
    active_pane, check_runner, fixture_env, managed_directory, owned_process, require_absent,
    require_tampered_rejection, verify_source,
)

HOSTED = dict(GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted", RUNNER_OS="Windows", RUNNER_ARCH="X64")


def reply(value, exit_code=0, stderr=b""):
    body = b"" if value is None else json.dumps(value).encode()
    return CompletedProcess(["laztty.exe"], exit_code, stdout=body, stderr=stderr)


class ManagedSmokeTests(unittest.TestCase):
    def test_cleanup_waits_for_image_unlock_but_propagates_persistent_denial(self):
        with (patch("split_managed_smoke.tempfile.TemporaryDirectory") as create,
              patch("split_managed_smoke.time.sleep") as sleep,
              patch("split_managed_smoke.time.monotonic", side_effect=[0, 1, 2, 7])):
            cleanup = create.return_value.cleanup
            cleanup.side_effect = [PermissionError(), None, PermissionError()]
            with managed_directory():
                pass
            self.assertEqual(cleanup.call_count, 2)
            with self.assertRaises(PermissionError), managed_directory():
                pass
            sleep.assert_called_once()

    def test_absent_server_requires_failed_authenticated_client_not_empty_list(self):
        require_absent(reply(None, 1, b"could not connect: the local session server is not running"))
        for result in (reply([]), reply({"error": "missing"}, 1), reply(None, 1, b"wrong peer")):
            with self.assertRaisesRegex(RuntimeError, "no server"):
                require_absent(result)

    def test_progress_replies_never_count_as_a_positive_exchange(self):
        for detail in ("is unavailable", "is still starting"):
            self.assertIsNone(active_pane(reply({"error": f'session "case" {detail}'}), "case", Path(".")))
        for value in ([], {"panes": []}, {"result": "panes", "panes": []}, {"error": "wrong role"}):
            with self.assertRaises(RuntimeError):
                active_pane(reply(value), "case", Path("."))

    def test_positive_reply_requires_one_pane_with_the_exact_fixture_cwd(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            other = root / "wrong"
            other.mkdir()
            response = dict(result="panes", panes=[{"id": 1, "cwd": str(root)}])
            self.assertEqual(active_pane(reply(response), "case", root), response["panes"])
            with self.assertRaisesRegex(RuntimeError, "isolated working directory"):
                active_pane(reply(response), "case", other)

    def test_tampered_signature_must_fail_for_the_right_reason(self):
        require_tampered_rejection(reply(None, 1, b"untrusted runtime manifest"))
        with self.assertRaisesRegex(RuntimeError, "signature"):
            require_tampered_rejection(reply(None, 1, b"could not connect to the session server"))

    def test_runner_rejects_self_hosted_and_unbound_jobs_before_running_processes(self):
        with patch("subprocess.check_output") as command:
            for labels, bound in ((HOSTED | {"RUNNER_ENVIRONMENT": "self-hosted"}, True), (HOSTED, False)):
                with patch.dict("os.environ", labels, clear=True), self.assertRaises(RuntimeError):
                    check_runner(lambda: bound, lambda: True)
            command.assert_not_called()

    def test_runner_rejects_filtered_medium_even_when_admin_check_passed(self):
        with patch.dict("os.environ", HOSTED, clear=True):
            with patch("subprocess.check_output", return_value=b'"S-1-16-8192"'):
                with self.assertRaisesRegex(RuntimeError, "High integrity"):
                    check_runner(lambda: True, lambda: True)
            with patch("subprocess.check_output", return_value=b'"S-1-16-12288"'):
                check_runner(lambda: True, lambda: True)

    def test_source_and_tree_and_clean_checkout_are_required(self):
        for outputs, valid in ((["sha", "tree", ""], True), (["sha", "other"], False),
                               (["sha", "tree", " M tracked"], False), (["other"], False)):
            with patch("subprocess.check_output", side_effect=outputs):
                if valid:
                    verify_source(Path("."), "sha", "tree")
                else:
                    with self.assertRaises(RuntimeError):
                        verify_source(Path("."), "sha", "tree")

    def test_fixture_children_do_not_receive_runner_credentials_or_signing_configuration(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            env = fixture_env(dict(Path="trusted", GITHUB_TOKEN="redacted", ACTIONS_RUNTIME_TOKEN="redacted",
                                   LAZTTY_SPLIT_FIXTURE_PUBLIC_KEY="not runtime input", LOCALAPPDATA="private",
                                   USERPROFILE="not the fixture", TEMP="not the fixture"), root)
            self.assertEqual(env, dict(Path="trusted", LOCALAPPDATA="private",
                                       TEMP=str(root / "tmp"), TMP=str(root / "tmp")))
            self.assertTrue((root / "tmp").is_dir())

    def test_only_owned_process_is_reaped_and_original_error_survives(self):
        device = Mock()
        device.poll.return_value = None
        device.wait.side_effect = TimeoutExpired("owned test process", 10)
        original = ValueError("unexpected fixture response")
        with self.assertRaises(ValueError) as caught, owned_process(device):
            raise original
        self.assertIs(caught.exception, original)
        device.terminate.assert_called_once_with()
        device.wait.assert_called_once_with(10)
        device.close.assert_called_once_with()


if __name__ == "__main__":
    unittest.main()
