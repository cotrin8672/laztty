"""Shared contents of the signed Windows package and its Scoop manifest."""
import hashlib
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = ROOT / "bucket" / "laztty.json"
REQUIRED_FILES = (
    "laztty.exe",
    "OpenConsole.exe",
    "conpty.dll",
    "types/laztty.lua",
    "ConPTY-LICENSE.txt",
    "Ghostty-VT-LICENSE.txt",
    "Orzma-LICENSE.txt",
    "Lua-LICENSE.txt",
    "mlua-LICENSE.txt",
    "Rune-LICENSE.txt",
    "Inter-LICENSE.txt",
    "Qwertty-Term-Sprite-LICENSE.txt",
    "Noto-Emoji-LICENSE.txt",
    "integrations/neovim/README.md",
    "integrations/neovim/lua/laztty/smart_splits.lua", "integrations/neovim/lua/laztty/resume.lua",
)
X64_BINARIES = ("laztty.exe", "OpenConsole.exe", "conpty.dll")
RUNTIME_MANIFEST = "laztty-runtime.json"
RUNTIME_SIGNATURE = "laztty-runtime.sig"
SPLIT_SERVER = "laztty-server.exe"


def pe_machine(stream):
    """Read the fixed COFF machine code without loading an entire PE image."""
    stream.seek(0x3C)
    offset = stream.read(4)
    if len(offset) != 4:
        raise ValueError("truncated PE header")
    stream.seek(int.from_bytes(offset, "little"))
    header = stream.read(6)
    if len(header) != 6 or header[:4] != b"PE\0\0":
        raise ValueError("invalid PE header")
    return int.from_bytes(header[4:], "little")


def encode_runtime_manifest(hashes):
    """The exact UTF-8 bytes of the split manifest are signed externally, LF included."""
    binaries = (*X64_BINARIES, SPLIT_SERVER)
    if set(hashes) != set(binaries):
        raise ValueError("runtime manifest requires exactly its component hashes")
    if hashes["laztty.exe"] == hashes[SPLIT_SERVER]:
        raise ValueError("split client and server must have different images")
    fields = {"format": "laztty-split-v1", **hashes}
    return json.dumps(fields, sort_keys=True) + "\n"


def runtime_manifest(source: Path) -> str:
    binaries = (*X64_BINARIES, SPLIT_SERVER)
    hashes = {}
    for name in binaries:
        with (source / name).open("rb") as stream:
            hashes[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    return encode_runtime_manifest(hashes)


def render_manifest(template: dict, *, version: str, download_base: str, archive_name: str, digest: str) -> dict:
    manifest = json.loads(json.dumps(template))
    manifest["version"] = version
    # The public bucket describes the PREVIOUS release until this ZIP is published.
    manifest["bin"] = ["laztty.exe"]
    arch = manifest.setdefault("architecture", {}).setdefault("64bit", {})
    arch["url"] = f"{download_base.rstrip('/')}/{archive_name}"
    arch["hash"] = digest
    return manifest
