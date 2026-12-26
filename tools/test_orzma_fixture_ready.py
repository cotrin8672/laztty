"""Windows file publication: a visible name is not evidence the reader can open it."""
import _winapi
from contextlib import ExitStack
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from check_orzma_apc_windows import wait_record
from distribution_desktop import pane_input
from distribution_desktop.window import PrivateWindow
from win32_harness import ProbeTimeout


class PublishedRecordTests(unittest.TestCase):
    def setUp(self):
        self.stack = self.enterContext(ExitStack())
        self.path = Path(self.stack.enter_context(TemporaryDirectory())) / "ready"
        self.window = object.__new__(PrivateWindow)
        self.window.process = SimpleNamespace(process=_winapi.GetCurrentProcess())

    def deny_read(self):
        handle = _winapi.CreateFile(str(self.path), _winapi.GENERIC_READ, 0, _winapi.NULL,
                                    _winapi.OPEN_EXISTING, 0, _winapi.NULL)
        lock = self.stack.enter_context(ExitStack())
        lock.callback(_winapi.CloseHandle, handle)
        return lock.close

    def test_visible_but_locked_record_is_verified_after_the_reader_can_open_it(self):
        record = {"pid": os.getpid(), "parent_pid": os.getppid()}
        self.path.write_text(json.dumps(record))
        unlock = self.deny_read()
        self.assertTrue(self.path.is_file())  # The previous readiness predicate succeeds.
        with self.assertRaises(PermissionError):
            self.path.read_bytes()
        validate = Mock(side_effect=lambda pane: pane_input.require_children(os.getppid(), [pane]))
        with patch("distribution_desktop.window.time.sleep", side_effect=lambda _: unlock()) as poll:
            wait_record(self.window, self.path, "owned child", validate)
        poll.assert_called_once()
        validate.assert_called_once_with(record)

    def test_missing_or_persistently_denied_record_never_counts_as_ready(self):
        for exists in (False, True):
            if exists:
                self.path.write_text("{}")
                self.deny_read()
            validate = Mock()
            with (patch("distribution_desktop.window.time.monotonic", side_effect=[0, 0, float("inf")]),
                  patch("distribution_desktop.window.time.sleep"),
                  self.assertRaisesRegex(ProbeTimeout, "owned child")):
                wait_record(self.window, self.path, "owned child", validate)
            validate.assert_not_called()

    def test_corrupt_record_and_wrong_process_owner_are_errors_not_wait_conditions(self):
        with patch("distribution_desktop.window.time.sleep", side_effect=AssertionError("unexpected retry")):
            for content in (b"", b"{"):
                self.path.write_bytes(content)
                with self.assertRaises(json.JSONDecodeError):
                    wait_record(self.window, self.path, "owned child", self.fail)
            self.path.write_text(json.dumps({"pid": os.getpid(), "parent_pid": os.getppid()}))
            with self.assertRaisesRegex(RuntimeError, "does not belong"):
                wait_record(self.window, self.path, "owned child",
                            lambda pane: pane_input.require_children(-1, [pane]))
