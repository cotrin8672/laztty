"""Scoop's public 0.4.0 → test-signed split ZIP → 0.4.0 packaging smoke, hosted only."""

import hashlib
from contextlib import contextmanager
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from urllib.request import urlopen
from zipfile import ZipFile

from build_split_fixture_windows import PAIR_FILES, verify_installed


ROOT = Path(__file__).resolve().parents[1]
SCOOP_ROOT = ROOT / "target/scoop"
ARCHIVE_SHA256 = "0316daa57c2d8be6c2ffd868c70819f9b9a102bf45d1ea47c8c94313b249a92c"
MANIFEST_SHA256 = "61904bc3658f2b0a701344b378b3965c8b19be4efbeeb52c59fcd2f460ad5f74"
RELEASE = "https://github.com/cotrin8672/laztty/releases/download/v0.4.0/"
ARCHIVE = "laztty-windows-x64.zip"
CANDIDATE_VERSION = "1.0.0"  # Isolated bucket only, never released.
OLD_IMAGES = ("laztty.exe", "laztty-view.exe", "conpty.dll", "OpenConsole.exe")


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


def scoop_command(*args):
    script = SCOOP_ROOT / "apps/scoop/current/bin/scoop.ps1"
    require(script.is_file() and script.resolve() == script, "Expected pinned isolated Scoop checkout")
    env = dict(os.environ, SCOOP=str(SCOOP_ROOT), SCOOP_GLOBAL=str(SCOOP_ROOT / "global"),
               SCOOP_CACHE=str(SCOOP_ROOT / "cache"), XDG_CONFIG_HOME=str(SCOOP_ROOT / "config"))
    subprocess.run(["pwsh", "-NoProfile", "-File", str(ROOT / "tools/run_isolated_scoop.ps1"),
                    str(script), *args], env=env, check=True)


def install_manifest(manifest, uri, target):
    manifest["architecture"]["64bit"]["url"] = uri
    target.write_text(json.dumps(manifest), encoding="utf-8")


def verify_phase(archives, phase, version, expected, old):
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
        for name in OLD_IMAGES if old else PAIR_FILES:
            require((installed / name).read_bytes() == zipfile.read(name),
                    f"{phase}: installed entry does not match the ZIP: {name}")
    if not old:
        require(not (installed / "laztty-view.exe").exists(), "Split ZIP retained retired viewer")
        verify_installed(archives, installed, shims)
    for entry in ([binary, shims / "laztty-view.exe"] if old else [binary]):
        help = subprocess.run([str(entry), "--help"], capture_output=True, check=True)
        require(b"--help" in help.stdout, f"{phase}: wrong CLI help from {entry.name}")
    require(sha(archives) == expected, f"{phase}: mutated archive")
    print(json.dumps({"phase": phase, "version": version, "archive_sha256": expected,
                      "installed_client_sha256": sha(installed / "laztty.exe"),
                      "viewer_shim": old, "public_help": True, "gui_pty_checked": False}), flush=True)


def git(repo, *args):
    subprocess.run(["git", "-C", str(repo), *args], check=True)


def test(candidate):
    require(os.name == "nt" and os.getenv("GITHUB_ACTIONS") == "true"
            and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted", "Use disposable hosted Windows only")
    candidate_hash = sha(candidate)
    next_manifest = json.loads((candidate.parent / "laztty.json").read_bytes())
    require(next_manifest["version"] == "0.0.0-ci"
            and next_manifest["bin"] == ["laztty.exe"]
            and next_manifest["architecture"]["64bit"]["hash"] == candidate_hash,
            "Expected a verified fixture manifest")
    next_manifest["version"] = CANDIDATE_VERSION
    for path in ("shims", "buckets"):
        (SCOOP_ROOT / path).mkdir(exist_ok=True)
    require(not (SCOOP_ROOT / "apps/laztty").exists(), "Scoop root was not fresh")
    with TemporaryDirectory(prefix="laztty-scoop-") as folder:
        root = Path(folder)
        old_file = root / "v0.4.0" / ARCHIVE
        old_file.parent.mkdir()
        download(RELEASE + ARCHIVE, old_file, ARCHIVE_SHA256)
        old_metadata = old_file.with_name("laztty.json")
        download(RELEASE + old_metadata.name, old_metadata, MANIFEST_SHA256)
        previous = json.loads(old_metadata.read_bytes())
        require(previous["version"] == "0.4.0" and previous["bin"] == ["laztty.exe", "laztty-view.exe"]
                and previous["architecture"]["64bit"]["hash"] == ARCHIVE_SHA256,
                "Expected current public 0.4.0 release metadata")
        new_file = root / "candidate" / ARCHIVE
        new_file.parent.mkdir()
        shutil.copyfile(candidate, new_file)
        require(sha(new_file) == candidate_hash, "Candidate copy changed")
        remote = root / "test-bucket"
        remote.mkdir()
        published = remote / "bucket/laztty.json"
        published.parent.mkdir()
        with serve(root) as uri:
            install_manifest(previous, f"{uri}/v0.4.0/{ARCHIVE}", published)
            git(remote, "init", "--initial-branch=main")
            git(remote, "add", "bucket/laztty.json")
            git(remote, "-c", "user.name=Scoop test", "-c", "user.email=scoop-test@example.invalid",
                "commit", "-m", "Pin untouched public 0.4.0")
            scoop_command("bucket", "add", "laztty", remote.as_uri())
            scoop_command("install", "--no-update-scoop", "laztty/laztty")
            verify_phase(old_file, "public old install", "0.4.0", ARCHIVE_SHA256, old=True)
            install_manifest(next_manifest, f"{uri}/candidate/{ARCHIVE}", published)
            git(remote, "add", "bucket/laztty.json")
            git(remote, "-c", "user.name=Scoop test", "-c", "user.email=scoop-test@example.invalid",
                "commit", "-m", "Offer signed test fixture")
            # Refresh only the local test bucket; keep the Scoop runtime pinned.
            git(SCOOP_ROOT / "buckets/laztty", "pull", "--ff-only")
            # Equivalent to the timestamp set by Scoop's bucket update.
            from datetime import datetime
            scoop_command("config", "LAST_UPDATE", datetime.now().isoformat())
            scoop_command("update", "laztty")
            verify_phase(new_file, "update", CANDIDATE_VERSION, candidate_hash, old=False)
            scoop_command("reset", "laztty@0.4.0")
            verify_phase(old_file, "rollback", "0.4.0", ARCHIVE_SHA256, old=True)
            scoop_command("uninstall", "laztty")
            require(not (SCOOP_ROOT / "apps/laztty").exists(), "Old installation was not removed")
            scoop_command("install", "--no-update-scoop", "laztty/laztty")
            verify_phase(new_file, "clean install", CANDIDATE_VERSION, candidate_hash, old=False)


if __name__ == "__main__":
    test(Path(sys.argv[1]).resolve(strict=True))
