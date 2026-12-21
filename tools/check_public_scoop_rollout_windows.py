"""Exercise the public 0.4 → 0.5 or 0.5 → split fixture with a disposable Scoop bucket."""

import hashlib
from contextlib import contextmanager
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory, gettempdir
from threading import Thread
from urllib.request import urlopen
from zipfile import ZipFile

from release_version import release_layout
from package_windows import RUNTIME_MANIFEST, RUNTIME_SIGNATURE, SPLIT_SERVER, X64_BINARIES, render_manifest


ROOT = Path(__file__).resolve().parents[1]
SCOOP_ROOT = ROOT / "target/scoop"
ARCHIVE_SHA256 = "0316daa57c2d8be6c2ffd868c70819f9b9a102bf45d1ea47c8c94313b249a92c"
MANIFEST_SHA256 = "61904bc3658f2b0a701344b378b3965c8b19be4efbeeb52c59fcd2f460ad5f74"
MONO_05_ARCHIVE_SHA256 = "d22b041d24443be4d6514426caa46af403c392e14614b5d45c2b7a6cdf1bad73"
MONO_05_MANIFEST_SHA256 = "54d0fb99f8011ed12686dbf919a98fa8287d6f4f4caa5f79f4fa9b6a82b1318f"
ARCHIVE = "laztty-windows-x64.zip"
VIEWER_RELEASE = "0.4.0"
CANDIDATE_VERSION = "0.5.0"
SCOOP_REV = "e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f"
BASE = "https://github.com/cotrin8672/laztty/releases/download/v"


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def download(url, path, expected):
    with urlopen(url, timeout=60) as response, path.open("xb") as dest:
        shutil.copyfileobj(response, dest)
    require(sha(path) == expected, f"Official release asset digest mismatch: {path.name}")


@contextmanager
def serve(path):
    handler = partial(SimpleHTTPRequestHandler, directory=str(path))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


def isolated_env():
    # The package's help command must not read or write the operator's normal laztty config.
    profile = SCOOP_ROOT / "test-profile"
    home_paths = {"APPDATA": profile / "Roaming", "LOCALAPPDATA": profile / "Local",
                  "USERPROFILE": profile, "HOME": profile, "XDG_CONFIG_HOME": SCOOP_ROOT / "config"}
    for path in home_paths.values():
        path.mkdir(parents=True, exist_ok=True)
    return dict(os.environ, **{key: str(path) for key, path in home_paths.items()},
                SCOOP=str(SCOOP_ROOT), SCOOP_GLOBAL=str(SCOOP_ROOT / "global"),
                SCOOP_CACHE=str(SCOOP_ROOT / "cache"))


def scoop_command(*args):
    script = SCOOP_ROOT / "apps/scoop/current/bin/scoop.ps1"
    require(script.is_file() and script.resolve() == script, "Expected pinned isolated Scoop checkout")
    env = isolated_env()
    subprocess.run(["pwsh", "-NoProfile", "-File", str(ROOT / "tools/run_isolated_scoop.ps1"),
                    str(script), *args], env=env, check=True)


def install_manifest(manifest, uri, target):
    manifest["architecture"]["64bit"]["url"] = uri
    target.write_text(json.dumps(manifest), encoding="utf-8")


