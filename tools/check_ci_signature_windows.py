"""Hosted Windows fixture: do not register keys, publish, or stage any real releases."""
from base64 import b64encode
from hashlib import sha256
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from build_split_fixture_windows import build_environment, cargo_image
from build_windows import stage_distribution
from check_public_scoop_rollout_windows import test as scoop_rollout
from release_candidate import check as check_candidate
from sign_split_manifest import checked_body, sign
import stage_split_release as release


# Newer than the public release the Scoop rollout updates from.
VERSION = "0.7.0"


def main():
    if os.name != "nt" or os.environ.get("GITHUB_ACTIONS") != "true":
        raise ValueError("requires an isolated hosted Windows job")
    key = Ed25519PrivateKey.generate()
    pins = (key.public_key().public_bytes_raw(),)
    env = build_environment(pins[0].hex())
    with TemporaryDirectory() as temp:
        root = Path(temp)
        stage = root / "unsigned"
        candidate = root / "fixture"
        stage_distribution(cargo_image("laztty", "client", "8.3", env), "x64", stage, env)
        (stage / release.SPLIT_SERVER).write_bytes(cargo_image("laztty-server", "server-bin", "8.3", env))
        body = release.runtime_body(lambda name: (stage / name).read_bytes())
        (stage / release.RUNTIME_MANIFEST).write_bytes(body)
        signature = root / release.RUNTIME_SIGNATURE
        approved = checked_body(b64encode(body), sha256(body).hexdigest())
        signature.write_bytes(sign(approved, b64encode(key.private_bytes_raw()), pins))
        digest = release.assemble(stage, signature, candidate, VERSION, pins)
        # The release workflow runs this same check on the draft assets.
        check_candidate(candidate, VERSION, digest, pins, scoop_rollout)
        print("Fixture signature and isolated Scoop 0.6.0 to candidate update, rollback and clean install passed.")


if __name__ == "__main__":
    main()
