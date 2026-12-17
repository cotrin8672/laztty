"""Verify the exact archive and runtime exercised by the desktop checks."""

import hashlib
import json
from pathlib import Path
from urllib.parse import urlsplit
from zipfile import ZipFile

from package_windows import RUNTIME_MANIFEST


RUNTIME = ("laztty.exe", "conpty.dll", "OpenConsole.exe")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def extract(archive, directory):
    with ZipFile(archive) as package:
        names = package.namelist()
        for name in RUNTIME:
            if name not in names or sum(item.casefold() == name.casefold() for item in names) != 1:
                raise RuntimeError(f"Expected one ZIP entry named {name} in {archive}")
        package.extractall(directory)
    return {name: {"path": str(directory / name), "sha256": sha256(directory / name)} for name in RUNTIME}


def verify_runtime_manifest(directory, binaries):
    """Check the current single-executable format and record its two roles."""
    hashes = {name: binaries[name]["sha256"] for name in RUNTIME}
    if json.loads((directory / RUNTIME_MANIFEST).read_bytes()) != hashes:
        raise RuntimeError("Runtime manifest does not describe the ZIP binaries")
    return {
        "generation_id": hashes["laztty.exe"],
        "client_image": dict(binaries["laztty.exe"]),
        "server_image": dict(binaries["laztty.exe"]),
    }


def loaded_runtime(pid, binaries, *, localappdata=None):
    import psutil

    from .window import file_version

    process = psutil.Process(pid)
    image = Path(process.exe())
    expected_image = binaries["laztty.exe"]
    directory = Path(expected_image["path"]).parent
    if not image.samefile(expected_image["path"]):
        if localappdata is None:
            localappdata = process.environ()["LOCALAPPDATA"]
        directory = Path(localappdata) / "laztty/runtimes" / expected_image["sha256"]
        if image.parent != directory:
            raise RuntimeError(f"Unexpected runtime image for PID {pid}: {image}")
    dlls = [Path(item.path) for item in process.memory_maps()
            if Path(item.path).name.casefold() == "conpty.dll"]
    hosts = {child.pid: Path(child.exe()) for child in process.children(recursive=True)
             if child.name().casefold() == "openconsole.exe"}
    if len(dlls) != 1 or not hosts:
        raise RuntimeError(f"PID {pid} must use bundled ConPTY and OpenConsole; found DLLs {dlls}, hosts {hosts}")
    actual = {"laztty.exe": [image], "conpty.dll": dlls, "OpenConsole.exe": list(hosts.values())}
    for name, paths in actual.items():
        expected = binaries[name]
        for path in set(paths):
            if not path.samefile(directory / name) or sha256(path) != expected["sha256"]:
                raise RuntimeError(f"Expected {directory / name} to supply {name}; loaded {path}")
    return {name: sorted({str(path) for path in paths}) for name, paths in actual.items()} | {
        "open_console_pids": sorted(hosts),
        "conpty_file_version": file_version(dlls[0]),
    }


def verify_archive(archive, manifest, report):
    if sha256(archive) != report["archive"]["sha256"]:
        raise RuntimeError(f"The ZIP changed during verification: {archive}")
    report["archive"]["entries"] = {}
    with ZipFile(archive) as package:
        for name, binary in report["binaries"].items():
            with package.open(name) as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if digest != binary["sha256"]:
                raise RuntimeError(f"{name} in the ZIP has SHA-256 {digest}; tested {binary['sha256']}")
            report["archive"]["entries"][name] = digest
    if manifest:
        architecture = json.loads(manifest.read_text(encoding="utf-8-sig"))["architecture"]["64bit"]
        url = architecture["url"]
        if (urlsplit(url).path.rsplit("/", 1)[-1] != archive.name
                or architecture["hash"].lower() != report["archive"]["sha256"]):
            raise RuntimeError(f"The Scoop manifest does not describe {archive}: {manifest}")
        report["archive"]["manifest"] = {"path": str(manifest), "url": url, "sha256": architecture["hash"]}
