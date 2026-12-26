"""Gate and drive the tag-triggered Windows release.

A release starts only from a `v*` tag on the current tip of `main` whose version
matches the `laztty` package version and has release notes. Signing reuses the
human-approved `sign-split-manifest.yml` workflow on `main`; this module only
dispatches it, finds that exact run and waits for its signature.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import tomllib

from release_version import release_layout

ROOT = Path(__file__).resolve().parents[1]
PACKAGE = ROOT / "crates/laztty/Cargo.toml"
SIGNER = "sign-split-manifest.yml"
SIGNATURE_ARTIFACT = "detached-runtime-signature"


def tag_version(ref):
    """Return the release version named by a pushed `refs/tags/v<version>` ref."""
    prefix = "refs/tags/v"
    if not ref.startswith(prefix):
        raise ValueError(f"not a release tag: {ref!r}")
    version = ref[len(prefix):]
    if release_layout(version) != "split":
        raise ValueError("tag-triggered releases build the split package (0.6.0 or later)")
    return version


def package_version(text):
    package = tomllib.loads(text).get("package", {})
    if package.get("name") != "laztty" or not isinstance(package.get("version"), str):
        raise ValueError("crates/laztty/Cargo.toml does not declare the laztty package version")
    return package["version"]


def gate(ref, sha, main_sha, package, notes):
    """Decide whether this tag push may release, and whether it is a prerelease."""
    version = tag_version(ref)
    if not re.fullmatch(r"[0-9a-f]{40}", sha) or sha != main_sha:
        raise ValueError("the release tag must point at the current tip of main")
    if package != version:
        raise ValueError(f"tag v{version} does not match the laztty package version {package}")
    if not notes:
        raise ValueError(f"docs/releases/{version}.md is required before tagging")
    return version, "-" in version


def signer_run(runs, jobs_of, digest, since):
    """Pick the one signer run dispatched for this manifest digest after `since`."""
    matches = []
    for run in runs:
        if run["event"] != "workflow_dispatch" or run["head_branch"] != "main" or run["created_at"] < since:
            continue
        if any(job["name"] == f"Sign {digest} from {run['head_sha']}" for job in jobs_of(run["id"])):
            matches.append(run)
    if len(matches) > 1:
        raise ValueError("more than one signer run claims this manifest")
    return matches[0] if matches else None


def signer_state(run, sha):
    """Return 'wait', 'done', or raise when the signer run cannot sign this release."""
    if run["head_sha"] != sha:
        raise ValueError("the signer ran on another main commit")
    if run["status"] != "completed":
        return "wait"
    if run["conclusion"] != "success":
        raise ValueError(f"the signer run ended as {run['conclusion']}")
    return "done"


def gh(*args, input=None):
    result = subprocess.run(["gh", *args], check=True, capture_output=True, text=True, input=input)
    return result.stdout


def api(path):
    return json.loads(gh("api", f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"))


def output(**values):
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as stream:
        for key, value in values.items():
            print(f"{key}={value}", file=stream)


def run_gate():
    e = os.environ
    if e["GITHUB_EVENT_NAME"] != "push" or e["GITHUB_REPOSITORY"] != "cotrin8672/laztty":
        raise ValueError("requires a tag push to cotrin8672/laztty")
    main_sha = subprocess.check_output(["git", "rev-parse", "refs/remotes/origin/main"], text=True).strip()
    version = tag_version(e["GITHUB_REF"])
    notes = (ROOT / f"docs/releases/{version}.md").is_file()
    version, prerelease = gate(e["GITHUB_REF"], e["GITHUB_SHA"], main_sha,
                               package_version(PACKAGE.read_text(encoding="utf-8")), notes)
    output(version=version, prerelease=str(prerelease).lower())


def request_signature(stage, out, timeout):
    e = os.environ
    body = (stage / "laztty-runtime.json").read_bytes()
    from base64 import b64encode
    from hashlib import sha256

    digest = sha256(body).hexdigest()
    since = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 5))
    gh("workflow", "run", SIGNER, "-R", e["GITHUB_REPOSITORY"], "--ref", "main",
       "-f", f"source_sha={e['GITHUB_SHA']}", "-f", f"manifest_sha256={digest}",
       "-f", f"manifest_b64={b64encode(body).decode()}")
    with Path(e["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary:
        print(f"Requested a signature for `{digest}` from main `{e['GITHUB_SHA']}`. "
              "Approve the `laztty-release-signing` deployment in that run.", file=summary)
    deadline = time.monotonic() + timeout
    run = None
    while time.monotonic() < deadline:
        if run is None:
            runs = api(f"actions/workflows/{SIGNER}/runs?event=workflow_dispatch&branch=main&per_page=20")
            run = signer_run(runs["workflow_runs"],
                             lambda run_id: api(f"actions/runs/{run_id}/jobs")["jobs"], digest, since)
            if run is not None:
                print(f"Signer run: {run['html_url']}", flush=True)
        else:
            run = api(f"actions/runs/{run['id']}")
            if signer_state(run, e["GITHUB_SHA"]) == "done":
                gh("run", "download", str(run["id"]), "-R", e["GITHUB_REPOSITORY"],
                   "-n", SIGNATURE_ARTIFACT, "-D", str(out))
                if (out / "laztty-runtime.sig").stat().st_size != 64:
                    raise ValueError("unexpected detached signature size")
                return
        time.sleep(20)
    raise ValueError("timed out waiting for the approved signature")


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("gate")
    signing = commands.add_parser("sign")
    signing.add_argument("stage", type=Path)
    signing.add_argument("out", type=Path)
    signing.add_argument("--timeout", type=int, default=5 * 3600)
    args = parser.parse_args(argv)
    try:
        if args.command == "gate":
            run_gate()
        else:
            request_signature(args.stage, args.out, args.timeout)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main(sys.argv[1:])