def verify_phase(archives, phase, version, expected):
    old = version == VIEWER_RELEASE
    split = release_layout(version) == "split"
    installed = SCOOP_ROOT / "apps/laztty/current"
    shims = SCOOP_ROOT / "shims"
    require(installed.resolve(strict=True).name == version, f"{phase}: wrong current version")
    binary = shims / "laztty.exe"
    require(binary.is_file() and not any(shims.glob("laztty-server.*")),
            f"{phase}: invalid public shims")
    shortcut = SCOOP_ROOT / "start-menu/laztty.lnk"
    require(shortcut.is_file(), f"{phase}: missing Start menu shortcut")
    require((shims / "laztty-view.exe").is_file() == old, f"{phase}: wrong viewer shim state")
    with ZipFile(archives) as zipfile:
        for member in zipfile.infolist():
            if not member.is_dir():
                with zipfile.open(member) as src:
                    require(sha(installed / member.filename) == hashlib.file_digest(src, "sha256").hexdigest(),
                            f"{phase}: installed bytes differ: {member.filename}")
    if not old:
        require(not (installed / "laztty-view.exe").exists() and (installed / SPLIT_SERVER).is_file() == split
                and (installed / RUNTIME_SIGNATURE).is_file() == split,
                f"{phase}: wrong installed package layout")
        runtime = json.loads((installed / RUNTIME_MANIFEST).read_bytes())
        images = (*X64_BINARIES, SPLIT_SERVER) if split else X64_BINARIES
        identity = {name: sha(installed / name) for name in images}
        if split:
            identity["format"] = "laztty-split-v1"
        require(runtime == identity, f"{phase}: installed runtime manifest does not match its images")
    commands = [[binary], [shims / "laztty-view.exe"]] if old else [[binary], [binary, "test"]]
    if expected == MONO_05_ARCHIVE_SHA256:  # Only the pinned public 0.5 includes this retired CLI.
        commands.append([binary, "view"])
    for command in commands:
        help = subprocess.run([*command, "--help"], capture_output=True, check=True, env=isolated_env())
        require(b"--help" in help.stdout, f"{phase}: CLI help failed for {command}")
        if split:
            expected_cli = " ".join(["laztty", *command[1:]]).encode()
            require(expected_cli in help.stdout, f"{phase}: wrong CLI entry point for {command}")
    require(sha(archives) == expected, f"{phase}: mutated archive")
    print(json.dumps({"phase": phase, "version": version, "archive_sha256": expected,
                      "installed_client_sha256": sha(installed / "laztty.exe"),
                      "viewer_shim": old, "split_server": split, "public_help": True, "gui_pty_checked": False}), flush=True)


def git(repo, *args):
    subprocess.run(["git", "-C", str(repo), *args], check=True)


def candidate_manifest(candidate):
    metadata = json.loads(candidate.with_name("laztty.json").read_bytes())
    version = metadata["version"]
    require(version == CANDIDATE_VERSION or re.fullmatch(r"0\.0\.0-ci\.[0-9]+", version),
            "Expected a normal release-build artifact, not a split fixture or other release")
    digest = sha(candidate)
    expected = {"url": f"{BASE}{version}/{ARCHIVE}", "hash": digest}
    require(candidate.name == ARCHIVE and metadata["bin"] == ["laztty.exe"]
            and metadata["architecture"]["64bit"] == expected, "Wrong candidate ZIP or manifest")
    # The release pipeline puts the version in the external Scoop manifest, not in the ZIP.
    print(json.dumps({"source_manifest_version": version, "tested_version": CANDIDATE_VERSION,
                      "archive_sha256": digest}), flush=True)
    return render_manifest(metadata, version=CANDIDATE_VERSION, archive_name=ARCHIVE,
                           download_base=BASE+CANDIDATE_VERSION, digest=digest)


