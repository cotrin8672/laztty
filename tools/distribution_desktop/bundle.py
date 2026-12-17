"""Verify the exact archive and runtime exercised by the desktop checks."""

import hashlib
import json
from pathlib import Path
from urllib.parse import urlsplit
from zipfile import ZipFile

from package_windows import RUNTIME_MANIFEST, RUNTIME_SIGNATURE as SIGNATURE, SPLIT_SERVER as SERVER_IMAGE


RUNTIME = ("laztty.exe", "conpty.dll", "OpenConsole.exe")
SPLIT_FORMAT = "laztty-split-v1"
SPLIT_PREFIX = "split-v1-"


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def extract(archive, directory, *, allow_split=False):
    with ZipFile(archive) as package:
        names = package.namelist()
        split = {SERVER_IMAGE, SIGNATURE}.intersection(name.casefold() for name in names)
        if split and not allow_split:
            raise RuntimeError(f"Expected the single-executable layout in {archive}")
        runtime = (*RUNTIME, SERVER_IMAGE) if split else RUNTIME
        metadata = (RUNTIME_MANIFEST, SIGNATURE) if split else (RUNTIME_MANIFEST,)
        for name in (*runtime, *metadata):
            if name not in names or sum(item.casefold() == name.casefold() for item in names) != 1:
                raise RuntimeError(f"Expected one ZIP entry named {name} in {archive}")
        package.extractall(directory)
    return {name: {"path": str(directory / name), "sha256": sha256(directory / name)} for name in runtime}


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


def verify_generation_manifest(directory, binaries):
    """Identify the archived generation; native startup verifies its signature."""
    if SERVER_IMAGE not in binaries:
        identity = verify_runtime_manifest(directory, binaries)
        return identity | {"directory_key": identity["generation_id"], "layout": "legacy"}
    names = (*RUNTIME, SERVER_IMAGE)
    hashes = {name: binaries[name]["sha256"] for name in names}

    def unique(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise RuntimeError("Duplicate signed runtime manifest field")
        return obj

    manifest = (directory / RUNTIME_MANIFEST).read_bytes()
    signature = (directory / SIGNATURE).read_bytes()
    if len(manifest) > 4096 or len(signature) != 64:
        raise RuntimeError("Invalid split runtime metadata length")
    if json.loads(manifest, object_pairs_hook=unique) != {"format": SPLIT_FORMAT, **hashes}:
        raise RuntimeError("Split runtime manifest does not describe the ZIP binaries")
    if hashes[RUNTIME[0]] == hashes[SERVER_IMAGE]:
        raise RuntimeError("Split executable roles must differ")
    key = hashlib.sha256(SPLIT_FORMAT.encode("ascii") + b"\0")
    for name in names:
        key.update(bytes.fromhex(hashes[name]))
    build = key.hexdigest()
    return {"generation_id": build, "client_image": binaries[RUNTIME[0]],
            "server_image": binaries[SERVER_IMAGE], "directory_key": SPLIT_PREFIX + build,
            "layout": SPLIT_FORMAT}


def loaded_runtime(pid, binaries, *, localappdata=None, server_name="laztty.exe", staged_dir=None):
    import psutil

    from .window import file_version

    process = psutil.Process(pid)
    image = Path(process.exe())
    expected_image = binaries[server_name]
    directory = staged_dir or Path(expected_image["path"]).parent
    if staged_dir is None and not image.samefile(expected_image["path"]):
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
    actual = {server_name: [image], "conpty.dll": dlls, "OpenConsole.exe": list(hosts.values())}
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
