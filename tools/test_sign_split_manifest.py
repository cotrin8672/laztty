import base64
from copy import deepcopy
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
import sign_split_manifest as signer


class Signing(unittest.TestCase):
    def setUp(self):
        hashes = {name: sha256(name.encode()).hexdigest() for name in signer.IMAGES}
        self.body = signer.encode_runtime_manifest(hashes, split=True).encode()
        self.encoded = base64.b64encode(self.body).decode()
        self.digest = sha256(self.body).hexdigest()
        self.key = Ed25519PrivateKey.generate()
        self.pin = self.key.public_key().public_bytes_raw()
        self.seed = base64.b64encode(self.key.private_bytes_raw()).decode()
        self.env = dict(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REPOSITORY="cotrin8672/laztty",
                        GITHUB_REF="refs/heads/main", GITHUB_RUN_ATTEMPT="1", SOURCE_SHA="1"*40,
                        GITHUB_SHA="1"*40, MANIFEST_B64=self.encoded, MANIFEST_SHA256=self.digest)
        self.rule = {"name": signer.ENVIRONMENT, "id": 1, "protection_rules": [
            {"type": "required_reviewers", "reviewers": [{"type": "User", "reviewer": {"id": 7}}]}],
            "deployment_branch_policy": {"custom_branch_policies": True, "protected_branches": False}}
        self.branches = {"total_count": 1, "branch_policies": [{"name": "main", "type": "branch"}]}
        self.review = {"state": "approved", "user": {"id": 7, "type": "User"},
                       "environments": [{"id": 1, "name": signer.ENVIRONMENT}]}

    def test_exact_bytes_only(self):
        self.assertEqual(signer.checked_body(self.encoded, self.digest), self.body)
        for body in (self.body.rstrip(), self.body+b" ", self.body.replace(b"laztty-split", b"other"),
                     b'{"format":"laztty-split-v1"}', self.body.replace(b'{', b'{"x":1,')):
            with self.subTest(body=body), self.assertRaises(ValueError):
                signer.checked_body(base64.b64encode(body), sha256(body).hexdigest())
        with self.assertRaises(ValueError):
            signer.checked_body(self.encoded, "0"*64)

    def test_wrong_ref_source_event_or_rerun_stops_before_key(self):
        for name, value in (("GITHUB_EVENT_NAME", "pull_request"), ("GITHUB_REF", "refs/tags/main"),
                            ("GITHUB_SHA", "2"*40), ("GITHUB_RUN_ATTEMPT", "2")):
            with patch.dict(signer.os.environ, self.env | {name: value}, clear=True), self.assertRaises(ValueError):
                signer.main("sign")

    def test_human_approval_for_this_environment_only(self):
        signer.require_approval(self.rule, self.branches, [self.review])
        for changes in ([], [self.review | {"state": "rejected"}], [self.review | {"environments": []}],
                        [self.review | {"user": {"id": 8, "type": "User"}}],
                        [self.review | {"user": {"id": 7, "type": "Bot"}}], [self.review, self.review]):
            with self.assertRaises(ValueError):
                signer.require_approval(self.rule, self.branches, changes)
        for branch in ("*", "dev"):
            branches = deepcopy(self.branches)
            branches["branch_policies"][0]["name"] = branch
            with self.assertRaises(ValueError):
                signer.require_approval(self.rule, branches, [self.review])
        with self.assertRaises(ValueError):
            signer.require_approval(self.rule | {"protection_rules": []}, self.branches, [self.review])

    def test_stage_entry_points(self):
        from contextlib import chdir

        with TemporaryDirectory() as tmp, chdir(tmp), patch.dict(signer.os.environ, self.env | {
            "GITHUB_STEP_SUMMARY": "summary", "GITHUB_RUN_ID": "234", "LAZTTY_MANIFEST_SEED_B64": self.seed,
        }, clear=True), patch.object(signer, "production_keys", return_value=[self.pin]):
            signer.main("request")
            self.assertIn(self.digest, Path("summary").read_text())
            with patch.object(signer, "api", side_effect=[self.rule, self.branches, [self.review]]):
                signer.main("approval")
            signer.main("sign")
            self.key.public_key().verify(Path("laztty-runtime.sig").read_bytes(), self.body)

    def test_unpinned_or_missing_key(self):
        with self.assertRaises(ValueError):
            signer.sign(self.body, self.seed, [b'x'*32])
        with self.assertRaises(ValueError):
            signer.sign(self.body, "", [self.pin])
