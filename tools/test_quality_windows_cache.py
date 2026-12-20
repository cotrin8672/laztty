import unittest

from windows_cargo_cache_key import build, sources


class WindowsCacheKeys(unittest.TestCase):
    def test_internal_lock_churn_is_not_a_download(self):
        p = dict(source="git+https://example.invalid/tool#abc", name="a", version="1")
        before = dict(package=[p, dict(name="ws-a", version="0.1")])
        after = dict(package=[dict(name="ws-b", version="0.2"), p])
        self.assertEqual(sources(before), sources(after))
        self.assertNotEqual(sources(before), sources(dict(package=[dict(p, source=p["source"]+"def")])))
        self.assertNotEqual(sources(before), sources(dict(package=[dict(p, checksum="different")])))

    def test_build_depends_on_resolved_features_and_profile_but_not_local_member_id(self):
        def metadata(member, feature):
            return dict(packages=[dict(id=member, source=None, name=member, version="1"),
                                  dict(id="reg:a", source="registry+example", name="a", version="1")],
                        workspace_members=[member], resolve=dict(nodes=[
                            dict(id=member, features=[], deps=[]), dict(id="reg:a", features=feature, deps=[])]))
        root = dict(workspace=dict(resolver="3"))
        key = build(metadata("a/dir", ["std"]), root)
        self.assertEqual(key, build(metadata("another/dir", ["std"]), root))
        self.assertNotEqual(key, build(metadata("a/dir", []), root))
        self.assertNotEqual(key, build(metadata("a/dir", ["std"]), dict(root, profile={"dev": {"debug": 0}})))
