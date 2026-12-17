import unittest

from check_split_windows import CLIENT, SERVER, SHARED, check_graph, check_imports


class RoleChecks(unittest.TestCase):
    def test_guard_rejects_unified_or_incomplete_graphs(self):
        for role, own, wrong in (("client", CLIENT, SERVER), ("server-bin", SERVER, CLIENT)):
            check_graph(role, own | SHARED)
            for dep in wrong:
                with self.assertRaises(ValueError):
                    check_graph(role, own | SHARED | {dep})
            with self.assertRaises(ValueError):
                check_graph(role, SHARED)

    def test_direct_imports_must_parse_and_exclude_opposite_role(self):
        good = "Image has the following dependencies:\n    KERNEL32.dll\r\n   user32.DLL\n"
        for role, bad in (("client", "ConPTY.dll"), ("server-bin", "WebView2Loader.dll")):
            self.assertEqual(check_imports(role, good), ["kernel32.dll", "user32.dll"])
            for output in ("No DLL list", good + "  " + bad + "\n"):
                with self.assertRaises(ValueError):
                    check_imports(role, output)
