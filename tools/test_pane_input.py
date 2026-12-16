"""Focused checks for pane input harness frame observations (no desktop)."""

import importlib.util
import sys
import unittest


HAS_WINDOWS_DEPS = sys.platform == "win32" and all(
    importlib.util.find_spec(name) for name in ("PIL", "psutil")
)


@unittest.skipUnless(HAS_WINDOWS_DEPS, "requires Windows with Pillow and psutil")
class VisibleActiveTests(unittest.TestCase):
    def frame(self, *active):
        from distribution_desktop import pane_input
        from PIL import Image

        frame = Image.new("RGB", (100, 20), (23, 40, 63))
        for pane in active:
            offset = 2 if pane == "left" else 52
            for x in range(offset, offset + 4):
                for y in range(2, 6):
                    frame.putpixel((x, y), pane_input.COLORS[pane])
        return pane_input.visible_active(frame)

    def test_single_undimmed_marker_identifies_focus(self):
        self.assertEqual(self.frame("left"), "left")
        self.assertEqual(self.frame("right"), "right")

    def test_both_or_neither_marker_is_not_ready(self):
        self.assertIsNone(self.frame())
        self.assertIsNone(self.frame("left", "right"))

    def test_marker_in_the_wrong_half_is_rejected(self):
        from distribution_desktop import pane_input
        from PIL import Image

        frame = Image.new("RGB", (100, 20), (23, 40, 63))
        for x in range(2, 6):
            for y in range(2, 6):
                frame.putpixel((x, y), pane_input.COLORS["right"])
        self.assertIsNone(pane_input.visible_active(frame))


if __name__ == "__main__":
    unittest.main()
