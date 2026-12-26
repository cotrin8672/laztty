"""Create the Windows x64 release ZIP and render a Scoop manifest from bucket/laztty.json."""
import argparse
import hashlib
import json
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = ROOT / "bucket" / "laztty.json"
REQUIRED_FILES = (
    "laztty.exe",
    "OpenConsole.exe",
    "conpty.dll",
    "types/laztty.d.ts",
    "types/defaults.tsx",
    "types/tsconfig.json",
    "ConPTY-LICENSE.txt",
    "Ghostty-VT-LICENSE.txt",
    "Orzma-LICENSE.txt",
    "Psychoscript-LICENSE.txt",
    "Oxc-LICENSE.txt",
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


def encode_runtime_manifest(hashes, *, split=False):
    """The exact UTF-8 bytes of the split manifest are signed externally, LF included."""
    binaries = (*X64_BINARIES, SPLIT_SERVER) if split else X64_BINARIES
    if set(hashes) != set(binaries):
        raise ValueError("runtime manifest requires exactly its component hashes")
    if split and hashes["laztty.exe"] == hashes[SPLIT_SERVER]:
        raise ValueError("split client and server must have different images")
    fields = {"format": "laztty-split-v1", **hashes} if split else hashes
    return json.dumps(fields, sort_keys=True) + "\n"


def runtime_manifest(source: Path, *, split: bool = False) -> str:
    binaries = (*X64_BINARIES, SPLIT_SERVER) if split else X64_BINARIES
    hashes = {}
    for name in binaries:
        with (source / name).open("rb") as stream:
            hashes[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    return encode_runtime_manifest(hashes, split=split)


def render_manifest(template: dict, *, version: str, download_base: str, archive_name: str, digest: str) -> dict:
    manifest = json.loads(json.dumps(template))
    manifest["version"] = version
    # The public bucket describes the PREVIOUS release until this ZIP is published.
    manifest["bin"] = ["laztty.exe"]
    arch = manifest.setdefault("architecture", {}).setdefault("64bit", {})
    arch["url"] = f"{download_base.rstrip('/')}/{archive_name}"
    arch["hash"] = digest
    return manifest


def package_release(
    source: Path,
    output: Path,
    *,
    version: str,
    download_base: str,
    manifest_template: Path = DEFAULT_MANIFEST,
) -> tuple[Path, Path]:
    # Never repackage a split runtime as an unsigned, single-executable release.
    if any(p.name.lower() in (SPLIT_SERVER, RUNTIME_SIGNATURE) for p in source.iterdir()):
        raise ValueError("split runtime requires signed packaging")
    template = json.loads(manifest_template.read_text(encoding="utf-8"))
    for name in REQUIRED_FILES:
        if not (source / name).is_file():
            raise ValueError(f"missing distribution file {name}")
    for name in X64_BINARIES:
        with (source / name).open("rb") as binary:
            try:
                machine = pe_machine(binary)
            except ValueError as error:
                raise ValueError(f"{name} is not Windows x64") from error
            if machine != 0x8664:
                raise ValueError(f"{name} is not Windows x64")

    output.mkdir(parents=True, exist_ok=True)
    archive = output / "laztty-windows-x64.zip"
    with ZipFile(archive, "w", compression=ZIP_DEFLATED) as package:
        for path in sorted(source.rglob("*")):
            if path.name.lower() == "laztty-server.exe":
                continue  # Split trials never enter the legacy package.
            if path.is_file() and path.relative_to(source).as_posix().lower() not in (
                RUNTIME_MANIFEST, "laztty-view.exe",
            ):
                package.write(path, path.relative_to(source))
        package.writestr(RUNTIME_MANIFEST, runtime_manifest(source))
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()

    manifest = render_manifest(
        template,
        version=version,
        download_base=download_base,
        archive_name=archive.name,
        digest=digest,
    )
    manifest_path = output / "laztty.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return archive, manifest_path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--download-base", required=True)
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    args = parser.parse_args()
    try:
        package_release(
            args.source,
            args.output,
            version=args.version,
            download_base=args.download_base,
            manifest_template=args.manifest,
        )
    except ValueError as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
