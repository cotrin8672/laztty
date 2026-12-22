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
