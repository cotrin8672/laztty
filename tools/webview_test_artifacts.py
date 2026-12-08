"""Identify the Windows binaries exercised by the WebView integration checks."""

import hashlib
from pathlib import Path

import psutil


def fingerprint_bundle(bin_dir: Path) -> dict[str, dict[str, str]]:
    # Ghostty is statically linked into laztty.exe. The ConPTY host is side-loaded.
    artifacts = {}
    for name in ("laztty.exe", "conpty.dll", "OpenConsole.exe"):
        path = (bin_dir / name).resolve(strict=True)
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        artifacts[name] = {"path": str(path), "sha256": digest}
    return artifacts


def verify_loaded_bundle(process_id: int, bundle: dict) -> dict[str, str]:
    process = psutil.Process(process_id)
    images = [Path(item.path) for item in process.memory_maps()]
    conpty = [path for path in images if path.name.casefold() == "conpty.dll"]
    if len(conpty) != 1:
        raise RuntimeError(f"Expected one mapped ConPTY DLL in PID {process_id}, found {conpty}")
    loaded = {"laztty.exe": Path(process.exe()), "conpty.dll": conpty[0]}
    for name, actual_path in loaded.items():
        expected = Path(bundle[name]["path"])
        if not actual_path.samefile(expected):
            raise RuntimeError(f"PID {process_id} loaded {actual_path}, expected {expected}")
    return {name: str(path) for name, path in loaded.items()}
