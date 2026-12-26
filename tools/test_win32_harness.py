"""Unit tests for the shared Win32 test harness (no live GUI required)."""

import ctypes
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import win32_harness
from tool_imports import tool_imports

HAS_DESKTOP_DEPS = sys.platform == "win32" and all(
    importlib.util.find_spec(name) for name in ("PIL", "psutil")
)


class PaneInputTests(unittest.TestCase):
    def test_one_initial_cursor_report_can_be_split_before_any_key(self):
        keys = "\x1b[15~\x1b[17~"
        for prefix in ("", "\x1b[1;1R"):
            stream = prefix + keys
            for end in range(len(stream)):
                self.assertFalse(win32_harness.pane_keys_complete(stream[:end], keys))
            self.assertTrue(win32_harness.pane_keys_complete(stream, keys))
            self.assertTrue(win32_harness.pane_keys_complete(prefix, ""))

    def test_wrong_pane_duplicate_and_delayed_reports_still_fail(self):
        report, key = "\x1b[1;1R", "\x1b[15~"
        for actual in (report * 2 + key, key + report, "\x1b[2;1R" + key, key * 2, "\x1b[17~"):
            with self.assertRaises(ValueError):
                win32_harness.pane_keys_complete(actual, key)
        with self.assertRaises(ValueError):
            win32_harness.pane_keys_complete(report + key, "")


class _FakeProc:
    def __init__(self, *, running=True, wait_side_effect=None):
        self._running = running
        self._wait_side_effect = list(wait_side_effect or [])
        self.wait_calls = []
        self.terminated = False

    def poll(self):
        return None if self._running else 0

    def wait(self, timeout=None):
        self.wait_calls.append(timeout)
        if self._wait_side_effect:
            outcome = self._wait_side_effect.pop(0)
            if isinstance(outcome, BaseException):
                raise outcome
            return outcome
        self._running = False
        return 0

    def terminate(self):
        self.terminated = True
        self._running = False


class _FakeChild:
    def __init__(self, name, running=True):
        self._name = name
        self._running = running

    def name(self):
        return self._name

    def is_running(self):
        return self._running


class _FakeRootProcess:
    def __init__(self, children):
        self._children = children

    def children(self, recursive=False):
        assert recursive is True
        return list(self._children)


