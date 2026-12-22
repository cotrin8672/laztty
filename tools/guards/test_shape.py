import unittest

from shape import folders, product_lines, severity


class ShapeTests(unittest.TestCase):
    def test_thresholds_and_decreasing_baseline(self):
        for soft, hard in ((800, 1500), (40, 60)):
            for before, now, result in [(0, soft, None), (0, soft + 1, 'warning'),
                                        (0, hard, 'error'), (hard, hard, None),
                                        (hard, hard - 1, None), (hard - 1, hard, 'error'),
                                        (soft + 1, soft + 2, 'error')]:
                self.assertEqual(severity(before, now, soft, hard), result)
        self.assertEqual(folders(['tools/a', 'tools/guards/b']), {'tools': 1, 'tools/guards': 1})

    def test_inline_tests_do_not_hide_subsequent_product_code(self):
        self.assertEqual(product_lines('''struct A {
    #[cfg(test)]
    debug: bool,
    live: bool,
}
#[cfg(test)]
mod tests {
    fn f() { println!("}"); }
}
#[test]
fn case() {}
fn live() {}
'''), 4)
