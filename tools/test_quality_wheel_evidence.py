import unittest

from distribution_desktop.wheel_evidence import intermediate_offsets


class WheelEvidence(unittest.TestCase):
    def test_one_physical_gesture_must_show_two_positions_and_settle_twice(self):
        self.assertEqual(intermediate_offsets(132, 66, [132, 99, 70, 66, 66], True), [99, 70])
        self.assertEqual(intermediate_offsets(66, 132, [82, 82, 99, 128, 132, 132], True), [82, 99, 128])
        # Actual #257 one-middle-frame trace and #260 stationary trace, plus known bad motions.
        for trace, detail in [([132, 99, 99, 66, 66], "two intermediate"), ([132] * 8, "settled"),
                              ([132, 66, 66], "two intermediate"), ([99, 70, 66], "settled"),
                              ([99, 70, 80, 66, 66], "reversed"), ([140, 99, 70, 66, 66], "reversed")]:
            with self.subTest(trace=trace), self.assertRaisesRegex(ValueError, detail):
                intermediate_offsets(132, 66, trace, True)

    def test_fractional_input_must_not_animate(self):
        self.assertEqual(intermediate_offsets(66, 77, [66, 77, 77], False), [])
        with self.assertRaisesRegex(ValueError, "fractional"):
            intermediate_offsets(66, 77, [70, 77, 77], False)
