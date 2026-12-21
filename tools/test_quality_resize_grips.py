"""Readiness must not make an incorrect Windows resize grip pass."""
import unittest
from unittest.mock import Mock, patch

import check_resize_windows as resize


class ResizeGripTests(unittest.TestCase):
    # Client-relative reconstruction of the actual resume-2 failure (#255).
    CLIENT = (0, 0, 1024, 720)
    OUTER = (-8, -8, 1032, 728)
    STALE = (OUTER, CLIENT, (85, 78, 1065, 557))
    READY = (OUTER, CLIENT, (0, 0, 1024, 720))

    def exercise(self, frames, hits, zoomed=(), restore=False):
        self.user, self.record, self.hit = Mock(), Mock(), Mock(return_value=hits)
        self.user.IsZoomed.side_effect = [restore, *(zoomed or [False] * len(frames))]
        self.user.GetDpiForWindow.return_value = 144

        def wait(probe, seconds, label):
            self.assertEqual(seconds, 5)
            for _ in frames:
                if result := probe():
                    return result
            raise TimeoutError(label)

        with patch.object(resize, "user", self.user), patch.object(resize, "wait_until", wait), \
                patch.object(resize, "frame_rects", side_effect=frames), \
                patch.object(resize, "frame_geometry", self.hit):
            resize.check_restored_grips(7, "new-off", self.record)

    def test_actual_stale_coordinates_never_reach_hit_test_even_if_repeated(self):
        valid = {"top hit tests": [0, 12], "corners": [13, 14]}
        self.exercise([self.STALE, self.STALE, self.READY, self.READY, self.READY], valid,
                      zoomed=[False, False, True, False, False], restore=True)
        self.hit.assert_called_once_with(7, self.READY)
        self.user.PostMessageW.assert_called_once_with(7, 0x112, 0xf120, 0)
        info = self.record.call_args.kwargs
        self.assertEqual((info["restore_sent"], info["samples"]), (True, 5))
        self.assertEqual(info["first"], (False, 144, *self.STALE))
        self.assertEqual(info["last"], (False, 144, *self.READY))

    def test_a_bad_top_or_either_bad_corner_after_settle_fails_without_retry(self):
        for top, left, right in [(0, 13, 14), (12, 0, 14), (12, 13, 0)]:
            with self.subTest(top=top, left=left, right=right), self.assertRaises(AssertionError):
                self.exercise([self.READY] * 3, {"top hit tests": [0, top], "corners": [left, right]})
            self.hit.assert_called_once_with(7, self.READY)
            self.user.PostMessageW.assert_not_called()
            self.assertEqual(self.record.call_args.kwargs["samples"], 2)

    def test_geometry_stuck_or_changing_never_enters_hit_test(self):
        moved = tuple(tuple(v + 100 for v in rect) for rect in self.READY)
        for frames in ([self.STALE] * 3, [self.READY, moved, self.READY]):
            with self.subTest(frames=frames), self.assertRaises(TimeoutError):
                self.exercise(frames, {})
            self.hit.assert_not_called()
            self.assertEqual(self.record.call_args.kwargs["samples"], 3)


if __name__ == "__main__":
    unittest.main()
