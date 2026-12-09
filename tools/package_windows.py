"""Create the Windows x64 release ZIP and a Scoop manifest for those exact bytes."""
import argparse
import hashlib
import json
import struct
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--download-base", required=True)
    args = parser.parse_args()
    for name in ("laztty.exe", "OpenConsole.exe", "conpty.dll", "types/laztty.lua", "Lua-LICENSE.txt",
                 "mlua-LICENSE.txt", "Rune-LICENSE.txt", "Inter-LICENSE.txt", "Qwertty-Term-Sprite-LICENSE.txt",
                 "Noto-Emoji-LICENSE.txt", "integrations/neovim/README.md",
                 "integrations/neovim/lua/laztty/smart_splits.lua"):
        if not (args.source / name).is_file():
            parser.error(f"missing distribution file {name}")
    for name in ("laztty.exe", "OpenConsole.exe", "conpty.dll"):
        with (args.source / name).open("rb") as binary:
            binary.seek(0x3c)
            binary.seek(int.from_bytes(binary.read(4), "little"))
            if binary.read(6) != b"PE\0\0" + struct.pack("<H", 0x8664):
                parser.error(f"{name} is not Windows x64")
    args.output.mkdir(parents=True, exist_ok=True)
    archive = args.output / "laztty-windows-x64.zip"
    with ZipFile(archive, "w", compression=ZIP_DEFLATED) as package:
        for path in sorted(args.source.rglob("*")):
            if path.is_file():
                package.write(path, path.relative_to(args.source))
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    bins = ["laztty.exe"]
    if (args.source / "laztty-view.exe").is_file():
        bins.append("laztty-view.exe")
    manifest = {
        "version": args.version,
        "description": "Native Windows terminal emulator",
        "homepage": "https://github.com/cotrin8672/laztty",
        "license": "Unknown",
        "architecture": {"64bit": {
            "url": f"{args.download_base.rstrip('/')}/{archive.name}",
            "hash": digest,
        }},
        "bin": bins,
        "shortcuts": [["laztty.exe", "laztty"]],
    }
    (args.output / "laztty.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