class Win32HarnessTests(unittest.TestCase):
    def test_wait_until_returns_value_and_times_out_with_description(self):
        attempts = iter([None, "", 0, "ready"])
        self.assertEqual(
            win32_harness.wait_until(lambda: next(attempts), 1.0, "ready signal", interval=0),
            "ready",
        )
        with self.assertRaisesRegex(win32_harness.ProbeTimeout, "Timed out waiting for missing signal"):
            win32_harness.wait_until(lambda: False, 0.01, "missing signal", interval=0.002)

    def test_timeout_scale_defaults_to_one_and_validates_environment(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("LAZTTY_E2E_TIMEOUT_SCALE", None)
            self.assertEqual(win32_harness.timeout_scale(), 1.0)
        for raw, expected in (("2.0", 2.0), (" 1.5 ", 1.5)):
            with self.subTest(raw=raw), mock.patch.dict(
                os.environ, {"LAZTTY_E2E_TIMEOUT_SCALE": raw}
            ):
                self.assertEqual(win32_harness.timeout_scale(), expected)
        for raw in ("", "abc", "0", "-1", "0.5", "nan", "inf"):
            with self.subTest(raw=raw), mock.patch.dict(
                os.environ, {"LAZTTY_E2E_TIMEOUT_SCALE": raw}
            ):
                with self.assertRaises(ValueError):
                    win32_harness.timeout_scale()

    def test_wait_until_scales_deadline_once_and_raises_probe_timeout(self):
        for raw, expected in (("1", 0.5), ("2", 1.0)):
            clock = [0.0]

            def monotonic():
                return clock[0]

            def sleep(delta):
                clock[0] += delta

            with self.subTest(scale=raw), mock.patch.dict(
                os.environ, {"LAZTTY_E2E_TIMEOUT_SCALE": raw}
            ), mock.patch.object(win32_harness.time, "monotonic", monotonic), mock.patch.object(
                win32_harness.time, "sleep", sleep
            ):
                with self.assertRaises(win32_harness.ProbeTimeout) as caught:
                    win32_harness.wait_until(lambda: False, 0.5, "scaled probe", interval=0.25)
            self.assertIsInstance(caught.exception, RuntimeError)
            self.assertEqual(clock[0], expected)

    def test_wait_file_delegates_raw_timeout_to_wait_until(self):
        with mock.patch.dict(
            os.environ, {"LAZTTY_E2E_TIMEOUT_SCALE": "2.0"}
        ), mock.patch.object(win32_harness, "wait_until", return_value="ok") as wait:
            self.assertEqual(win32_harness.wait_file("out.txt", "ok", timeout=7), "ok")
        wait.assert_called_once()
        self.assertEqual(wait.call_args.args[1], 7)

    @unittest.skipUnless(HAS_DESKTOP_DEPS, "requires Windows with Pillow and psutil")
    def test_private_window_until_scales_and_raises_probe_timeout(self):
        from distribution_desktop import window as desktop_window

        self.assertIs(desktop_window.ProbeTimeout, win32_harness.ProbeTimeout)
        window = object.__new__(desktop_window.PrivateWindow)
        window.process = mock.Mock(process=123)
        clock = [0.0]

        def monotonic():
            return clock[0]

        def sleep(delta):
            clock[0] += delta

        with mock.patch.dict(
            os.environ, {"LAZTTY_E2E_TIMEOUT_SCALE": "2.0"}
        ), mock.patch.object(
            desktop_window, "wait_process", return_value=desktop_window.WAIT_TIMEOUT
        ), mock.patch.object(desktop_window.time, "monotonic", monotonic), mock.patch.object(
            desktop_window.time, "sleep", sleep
        ):
            with self.assertRaises(desktop_window.ProbeTimeout) as caught:
                window.until(lambda: None, "private window", timeout=0.4)
        self.assertIsInstance(caught.exception, RuntimeError)
        self.assertAlmostEqual(clock[0], 0.8)

        with mock.patch.object(desktop_window, "wait_process", return_value=0):
            with self.assertRaises(RuntimeError) as exited:
                window.until(lambda: None, "private window", timeout=0.01)
        self.assertNotIsInstance(exited.exception, win32_harness.ProbeTimeout)

    @unittest.skipUnless(HAS_DESKTOP_DEPS, "Windows desktop test dependencies")
    def test_terminate_preserves_a_real_error_but_allows_an_exiting_child_to_be_waited(self):
        from check_session_server_windows import DesktopProcess
        from distribution_desktop import window

        for error, status, expected in ((5, 17, None), (5, 259, 5), (6, 17, 6)):
            with self.subTest(error=error, exit_status=status):
                proc = DesktopProcess.__new__(DesktopProcess)
                proc.handle, proc.returncode = 123, None
                def denied(*_):
                    ctypes.set_last_error(error)
                    return False

                def exit_code(handle, out):
                    self.assertEqual(handle, 123)
                    out._obj.value = status
                    ctypes.set_last_error(87)  # a later call must not change the diagnosis
                    return True

                with mock.patch.object(window, "wait_process", return_value=window.WAIT_TIMEOUT), \
                     mock.patch.object(window, "terminate", side_effect=denied), \
                     mock.patch.object(window, "get_exit_code", side_effect=exit_code):
                    if expected is None:
                        proc.terminate()
                        with self.assertRaises(subprocess.TimeoutExpired):
                            proc.wait(0)  # a not-yet-signaled handle still has to be waited
                    else:
                        with self.assertRaises(OSError) as exc:
                            proc.terminate()
                        self.assertEqual(exc.exception.winerror, expected)

    def test_wait_file_reads_utf8_bom_and_matches_expected_substring(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "out.txt"
            path.write_bytes("\ufeff  hello laztty  \n".encode("utf-8"))
            self.assertEqual(win32_harness.wait_file(path, "laztty", timeout=0.5), "hello laztty")
            with self.assertRaisesRegex(RuntimeError, "out.txt containing 'absent'"):
                win32_harness.wait_file(path, "absent", timeout=0.02)

    def test_executable_resolves_scoop_shim_and_fallback_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exe = root / "tool.exe"
            exe.write_bytes(b"")
            shim = root / "tool.shim"
            target = root / "apps" / "tool" / "real.exe"
            shim.write_bytes(f'\ufeffpath = "{target}"\nargs = --flag\n'.encode("utf-8"))
            with mock.patch("shutil.which", return_value=str(exe)):
                self.assertEqual(win32_harness.executable("tool"), str(target))

            plain = root / "plain.exe"
            plain.write_bytes(b"")
            with mock.patch("shutil.which", return_value=str(plain)):
                self.assertEqual(win32_harness.executable("plain"), str(plain.resolve()))

    def test_wezterm_start_builds_expected_command(self):
        cmd = win32_harness.wezterm_start(
            "TestClass",
            cwd=Path("C:/work"),
            options=("--skip-config",),
            binary="C:/bin/wezterm-gui.exe",
        )
        self.assertEqual(
            cmd,
            [
                "C:/bin/wezterm-gui.exe",
                "--skip-config",
                "start",
                "--always-new-process",
                "--class",
                "TestClass",
                "--cwd",
                str(Path("C:/work")),
            ],
        )

    def test_child_named_matches_running_children_case_insensitively(self):
        root = _FakeRootProcess([_FakeChild("NU.EXE", running=False), _FakeChild("Nvim.exe", running=True)])
        self.assertFalse(win32_harness.child_named(root, "nu.exe"))
        self.assertTrue(win32_harness.child_named(root, "nvim.exe"))

    def test_close_posts_wm_close_and_terminates_on_timeout(self):
        fake_user = mock.Mock()
        proc = _FakeProc(running=True)
        with mock.patch.object(win32_harness, "user", fake_user):
            win32_harness.close(proc, 1234)
        fake_user.PostMessageW.assert_called_once_with(1234, 0x10, 0, 0)
        self.assertEqual(proc.wait_calls, [4])
        self.assertFalse(proc.terminated)

        fake_user.reset_mock()
        stuck = _FakeProc(
            running=True,
            wait_side_effect=[subprocess.TimeoutExpired("laztty", 4), 0],
        )
        with mock.patch.object(win32_harness, "user", fake_user):
            win32_harness.close(stuck, 5678)
        fake_user.PostMessageW.assert_called_once_with(5678, 0x10, 0, 0)
        self.assertTrue(stuck.terminated)
        self.assertEqual(stuck.wait_calls, [4, 5])

    def test_key_type_text_and_command_post_expected_messages(self):
        fake_user = mock.Mock()
        fake_user.MapVirtualKeyW.return_value = 0x1C
        fake_user.PostMessageW.return_value = 1
        with mock.patch.object(win32_harness, "user", fake_user):
            win32_harness.command(99, "A日")
        expected_calls = [
            mock.call(99, 0x102, ord("A"), 1),
            mock.call(99, 0x102, ord("日"), 1),
            mock.call(99, 0x100, 13, 1 | (0x1C << 16)),
            mock.call(99, 0x101, 13, 1 | (0x1C << 16) | (3 << 30)),
        ]
        self.assertEqual(fake_user.PostMessageW.call_args_list, expected_calls)

    def test_chord_checks_foreground_and_marks_extended_keys(self):
        fake_user = mock.Mock()
        fake_user.GetForegroundWindow.return_value = 777
        with mock.patch.object(win32_harness, "user", fake_user):
            with self.assertRaisesRegex(RuntimeError, "lost foreground"):
                win32_harness.chord(111, 0x11, 0x25, settle=0)

        captured = []

        def fake_send_input(count, events, size):
            self.assertEqual(size, ctypes.sizeof(win32_harness.Input))
            for i in range(count):
                k = events[i].payload.key
                captured.append((k.vk, k.scan, k.flags))
            return count

        fake_user.GetForegroundWindow.return_value = 111
        fake_user.MapVirtualKeyW.side_effect = lambda vk, mode: 0xE04B if vk == 0x25 else 0x1D
        fake_user.SendInput.side_effect = fake_send_input
        with (
            mock.patch.object(win32_harness, "user", fake_user),
            mock.patch.object(win32_harness.time, "sleep"),
        ):
            win32_harness.chord(111, 0x11, 0x25, settle=0)
        self.assertEqual(
            captured,
            [
                (0x11, 0x1D, 0),
                (0x25, 0x4B, 1),  # KEYEVENTF_EXTENDEDKEY
                (0x25, 0x4B, 3),  # KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY
                (0x11, 0x1D, 2),  # KEYEVENTF_KEYUP
            ],
        )

    def test_type_keys_decodes_modifiers_from_vk_key_scan(self):
        fake_user = mock.Mock()
        # 'A' -> Shift (bit 0 = 1) + VK 0x41; 'b' -> no modifiers + VK 0x42
        fake_user.VkKeyScanW.side_effect = lambda code: (1 << 8) | 0x41 if code == ord("A") else 0x42
        with (
            mock.patch.object(win32_harness, "user", fake_user),
            mock.patch.object(win32_harness, "chord") as mock_chord,
        ):
            win32_harness.type_keys(42, "Ab", settle=0.01)
        self.assertEqual(
            mock_chord.call_args_list,
            [
                mock.call(42, 0x10, 0x41, settle=0.01),
                mock.call(42, 0x42, settle=0.01),
            ],
        )

    def test_style_and_window_rect(self):
        fake_user = mock.Mock()
        fake_user.GetWindowLongW.return_value = win32_harness.WS_THICKFRAME

        def fake_get_window_rect(hwnd, rect_ptr):
            rect = ctypes.cast(rect_ptr, ctypes.POINTER(ctypes.wintypes.RECT)).contents
            rect.left, rect.top, rect.right, rect.bottom = 10, 20, 410, 320
            return 1

        def fake_get_client_rect(hwnd, rect_ptr):
            rect = ctypes.cast(rect_ptr, ctypes.POINTER(ctypes.wintypes.RECT)).contents
            rect.left, rect.top, rect.right, rect.bottom = 0, 0, 380, 280
            return 1

        def fake_client_to_screen(hwnd, pt_ptr):
            pt = ctypes.cast(pt_ptr, ctypes.POINTER(ctypes.wintypes.POINT)).contents
            pt.x, pt.y = 15, 35
            return 1

        fake_user.GetWindowRect.side_effect = fake_get_window_rect
        fake_user.GetClientRect.side_effect = fake_get_client_rect
        fake_user.ClientToScreen.side_effect = fake_client_to_screen

        with mock.patch.object(win32_harness, "user", fake_user):
            self.assertEqual(win32_harness.style(5), win32_harness.WS_THICKFRAME)
            self.assertEqual(win32_harness.window_rect(5), (10, 20, 410, 320))
            self.assertEqual(win32_harness.window_rect(5, client=True), (15, 35, 395, 315))

    def test_tools_module_graph_has_no_circular_imports(self):
        all_mods, graph = tool_imports()

        # win32_harness must stay a pure leaf module with no sibling tool imports.
        self.assertEqual(graph.get("win32_harness", set()), set())

        # Tarjan SCC check for any circular import across tools/.
        index_counter = [0]
        stack = []
        lowlink = {}
        index = {}
        on_stack = set()
        cycles = []

        def strongconnect(node):
            index[node] = lowlink[node] = index_counter[0]
            index_counter[0] += 1
            stack.append(node)
            on_stack.add(node)
            for neighbor in graph.get(node, ()):
                if neighbor not in index:
                    strongconnect(neighbor)
                    lowlink[node] = min(lowlink[node], lowlink[neighbor])
                elif neighbor in on_stack:
                    lowlink[node] = min(lowlink[node], index[neighbor])
            if lowlink[node] == index[node]:
                scc = []
                while True:
                    w = stack.pop()
                    on_stack.remove(w)
                    scc.append(w)
                    if w == node:
                        break
                if len(scc) > 1 or node in graph.get(node, ()):
                    cycles.append(sorted(scc))

        for mod in sorted(all_mods):
            if mod not in index:
                strongconnect(mod)

        self.assertEqual(cycles, [], f"Circular imports detected in tools/: {cycles}")


if __name__ == "__main__":
    unittest.main()
