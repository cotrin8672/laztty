"""Check an assembled split candidate before it is published.

The release workflow runs this against the exact assets of the draft release
with the production keys; the hosted signing fixture runs the same code with an
ephemeral key, so a dry run exercises every step but the real signature.
"""
import argparse
import json
from pathlib import Path
import sys

from check_scoop_release import reconcile
import stage_split_release as release

REPOSITORY = "cotrin8672/laztty"


def reconcile_candidate(candidate, version, digest, repository=REPOSITORY):
    """Require Scoop's checkver result for this version to equal the candidate manifest."""
    manifest = candidate / "laztty.json"
    published = json.loads(manifest.read_text(encoding="utf-8"))
    local = json.loads(release.DEFAULT_MANIFEST.read_text(encoding="utf-8"))
    # Scoop checkver updates the version, URL and hash but leaves the old launchers.
    local["version"] = version
    url = local["autoupdate"]["architecture"]["64bit"]["url"].replace("$version", version)
    local["architecture"]["64bit"].update(url=url, hash=digest)
    reconciled = reconcile(local, published, candidate / release.ARCHIVE, repository)
    if reconciled != published or reconciled["bin"] != ["laztty.exe"]:
        raise ValueError("Scoop reconciliation changed the published split manifest")
    return reconciled


def check(candidate, version, digest, keys, rollout):
    """Verify signature and layout, then try Scoop's install, update and rollback."""
    release.verify(candidate, version, digest, keys)
    if "-" in version:
        return False  # A prerelease never reaches the Scoop bucket.
    reconcile_candidate(candidate, version, digest)
    rollout(candidate / release.ARCHIVE)
    return True


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("version")
    parser.add_argument("sha256")
    args = parser.parse_args(argv)
    from check_public_scoop_rollout_windows import test as rollout

    try:
        scoop = check(args.candidate, args.version, args.sha256, release.production_keys(), rollout)
    except (OSError, ValueError, RuntimeError) as error:
        parser.error(str(error))
    done = "signature, Scoop manifest, update from 0.6.0, rollback and clean install" if scoop else "signature and layout"
    print(f"v{args.version} {args.sha256}: {done} passed.")


if __name__ == "__main__":
    main(sys.argv[1:])
