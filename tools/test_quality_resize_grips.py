"""Readiness must not make an incorrect Windows resize grip pass."""
import sys
import unittest
from unittest.mock import Mock, patch

import check_resize_windows as resize


class ResizeGripTests(unittest.TestCase):
    # Client-relative reconstruction of the actual resume-2 failure (#255).
    GOOD_GRIPS = {"top hit tests": [0, 12], "corners": [13, 14]}
    CLIENT = (0, 0, 1024, 720)
    OUTER = (-8, -8, 1032, 728)
    STALE = (OUTER, CLIENT, (85, 78, 1065, 557))
    READY = (OUTER, CLIENT, (0, 0, 1024, 720))

    def exercise(self, frames, hits, zoomed=(), restore=False, ack=True, send_time=0, dpi=144, winerror=None):
        clock = [0]
        def send(*args):
            clock[0] += send_time
            if winerror is not None:
                resize.ctypes.set_last_error(winerror)
            return ack
        self.send = Mock(side_effect=send)
        self.user, self.record, self.hit = Mock(), Mock(), Mock(return_value=hits)
        self.user.IsZoomed.side_effect = [restore, *(zoomed or [False] * len(frames))]
        self.user.GetDpiForWindow.return_value = dpi

        def wait(probe, seconds, label):
            self.assertEqual(seconds, max(0, 5 - send_time))
            if not seconds:
                raise TimeoutError(label)
            for _ in frames[int(restore):]:
                if result := probe():
                    return result
            raise TimeoutError(label)

        self.wait = Mock(side_effect=wait)
        with patch.object(resize, "user", self.user), patch.object(resize, "wait_until", self.wait), \
                patch.object(resize, "frame_rects", side_effect=frames), \
                patch.object(resize, "frame_geometry", self.hit), patch.object(resize, "timeout_scale", return_value=1), \
                patch.object(resize.time, "monotonic", side_effect=lambda: clock[0]):
            resize.check_restored_grips(7, "new-off", self.record, self.send)

    def test_actual_stale_coordinates_never_reach_hit_test_even_if_repeated(self):
        self.exercise([self.STALE, self.STALE, self.READY, self.READY, self.READY], self.GOOD_GRIPS,
                      zoomed=[False, False, True, False, False], restore=True)
        self.hit.assert_called_once_with(7, self.READY)
        self.send.assert_called_once_with(7, 0x112, 0xf120, 0, 0x20, 5000, None)
        info = self.record.call_args.kwargs
        self.assertEqual((info["restore_requested"], info["restore_acknowledged"], info["samples"]), (True, True, 5))
        self.assertEqual(info["first"], (False, 144, *self.STALE))
        self.assertEqual(info["last"], (False, 144, *self.READY))

    @unittest.skipUnless(sys.platform == "win32", "Win32 last error")
    def test_lost_window_preserves_native_error_and_never_retries(self):
        with self.assertRaisesRegex(resize.ProbeTimeout, "winerror=1400"):
            self.exercise([self.READY], self.GOOD_GRIPS, restore=True, ack=False, winerror=1400)
        self.send.assert_called_once_with(7, 0x112, 0xf120, 0, 0x20, 5000, None)
        self.wait.assert_not_called()
        self.hit.assert_not_called()
        self.assertEqual(self.record.call_args.kwargs["restore_winerror"], 1400)

    def test_unacknowledged_restore_never_starts_the_geometry_wait(self):
        # Even apparently ready coordinates must not hide failed delivery.
        with self.assertRaisesRegex(resize.ProbeTimeout, "did not acknowledge SC_RESTORE"):
            self.exercise([self.READY] * 3, self.GOOD_GRIPS, restore=True, ack=False, send_time=3)
        self.wait.assert_not_called()
        self.hit.assert_not_called()
        self.assertEqual(self.record.call_args.kwargs["samples"], 1)  # Pre-dispatch only.

    def test_ack_requires_a_real_restore_and_uses_the_same_five_second_budget(self):
        for delay in [3, 5]:
            with self.subTest(delay=delay), self.assertRaises(TimeoutError):
                self.exercise([self.READY] * 3, self.GOOD_GRIPS, zoomed=[True] * 3, restore=True, send_time=delay)
            self.hit.assert_not_called()
            self.assertTrue(self.record.call_args.kwargs["restore_acknowledged"])

    def test_repeated_but_invalid_physical_geometry_never_reaches_hit_test(self):
        outside_above = (0, self.OUTER[1] - 1, 1024, 720)
        outside_below = (0, 0, 1024, self.OUTER[3] + 1)
        for label, dpi, client, frame in [
            ("client only outside", 144, outside_above, self.CLIENT),
            ("frame only above", 144, self.CLIENT, outside_above),
            ("frame only below", 144, self.CLIENT, outside_below),
            ("empty vertical extent", 144, self.CLIENT, (0, 50, 1024, 50)),
            ("DPI unavailable", 0, self.CLIENT, self.CLIENT),
        ]:
            with self.subTest(label=label), self.assertRaises(TimeoutError):
                self.exercise([(self.OUTER, client, frame)] * 3, self.GOOD_GRIPS, dpi=dpi)
            self.hit.assert_not_called()

    def test_a_bad_top_or_either_bad_corner_after_settle_fails_without_retry(self):
        for top, left, right in [(0, 13, 14), (12, 0, 14), (12, 13, 0)]:
            with self.subTest(top=top, left=left, right=right), self.assertRaises(AssertionError):
                self.exercise([self.READY] * 3, {"top hit tests": [0, top], "corners": [left, right]})
            self.hit.assert_called_once_with(7, self.READY)
            self.send.assert_not_called()
            self.assertEqual(self.record.call_args.kwargs["samples"], 2)

    @unittest.skipUnless(sys.platform == "win32", "real user32 message delivery")
    def test_delivered_htnowhere_is_distinct_from_a_destroyed_window(self):
        from ctypes import c_int, c_void_p, wintypes as w
        from distribution_desktop.window import api, check, user32

        # A message-only HWND cannot appear on, or receive input from, the desktop.
        create = api(user32, "CreateWindowExW", w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD,
                     c_int, c_int, c_int, c_int, w.HWND, w.HMENU, w.HINSTANCE, c_void_p)
        destroy = api(user32, "DestroyWindow", w.BOOL, w.HWND)
        hwnd = check(create(0, "BUTTON", None, 0, 0, 0, 1, 1, -3, None, None, None))
        rects = ((20000, 20000, 20100, 20100),) * 3  # Outside the button: HTNOWHERE.
        try:
            geometry = resize.frame_geometry(hwnd, rects)
            self.assertEqual(set(geometry["top hit tests"] + geometry["corners"]), {0})
        finally:
            check(destroy(hwnd))
        with self.assertRaisesRegex(RuntimeError, r"WM_NCHITTEST delivery failed.*winerror=1400"):
            resize.frame_geometry(hwnd, rects)

    def test_geometry_stuck_or_changing_never_enters_hit_test(self):
        moved = tuple(tuple(v + 100 for v in rect) for rect in self.READY)
        for frames in ([self.STALE] * 3, [self.READY, moved, self.READY]):
            with self.subTest(frames=frames), self.assertRaises(TimeoutError):
                self.exercise(frames, self.GOOD_GRIPS)
            self.hit.assert_not_called()
            self.assertEqual(self.record.call_args.kwargs["samples"], 3)


if __name__ == "__main__":
    unittest.main()
