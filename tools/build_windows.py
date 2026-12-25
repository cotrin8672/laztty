# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Build a standalone Windows terminal with Microsoft's matching ConPTY DLL and console host."""
from hashlib import sha256
from io import BytesIO
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import NamedTemporaryFile
from urllib.request import urlopen
from zipfile import ZipFile
from package_windows import RUNTIME_MANIFEST, pe_machine, runtime_manifest

ROOT = Path(__file__).resolve().parents[1]
VERSION = "1.25.261109001"
PACKAGE = "microsoft.windows.console.conpty"
DIGEST = "3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09"
URL = f"https://api.nuget.org/v3-flatcontainer/{PACKAGE}/{VERSION}/{PACKAGE}.{VERSION}.nupkg"


def install(path, data):
    if path.is_file() and path.read_bytes() == data:
        return
    stream = NamedTemporaryFile(dir=path.parent, delete=False)
    tmp = Path(stream.name)
    try:
        with stream:
            stream.write(data)
        try:
            os.replace(tmp, path)
        except PermissionError:
            if path.name != "laztty.exe" or not path.is_file():
                raise
            # Windows can rename a running executable while its image stays mapped.
            previous = tmp.with_suffix(".previous.exe")
            path.rename(previous)
            try:
                tmp.rename(path)
            except OSError:
                if not path.exists():
                    previous.rename(path)
                raise
            try:
                previous.unlink()
            except PermissionError:
                pass  # The running session still owns the old executable.
    finally:
        tmp.unlink(missing_ok=True)


def binary_arch(binary):
    machine = pe_machine(BytesIO(binary))
    return {0x8664: "x64", 0x14c: "x86", 0xaa64: "arm64"}[machine]


def stage_conpty(dest, arch):
    cache = ROOT / "target" / "nuget" / f"{PACKAGE}.{VERSION}.nupkg"
    package = cache.read_bytes() if cache.is_file() else b""
    if sha256(package).hexdigest() != DIGEST:
        with urlopen(URL, timeout=60) as response:
            package = response.read()
        if sha256(package).hexdigest() != DIGEST:
            raise RuntimeError("ConPTY package did not match the pinned SHA-256")
        cache.parent.mkdir(parents=True, exist_ok=True)
        install(cache, package)
    dest.mkdir(parents=True, exist_ok=True)
    with ZipFile(BytesIO(package)) as archive:
        install(dest / "conpty.dll", archive.read(f"runtimes/win-{arch}/native/conpty.dll"))
        install(dest / "OpenConsole.exe", archive.read(f"build/native/runtimes/{arch}/OpenConsole.exe"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, help="build alongside another running copy")
    parser.add_argument(
        "--conpty-only",
        action="store_true",
        help="stage only the pinned ConPTY runtime alongside --binary in --output-dir",
    )
    parser.add_argument("--binary", type=Path, help="existing laztty.exe to pair with --conpty-only")
    args = parser.parse_args()
    if os.name != "nt":
        raise SystemExit("Run on Windows with the Rust MSVC toolchain.")
    if args.conpty_only:
        if not args.output_dir or not args.binary:
            parser.error("--conpty-only requires both --binary and --output-dir")
        binary = args.binary.read_bytes()
        arch = binary_arch(binary)
        dest = args.output_dir.resolve()
        stage_conpty(dest, arch)
        install(dest / "laztty.exe", binary)
        print(dest / "laztty.exe")
        return
    build_env = os.environ.copy()
    # CI already built and verified the patched prefix. GHOSTTY_SOURCE_DIR
    # would force libghostty-vt-sys to bypass pkg-config and build it again.
    if "LAZTTY_REQUIRE_WINDOWS_KGP_SHM" not in build_env:
        ghostty = json.loads(subprocess.check_output([
            "pwsh", "-NoProfile", "-File",
            str(ROOT / ".github/actions/ghostty-vt/prepare-source.ps1"),
            "-Root", str(ROOT / "target" / "ghostty-native"), "-AsJson",
        ], cwd=ROOT, encoding="utf-8"))
        build_env.update(GHOSTTY_SOURCE_DIR=ghostty["source"], GHOSTTY_ZIG_SYSTEM_DIR=ghostty["deps"])
    build = subprocess.run(["cargo", "build", "--locked", "--release", "-p", "laztty",
                            "--bin", "laztty", "--message-format=json-render-diagnostics"], cwd=ROOT, env=build_env,
                           stdout=subprocess.PIPE, encoding="utf-8", check=True)
    artifacts = [json.loads(line) for line in build.stdout.splitlines()]
    artifact, = (item for item in artifacts if item.get("executable"))
    executable = Path(artifact["executable"])
    if executable.name != "laztty.exe" or set(artifact["features"]) != {"default", "client", "server"}:
        raise RuntimeError("The legacy package requires the combined Windows image")
    binary = executable.read_bytes()
    arch = binary_arch(binary)
    dest = args.output_dir.resolve() if args.output_dir else ROOT / "target" / f"windows-{arch}" / "daily"
    stage_distribution(binary, arch, dest)
    print(dest / "laztty.exe")


def stage_distribution(binary, arch, dest, *, write_runtime_manifest=True):
    stage_conpty(dest, arch)
    install(dest / "ConPTY-LICENSE.txt", (ROOT / "tools" / "ConPTY-LICENSE.txt").read_bytes())
    install(dest / "Ghostty-VT-LICENSE.txt", (ROOT / "tools" / "Ghostty-VT-LICENSE.txt").read_bytes())
    install(dest / "Orzma-LICENSE.txt", (ROOT / "tools" / "Orzma-LICENSE.txt").read_bytes())
    for name in ("Rune-LICENSE.txt", "Inter-LICENSE.txt", "Qwertty-Term-Sprite-LICENSE.txt",
                 "Psychoscript-LICENSE.txt", "Oxc-LICENSE.txt", "Noto-Emoji-LICENSE.txt"):
        install(dest / name, (ROOT / "tools" / name).read_bytes())
    (dest / "types").mkdir(exist_ok=True)
    install(dest / "types/laztty.d.ts", (ROOT / "guide/docs/types/laztty.d.ts").read_bytes())
    install(dest / "types/defaults.tsx", (ROOT / "crates/laztty/src/config/script/defaults.tsx").read_bytes())
    install(dest / "types/tsconfig.json", (ROOT / "guide/docs/types/tsconfig.json").read_bytes())
    for name in ("integrations/neovim/README.md", "integrations/neovim/lua/laztty/smart_splits.lua", "integrations/neovim/lua/laztty/resume.lua"):
        path = dest / name
        path.parent.mkdir(parents=True, exist_ok=True)
        install(path, (ROOT / name).read_bytes())
    for obsolete in ("laztty-view.exe", "laztty.d.ts", "Rquickjs-LICENSE.txt", "QuickJS-NG-LICENSE.txt", "SWC-LICENSE.txt",
                     "Sugarloaf-LICENSE.txt", "CascadiaCode-LICENSE.txt", "FreeType-LICENSE.txt",
                     "types/laztty.lua", "Lua-LICENSE.txt", "mlua-LICENSE.txt"):
        (dest / obsolete).unlink(missing_ok=True)
    install(dest / "laztty.exe", binary)
    if write_runtime_manifest:
        install(dest / RUNTIME_MANIFEST, runtime_manifest(dest).encode("utf-8"))


if __name__ == "__main__":
    main()
