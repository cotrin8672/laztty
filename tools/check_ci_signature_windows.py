"""Hosted Windows fixture: do not register keys, publish, or stage any real releases."""
from base64 import b64encode
from hashlib import sha256
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from build_split_fixture_windows import build_environment, cargo_image, scoop_smoke
from build_windows import stage_distribution
from sign_split_manifest import checked_body, sign
import stage_split_release as release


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
        stage_distribution(cargo_image("laztty", "client", "8.3", env), "x64", stage, write_runtime_manifest=False)
        (stage / release.SPLIT_SERVER).write_bytes(cargo_image("laztty-server", "server-bin", "8.3", env))
        body = release.runtime_body(lambda name: (stage / name).read_bytes())
        (stage / release.RUNTIME_MANIFEST).write_bytes(body)
        signature = root / release.RUNTIME_SIGNATURE
        approved = checked_body(b64encode(body), sha256(body).hexdigest())
        signature.write_bytes(sign(approved, b64encode(key.private_bytes_raw()), pins))
        digest = release.assemble(stage, signature, candidate, "1.0.0", pins)
        release.verify(candidate, "1.0.0", digest, pins)
        scoop_smoke(candidate / release.ARCHIVE)
        print("Fixture signature, split ZIP, pinned-key verification and installed Scoop shim passed.")


if __name__ == "__main__":
    main()
