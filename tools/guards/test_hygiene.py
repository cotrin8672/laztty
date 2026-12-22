import unittest

from hygiene import violations


class HygieneTests(unittest.TestCase):
    def test_local_references(self):
        for prefix in (b'C:/', rb'D:\\', b'C%3A%5C'):
            errors = list(violations('example.md', b'example\n' + prefix + b'Users/alice'))
            self.assertEqual(len(errors), 1)
            self.assertIn('example.md:2:', errors[0])
        uuid = b'12345678-1234-1234-1234-123456789abc'
        for ref in (b'pcrunner-' + b'workspace', b'.pi/' + b'agent/sessions/log', b'agent session id: ' + uuid):
            self.assertTrue(list(violations('notes.txt', ref)))
        self.assertTrue(list(violations('tmp/agent-handoff.md', b'')))
        self.assertFalse(list(violations('handoff.rs', b'C:/Cases/Test ' + uuid)))

    def test_direct_transmute_and_aliases(self):
        for call in (b'core::mem::transmute(v)', b'use std::mem::transmute as cast;'):
            self.assertTrue(list(violations('source.rs', call)))
            self.assertFalse(list(violations('source.rs', b'// ' + call)))

    def test_lint_boundaries(self):
        for attr in (b'#![allow(unsafe_code)]', b'#[expect(unsafe_op_in_unsafe_fn)]',
                     b'#[cfg_attr(windows, allow(\n clippy :: disallowed_methods))]'):
            self.assertTrue(list(violations('src/lib.rs', attr)))
            self.assertFalse(list(violations('src/lib.rs', b'/* ' + attr + b' */')))
        path = 'crates/terminal-core/src/interrupt.rs'
        allowed = b'#[allow(unsafe_code)] fn stop() {}'
        self.assertFalse(list(violations(path, allowed)))
        self.assertTrue(list(violations(path, allowed.replace(b'stop', b'other'))))
        self.assertTrue(list(violations(path, allowed * 2)))

    def test_disallowed_method_groups(self):
        for attr in (b'#![allow(clippy::all)]', b'#[expect(clippy :: all)]',
                     b'#[cfg_attr(windows, allow(clippy::style))]',
                     b'#[cfg_attr(windows, cfg_attr(debug_assertions, expect(clippy :: style)))]'):
            with self.subTest(attr=attr):
                self.assertTrue(list(violations('src/lib.rs', attr)))