def test(candidate, isolated_local=False, *, split=False):
    require(os.name == "nt", "Windows is required")
    hosted = os.getenv("GITHUB_ACTIONS") == "true" and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted"
    if not hosted:
        require(isolated_local and ROOT.is_relative_to(Path(gettempdir()).resolve()) and ROOT != Path(gettempdir()).resolve(),
                "Use a fresh checkout inside TEMP and pass --isolated-local")
    require(SCOOP_ROOT.resolve() == SCOOP_ROOT and
            not any((SCOOP_ROOT / path).exists() for path in ("apps/laztty", "shims", "buckets", "config")),
            "Refusing to alter an existing Scoop root")
    checkout = SCOOP_ROOT / "apps/scoop/current"
    rev = subprocess.check_output(["git", "-C", str(checkout), "rev-parse", "HEAD"], text=True).strip()
    require(rev == SCOOP_REV, "Isolated Scoop checkout must be pinned")
    # The split caller already verified the candidate signature, ZIP and manifest
    # with its ephemeral key. Only the disposable bucket rewrites the download URL.
    if split:
        next_manifest = json.loads(candidate.with_name("laztty.json").read_bytes())
        require(release_layout(next_manifest["version"]) == "split" and next_manifest["bin"] == ["laztty.exe"]
                and next_manifest["architecture"]["64bit"]["hash"] == sha(candidate),
                "Expected the exact verified split fixture")
        prior, prior_hash, manifest_hash = CANDIDATE_VERSION, MONO_05_ARCHIVE_SHA256, MONO_05_MANIFEST_SHA256
    else:
        next_manifest = candidate_manifest(candidate)
        prior, prior_hash, manifest_hash = VIEWER_RELEASE, ARCHIVE_SHA256, MANIFEST_SHA256
    version = next_manifest["version"]
    candidate_hash = next_manifest["architecture"]["64bit"]["hash"]
    for path in ("shims", "buckets"):
        (SCOOP_ROOT / path).mkdir(exist_ok=True)
    require(not (SCOOP_ROOT / "apps/laztty").exists(), "Scoop root was not fresh")
    with TemporaryDirectory(prefix="laztty-scoop-") as folder:
        root = Path(folder)
        old_file = root / f"v{prior}" / ARCHIVE
        old_file.parent.mkdir()
        download(f"{BASE}{prior}/{ARCHIVE}", old_file, prior_hash)
        old_metadata = old_file.with_name("laztty.json")
        download(f"{BASE}{prior}/{old_metadata.name}", old_metadata, manifest_hash)
        previous = json.loads(old_metadata.read_bytes())
        prior_shims = ["laztty.exe", "laztty-view.exe"] if prior == VIEWER_RELEASE else ["laztty.exe"]
        require(previous["version"] == prior and previous["bin"] == prior_shims
                and previous["architecture"]["64bit"]["hash"] == prior_hash, "Wrong public release metadata")
        new_file = root / "candidate" / ARCHIVE
        new_file.parent.mkdir()
        shutil.copyfile(candidate, new_file)
        require(sha(new_file) == candidate_hash, "Candidate copy changed")
        remote = root / "test-bucket"
        remote.mkdir()
        published = remote / "bucket/laztty.json"
        published.parent.mkdir()
        with serve(root) as uri:
            install_manifest(previous, f"{uri}/v{prior}/{ARCHIVE}", published)
            git(remote, "init", "--initial-branch=main")
            git(remote, "add", "bucket/laztty.json")
            git(remote, "-c", "user.name=Scoop test", "-c", "user.email=scoop-test@example.invalid",
                "commit", "-m", f"Pin untouched public {prior}")
            scoop_command("bucket", "add", "laztty", remote.as_uri())
            scoop_command("install", "--no-update-scoop", "laztty/laztty")
            verify_phase(old_file, "public old install", prior, prior_hash)
            install_manifest(next_manifest, f"{uri}/candidate/{ARCHIVE}", published)
            git(remote, "add", "bucket/laztty.json")
            git(remote, "-c", "user.name=Scoop test", "-c", "user.email=scoop-test@example.invalid",
                "commit", "-m", f"Offer {version} candidate")
            # Refresh only the local test bucket; keep the Scoop runtime pinned.
            git(SCOOP_ROOT / "buckets/laztty", "pull", "--ff-only")
            # Equivalent to the timestamp set by Scoop's bucket update.
            from datetime import datetime
            scoop_command("config", "LAST_UPDATE", datetime.now().isoformat())
            scoop_command("update", "laztty")
            verify_phase(new_file, "update", version, candidate_hash)
            scoop_command("reset", f"laztty@{prior}")
            verify_phase(old_file, "rollback", prior, prior_hash)
            scoop_command("uninstall", "laztty")
            require(not (SCOOP_ROOT / "apps/laztty").exists(), "Old installation was not removed")
            scoop_command("install", "--no-update-scoop", "laztty/laztty")
            verify_phase(new_file, "clean install", version, candidate_hash)


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--isolated-local", action="store_true", help="fresh disposable checkout under TEMP")
    args = parser.parse_args()
    test(args.candidate.resolve(strict=True), args.isolated_local)
