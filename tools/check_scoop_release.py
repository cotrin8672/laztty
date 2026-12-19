"""Verify published assets before updating the Scoop manifest's launchers."""
import hashlib
import json
import sys
from pathlib import Path
from urllib.request import urlopen
from zipfile import ZipFile

from release_version import release_layout


def reconcile(local, published, archive, repository):
    version = local["version"]
    layout = release_layout(version, stable_only=True)
    base = f"https://github.com/{repository}/releases/download/v{version}/"
    expected_url = base + "laztty-windows-x64.zip"
    expected = local["architecture"]["64bit"]
    candidate = published["architecture"]["64bit"]
    if published["version"] != version or any(
        item["url"] != expected_url for item in (expected, candidate)
    ):
        raise ValueError("published manifest does not identify the selected release")
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if any(item["hash"].lower() != digest for item in (expected, candidate)):
        raise ValueError("published ZIP bytes do not match both manifests")

    with ZipFile(archive) as package:
        names = [name.casefold() for name in package.namelist()]
    if len(names) != len(set(names)):
        raise ValueError("published ZIP has duplicate names")
    launchers = ["laztty.exe"]
    has_server = "laztty-server.exe" in names
    has_signature = "laztty-runtime.sig" in names
    if (layout == "split") != has_server:
        raise ValueError(f"expected a {layout} ZIP for this release")
    if not has_server and has_signature:
        raise ValueError("orphan split signature in monolithic ZIP")
    if version.startswith("0.5.") and "laztty-view.exe" in names:
        raise ValueError("0.5 ships one application executable")
    if has_server:
        if ("laztty-view.exe" in names or not
            {"laztty-runtime.json", "laztty-runtime.sig"}.issubset(names)):
            raise ValueError("inconsistent split ZIP layout")
    elif "laztty-view.exe" in names:
        launchers.append("laztty-view.exe")
    if published["bin"] != launchers or not set(launchers).issubset(names):
        raise ValueError("published bin list does not match ZIP layout")
    return {**local, "bin": launchers}


def main(path, repository, asset_dir):
    local = json.loads(path.read_text(encoding="utf-8"))
    version = local["version"]
    release_layout(version, stable_only=True)  # Validate before any network request.
    base = f"https://github.com/{repository}/releases/download/v{version}/"
    asset_dir.mkdir(parents=True, exist_ok=True)
    archive = asset_dir / "laztty-windows-x64.zip"
    from shutil import copyfileobj

    with urlopen(base + "laztty.json", timeout=30) as response:
        published = json.load(response)
    with urlopen(base + archive.name, timeout=60) as response, archive.open("wb") as output:
        copyfileobj(response, output)
    result = reconcile(local, published, archive, repository)
    if result != local:
        path.write_text(json.dumps(result, indent=4) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3]))
