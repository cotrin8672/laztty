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
                     b'#[cfg_attr(windows, cfg_attr(debug_assertions, expect(clippy :: style)))]',
                     b'#[allow(clippy::restriction)]',
                     b'#![expect(clippy :: restriction)]'):
            with self.subTest(attr=attr):
                self.assertTrue(list(violations('src/lib.rs', attr)))

    def test_char_literals_and_lifetimes(self):
        for literal in (b"'\"'", b"b'\"'"):
            source = b'let q = ' + literal + b'; #[allow(clippy::disallowed_methods)] fn f() {} let s = "x";'
            clean = b'let q = ' + literal + b'; let s = "#[allow(clippy::disallowed_methods)]";'
            with self.subTest(literal=literal):
                self.assertTrue(list(violations('src/lib.rs', source)))
                self.assertFalse(list(violations('src/lib.rs', clean)))
        with_lifetime = b"fn f<'a>(s: &'a str) { let _ = \"ok\"; } #[allow(unsafe_code)] fn g() {}"
        self.assertTrue(list(violations('src/lib.rs', with_lifetime)))
        clean_lifetime = b"fn f<'a>(s: &'a str) { let _ = \"#[allow(unsafe_code)]\"; } fn g() {}"
        self.assertFalse(list(violations('src/lib.rs', clean_lifetime)))
