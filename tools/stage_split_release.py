"""Build, assemble, and verify an unpublished Windows split release candidate."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
from zipfile import ZIP_DEFLATED, ZipFile

import build_cef
from build_windows import ROOT, stage_distribution
from package_windows import (
    DEFAULT_MANIFEST, REQUIRED_FILES, RUNTIME_MANIFEST, RUNTIME_SIGNATURE,
    SPLIT_SERVER, X64_BINARIES, encode_runtime_manifest, pe_machine, render_manifest,
)
from release_version import release_layout
from windows_split_build import ROLES, TARGET, split_artifact, split_options

ARCHIVE = "laztty-windows-x64.zip"
IMAGES = (*X64_BINARIES, SPLIT_SERVER)
PAYLOAD = {*REQUIRED_FILES, *IMAGES, RUNTIME_MANIFEST, RUNTIME_SIGNATURE, *build_cef.PAYLOAD}
PIN_SOURCE = ROOT / "crates/laztty/src/session_pipe/build.rs"
FIXTURE_KEY = "LAZTTY_SPLIT_FIXTURE_PUBLIC_KEY"


def production_keys():
    # The Rust runtime is the source of truth. Fail closed if its declaration
    # changes shape; never accept a key supplied by a candidate or environment.
    declaration = re.search(
        r"const APPROVED_KEYS: &\[\[u8; 32\]\] = &\[(.*?)\];",
        PIN_SOURCE.read_text(encoding="utf-8"), re.S,
    )
    if not declaration:
        raise ValueError("cannot read the pinned production key list")
    encoded = declaration[1].strip()
    arrays = re.findall(r"\[([^\[\]]+)\]", encoded)
    if not arrays or re.sub(r"\[[^\[\]]+\]|[\s,]+", "", encoded):
        raise ValueError("no supported production verification keys are configured")
    keys = tuple(bytes(int(byte.strip(), 0) for byte in arr.split(",") if byte.strip()) for arr in arrays)
    if any(len(key) != 32 for key in keys):
        raise ValueError("invalid production verification key length")
    return keys


def signed_manifest(body, signature, keys):
    from cryptography.exceptions import InvalidSignature
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

    for key in keys:
        try:
            Ed25519PublicKey.from_public_bytes(key).verify(signature, body)
            return
        except InvalidSignature:
            pass
    raise ValueError("runtime manifest signature does not match a pinned production key")


def version_url(version):
    if release_layout(version) != "split":
        raise ValueError("split distribution begins with 0.6.0 (including prereleases)")
    return f"https://github.com/cotrin8672/laztty/releases/download/v{version}"


def runtime_body(read):
    import io

    hashes = {}
    for name in IMAGES:
        data = read(name)
        if pe_machine(io.BytesIO(data)) != 0x8664:
            raise ValueError(f"{name} is not a Windows x64 image")
        hashes[name] = sha256(data).hexdigest()
    return encode_runtime_manifest(hashes).encode("utf-8")


def stage(out):
    if os.name != "nt" or f"host: {TARGET}" not in subprocess.check_output(["rustc", "-vV"], text=True):
        raise ValueError(f"requires a native {TARGET} build")
    if FIXTURE_KEY in os.environ or os.getenv("CARGO_BUILD_TARGET", TARGET) != TARGET:
        raise ValueError("fixture key or non-native target is not allowed")
    production_keys()
    env = dict(os.environ)
    if "LAZTTY_REQUIRE_WINDOWS_KGP_SHM" not in env:
        ghostty = json.loads(subprocess.check_output([
            "pwsh", "-NoProfile", "-File", str(ROOT / ".github/actions/ghostty-vt/prepare-source.ps1"),
            "-Root", str(ROOT / "target/ghostty-native"), "-AsJson",
        ], cwd=ROOT, encoding="utf-8"))
        env.update(GHOSTTY_SOURCE_DIR=ghostty["source"], GHOSTTY_ZIG_SYSTEM_DIR=ghostty["deps"])
    build_cef.build(env)
    images = {}
    for role, (name, _) in ROLES.items():
        result = subprocess.check_output([
            "cargo", "build", *split_options(role), "--release", "--target", TARGET,
            "--bin", name, "--message-format=json-render-diagnostics",
        ], cwd=ROOT, env=env, encoding="utf-8")
        images[name] = split_artifact(result, role, debug_assertions=False).read_bytes()
    out.mkdir()
    stage_distribution(images["laztty"], "x64", out, env)
    (out / SPLIT_SERVER).write_bytes(images["laztty-server"])
    (out / RUNTIME_MANIFEST).write_bytes(runtime_body(lambda name: (out / name).read_bytes()))


def candidate_manifest(version, digest):
    template = json.loads(DEFAULT_MANIFEST.read_text(encoding="utf-8"))
    template["bin"] = ["laztty.exe"]
    return render_manifest(template, version=version, archive_name=ARCHIVE,
                           download_base=version_url(version), digest=digest)


def manifest_bytes(version, digest):
    return (json.dumps(candidate_manifest(version, digest), indent=2) + "\n").encode("utf-8")


def verify(root, version, expected, keys):
    archive = root / ARCHIVE
    digest = sha256(archive.read_bytes()).hexdigest()
    if not re.fullmatch(r"[0-9a-f]{64}", expected) or digest != expected:
        raise ValueError("candidate ZIP differs from the approved SHA-256")
    with ZipFile(archive) as package:
        if set(package.namelist()) != PAYLOAD or len(package.namelist()) != len(PAYLOAD):
            raise ValueError("candidate ZIP has missing, extra, or duplicate entries")
        body = package.read(RUNTIME_MANIFEST)
        signed_manifest(body, package.read(RUNTIME_SIGNATURE), keys)
        if body != runtime_body(package.read):
            raise ValueError("runtime image bytes differ from the signed manifest")
        build_cef.verify(package.read)
    actual = (root / "laztty.json").read_bytes()
    if actual != manifest_bytes(version, digest):
        raise ValueError("Scoop manifest does not describe this exact split candidate")
    return digest


def assemble(source, signature, out, version, keys):
    version_url(version)
    files = {p.relative_to(source).as_posix() for p in source.rglob("*") if p.is_file()}
    if files != PAYLOAD - {RUNTIME_SIGNATURE}:
        raise ValueError("unexpected unsigned staging layout")
    body = (source / RUNTIME_MANIFEST).read_bytes()
    signature = signature.read_bytes()
    signed_manifest(body, signature, keys)
    if body != runtime_body(lambda name: (source / name).read_bytes()):
        raise ValueError("staged runtime bytes differ from the signed manifest")
    build_cef.verify(lambda name: (source / name).read_bytes())
    out.mkdir()
    with ZipFile(out / ARCHIVE, "x", ZIP_DEFLATED) as package:
        for name in sorted(files):
            package.write(source / name, name)
        package.writestr(RUNTIME_SIGNATURE, signature)
    digest = sha256((out / ARCHIVE).read_bytes()).hexdigest()
    (out / "laztty.json").write_bytes(manifest_bytes(version, digest))
    return verify(out, version, digest, keys)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("stage").add_argument("out", type=Path)
    packaging = commands.add_parser("assemble")
    for name in ("source", "signature", "out"):
        packaging.add_argument(name, type=Path)
    packaging.add_argument("version")
    verification = commands.add_parser("verify")
    verification.add_argument("root", type=Path)
    verification.add_argument("version")
    verification.add_argument("sha256")
    args = parser.parse_args()
    try:
        if args.command == "stage":
            stage(args.out)
        elif args.command == "assemble":
            print(assemble(args.source, args.signature, args.out, args.version, production_keys()))
        else:
            print(verify(args.root, args.version, args.sha256, production_keys()))
    except (OSError, ValueError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
