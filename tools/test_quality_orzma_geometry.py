"""Regression cases from the standard-user Logon / SSH Orzma smoke."""

import unittest

from distribution_desktop.orzma_geometry import complete_placements


class ProjectionTests(unittest.TestCase):
    def test_waits_for_completed_unicode_frame_not_first_pixel(self):
        marker = (244, 14, 280, 36)
        first = (280, 58, 281, 59)
        full = (280, 58, 316, 102)
        cells = (4, 2, 4, 2)
        for bad in (first, None, (281, 58, 317, 102), (280, 59, 316, 103),
                    (280, 58, 316, 101), (280, 58, 315, 102)):
            with self.subTest(bad=bad):
                self.assertIsNone(complete_placements({"owner": (marker, bad)}, cells))
                self.assertIsNone(complete_placements({"owner": (marker, full), "guest": (marker, bad)}, cells))
        samples = {key: (marker, full) for key in ("owner", "guest")}
        self.assertEqual(complete_placements(samples, cells), {"owner": full, "guest": full})

    def test_projection_uses_each_client_grid_and_requires_overall_agreement(self):
        cells = (3, 3, 22, 7)
        full = (40, 65, 260, 205)
        sample = ((10, 5, 50, 25), full)
        self.assertEqual(complete_placements({"owner": sample}, cells), {"owner": full})
        for marker in (None, (10, 5, 11, 6), (10, 5, 10, 25), (10, 5, 50, 5)):
            self.assertIsNone(complete_placements({"owner": (marker, full)}, cells))
        shifted = ((11, 5, 51, 25), (41, 65, 261, 205))
        self.assertIsNone(complete_placements({"owner": sample, "guest": shifted}, cells))
