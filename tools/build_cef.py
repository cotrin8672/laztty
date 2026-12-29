# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Build the sandbox bootstrap and bind the CEF payload to the client image."""
import argparse
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

from package_windows import ROOT, pe_machine

# Only ship runtime files from the pinned Windows minimal SDK. Never collect
# unrelated DLLs from a shared Cargo target directory or a previous build.
LOCALES = """af am ar bg bn ca cs da de el en-GB en-US es-419 es et fa fi fil fr gu
he hi hr hu id it ja kn ko lt lv ml mr ms nb nl pl pt-BR pt-PT ro ru sk sl sr sv
sw ta te th tr uk ur vi zh-CN zh-TW""".split()
NOTICES = ("CEF-LICENSE.txt", "cef-rs-LICENSE.txt")
FILES = (
    "laztty-cef.exe", "laztty-cef.dll", "chrome_100_percent.pak", "chrome_200_percent.pak",
    "chrome_elf.dll", "d3dcompiler_47.dll", "dxcompiler.dll", "icudtl.dat", "libcef.dll",
    "resources.pak", "v8_context_snapshot.bin", "vk_swiftshader_icd.json", "vk_swiftshader.dll",
    "vulkan-1.dll", "CREDITS.html", *NOTICES,
    *(f"locales/{locale}{variant}.pak" for locale in LOCALES
      for variant in ("", "_FEMININE", "_MASCULINE", "_NEUTER")),
)
PAYLOAD = tuple(f"cef/{name}" for name in FILES)
MANIFEST_ENV = "LAZTTY_CEF_MANIFEST"


def encode(hashes):
    return json.dumps(hashes, separators=(",", ":"), sort_keys=True).encode("ascii")


def digest(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def ensure_layout(folder):
    entries = {p.relative_to(folder).as_posix() for p in folder.rglob("*")}
    if entries != {*FILES, "locales"}:
        raise ValueError(f"unexpected CEF layout under {folder}")


def prepare(source, output):
    """Stage exactly the files the Rust helper loader will pin before startup."""
    folder = output / "cef"
    (folder / "locales").mkdir(parents=True, exist_ok=True)
    names = {"laztty-cef.exe": "bootstrap.exe", "laztty-cef.dll": "laztty_cef.dll"}
    for name in FILES:
        # CEF 8900448 LICENSE.txt and cef-rs 6c4b3df LICENSE-MIT, respectively.
        src = (ROOT / "tools/build_cef_licenses" / name if name in NOTICES
               else source / names.get(name, name))
        if src.suffix in (".exe", ".dll"):
            with src.open("rb") as image:
                if pe_machine(image) != 0x8664:
                    raise ValueError(f"{src} must be a Windows x64 image")
        shutil.copyfile(src, folder / name)
    ensure_layout(folder)
    manifest = output / "cef-manifest.json"
    data = encode({name: digest(folder / name) for name in FILES})
    if not manifest.exists() or manifest.read_bytes() != data:
        manifest.write_bytes(data)
    return manifest


def tool_env(env):
    """Use packaged Visual Studio CMake tools when absent from the runner PATH."""
    env = env.copy()
    tools = ("cmake", "ninja")
    if not all(shutil.which(tool, path=env["PATH"]) for tool in tools):
        installer = Path(env["PROGRAMFILES(X86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
        if installer.is_file():
            root = subprocess.check_output([
                str(installer), "-latest", "-products", "*", "-requires",
                "Microsoft.VisualStudio.Component.VC.CMake.Project", "-property", "installationPath",
                "-utf8",
            ], encoding="utf-8").strip()
            if root:
                base = Path(root) / "Common7/IDE/CommonExtensions/Microsoft/CMake"
                env["PATH"] = os.pathsep.join((env["PATH"], str(base / "CMake/bin"), str(base / "Ninja")))
    for tool in tools:
        if not shutil.which(tool, path=env["PATH"]):
            raise ValueError(f"CEF requires {tool} on PATH or Visual Studio C++ CMake tools")
    return env


def build(env):
    """Compile the helper first. Its digest table becomes part of laztty.exe."""
    target = (ROOT / env.get("CARGO_TARGET_DIR", "target") / "cef-host").resolve()
    output = subprocess.check_output([
        "cargo", "+stable", "build", "--release", "--locked", "--manifest-path",
        str(ROOT / "crates/cef-host/Cargo.toml"), "--target-dir", str(target),
        "--message-format=json-render-diagnostics",
    ], cwd=ROOT, env=tool_env(env), encoding="utf-8")
    dll, = (Path(file) for line in output.splitlines()
            if (item := json.loads(line)).get("target", {}).get("kind") == ["cdylib"]
            for file in item["filenames"] if Path(file).name == "laztty_cef.dll")
    env[MANIFEST_ENV] = str(prepare(dll.parent, target / "stage"))


def check_host(env):
    """The sandboxed helper owns a separate Cargo workspace and lockfile."""
    manifest = ROOT / "crates/cef-host/Cargo.toml"
    stage_dir = Path(env[MANIFEST_ENV]).parent
    options = ["--release", "--locked", "--manifest-path", str(manifest),
               "--target-dir", str(stage_dir.parent)]
    tools = tool_env(env)
    for args in [
        ["fmt", "--manifest-path", str(manifest), "--", "--check"],
        ["clippy", *options, "--all-targets", "--", "-D", "warnings"],
        ["test", *options, "--lib"],
    ]:
        subprocess.run(["cargo", "+stable", *args], cwd=ROOT, env=tools, check=True)
    subprocess.run([sys.executable, ROOT / "tools/check_cef_host.py",
                    stage_dir / "cef/laztty-cef.exe"], cwd=ROOT, env=tools, check=True)


def stage(manifest, client, dest):
    source = manifest.parent / "cef"
    data = manifest.read_bytes()
    if not data or data not in client:
        raise ValueError("client does not embed the staged CEF manifest")
    hashes = json.loads(data)
    if set(hashes) != set(FILES):
        raise ValueError("unexpected CEF manifest entries")
    (dest / "cef/locales").mkdir(parents=True, exist_ok=True)
    for name in FILES:
        output = dest / "cef" / name
        if not output.exists() or digest(output) != hashes[name]:
            shutil.copyfile(source / name, output)
            if digest(output) != hashes[name]:
                raise ValueError(f"CEF bytes differ from the client: {name}")
    ensure_layout(dest / "cef")


def verify(read):
    """The already authenticated client binds CEF without changing split-v1."""
    hashes = {name: sha256(read("cef/" + name)).hexdigest() for name in FILES}
    if encode(hashes) not in read("laztty.exe"):
        raise ValueError("CEF payload differs from the client manifest")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, help="directory containing the built CEF host DLL")
    parser.add_argument("--output-dir", type=Path, help="directory to receive cef/ and its manifest")
    parser.add_argument("--check", action="store_true", help="Check the built host and its workspace")
    args = parser.parse_args()
    if args.check and (args.source or args.output_dir):
        parser.error("--check requires a source build")
    if args.source and args.output_dir:
        print(prepare(args.source.resolve(), args.output_dir.resolve()))
    elif args.source or args.output_dir:
        parser.error("pass both --source and --output-dir")
    else:
        env = os.environ.copy()
        build(env)
        if args.check:
            check_host(env)
        print(env[MANIFEST_ENV])
