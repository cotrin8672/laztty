import unittest

from distribution_desktop.wheel_evidence import intermediate_offsets, presented_offsets


class WheelEvidence(unittest.TestCase):
    def test_one_notch_can_present_more_frames_than_screen_readback_samples(self):
        frames = {2: [132, 110, 99, 73, 66], 6: [0, 0, 0, 0, 0]}
        self.assertEqual(intermediate_offsets(132, 66, [132, 99, 66, 66], True, frames), [99])
        self.assertEqual(intermediate_offsets(66, 132, [82, 99, 128, 132, 132], True,
                         {2: [82, 99, 128, 132], 6: [0] * 4}), [82, 99, 128])

    def test_refuses_stationary_jump_reverse_cross_pane_and_fake_presents(self):
        for pixels, panes, detail in [
            ([132] * 8, {2: [132], 6: [0]}, "settled"),
            ([132, 99, 66, 66], {2: [132, 99, 66], 6: [0]}, "two intermediate presents"),
            ([132, 66, 66], {2: [132, 99, 88, 66], 6: [0]}, "visible motion"),
            ([132, 99, 66, 66], {2: [132, 90, 80, 66], 6: [0]}, "disagree"),
            ([99, 88, 66], {2: [132, 99, 88, 66], 6: [0]}, "settled"),
            ([99, 88, 95, 66, 66], {2: [132, 99, 88, 95, 66], 6: [0]}, "reversed"),
            ([132, 99, 66, 66], {2: [132, 99, 66], 6: [0, 88, 0]}, "stationary sibling"),
            ([132, 99, 66, 66], {}, "one scrolling pane"),
            ([132, 99, 66, 66], {2: [132, 99, 110, 66], 6: [0]}, "reversed"),
        ]:
            with self.subTest(pixels=pixels, panes=panes), self.assertRaisesRegex(ValueError, detail):
                intermediate_offsets(132, 66, pixels, True, panes)

    def test_fractional_input_must_not_animate_even_if_camera_misses_the_transition(self):
        self.assertEqual(intermediate_offsets(66, 77, [66, 77, 77], False, {1: [77], 2: [0]}), [])
        with self.assertRaisesRegex(ValueError, "fractional"):
            intermediate_offsets(66, 77, [77, 77], False, {1: [70, 77], 2: [0]})

    def test_parses_only_the_composed_successful_presents(self):
        log = ("TRACE laztty::wheel_present: presented history pane=4 rows=3 sub_px=5\n"
               "DEBUG drawing: wanted history pane=4 rows=9 sub_px=10\n"
               "TRACE laztty::wheel_present: presented history pane=2 rows=0 sub_px=0\n")
        self.assertEqual(presented_offsets(log, 22), {4: [71], 2: [0]})
