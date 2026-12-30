from copy import deepcopy
import json
from pathlib import Path
import unittest

from check_split_windows import CLIENT, SERVER, SHARED, check_graph, check_imports
from windows_split_build import ROLES, split_artifact, split_options


class RoleChecks(unittest.TestCase):
    def test_guard_rejects_unified_or_incomplete_graphs(self):
        for role, own, wrong in (("client", CLIENT, SERVER), ("server-bin", SERVER, CLIENT)):
            check_graph(role, own | SHARED)
            for dep in wrong | {"webview2-com", "cef", "cef-dll-sys"}:
                with self.assertRaises(ValueError):
                    check_graph(role, own | SHARED | {dep})
            with self.assertRaises(ValueError):
                check_graph(role, SHARED)

    def test_direct_imports_must_parse_and_exclude_opposite_role(self):
        good = "Image has the following dependencies:\n    KERNEL32.dll\r\n   user32.DLL\n"
        for role, bad in (("client", "ConPTY.dll"), ("server-bin", "WebView2Loader.dll")):
            self.assertEqual(check_imports(role, good), ["kernel32.dll", "user32.dll"])
            for output in ("No DLL list", good + "  " + bad + "\n", good + "    libcef.dll\n"):
                with self.assertRaises(ValueError):
                    check_imports(role, output)

    def test_cargo_uses_exact_role_target_features_and_profile(self):
        for role, (name, features) in ROLES.items():
            options = split_options(role)
            self.assertIn("--no-default-features", options)
            self.assertEqual(options[options.index("--features") + 1], role)
            for debug in (False, True):
                role_artifact = {
                    "executable": f"target/{name}.exe", "target": {"name": name, "kind": ["bin"]},
                    "features": sorted(features), "profile": {"test": False, "debug_assertions": debug},
                }
                other_build = {"target": {"name": "dependency"}, "executable": None}
                raw = json.dumps(other_build) + "\n" + json.dumps(role_artifact)
                self.assertEqual(split_artifact(raw, role, debug_assertions=debug),
                                 Path(f"target/{name}.exe"))
                with self.assertRaises(ValueError):
                    split_artifact(raw, role, debug_assertions=not debug)
                with self.assertRaises(ValueError):
                    split_artifact(f"{raw}\n{json.dumps(role_artifact)}", role, debug_assertions=debug)
                for key, value in (
                    ("executable", "target/wrong.exe"), ("target", {"name": name, "kind": ["example"]}),
                    ("features", ["default", *features]), ("profile", {"test": True, "debug_assertions": debug}),
                ):
                    with self.subTest(role=role, debug=debug, key=key):
                        changed = deepcopy(role_artifact)
                        changed[key] = value
                        with self.assertRaises(ValueError):
                            split_artifact(json.dumps(changed), role, debug_assertions=debug)
