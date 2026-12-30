# /// script
# requires-python = ">=3.11"
# dependencies = ["cryptography==50.0.0", "psutil==7.2.2", "pillow>=11.2"]
# ///
"""Build and test split Windows ZIP fixtures. Never publish them as releases."""

import argparse
import ctypes
import json
from hashlib import sha256 as byte_digest
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

import build_cef
from build_windows import ROOT, stage_distribution
from distribution_desktop.bundle import RUNTIME, SERVER_IMAGE, SIGNATURE, sha256, verify_generation_manifest
from package_windows import DEFAULT_MANIFEST, RUNTIME_MANIFEST, encode_runtime_manifest, pe_machine, render_manifest
from windows_split_build import ROLES, TARGET, split_artifact, split_options

FIXTURE_KEY = "LAZTTY_SPLIT_FIXTURE_PUBLIC_KEY"
ARCHIVE = "laztty-windows-x64.zip"
IMAGES = (*RUNTIME, SERVER_IMAGE)
PAIR_FILES = (*IMAGES, RUNTIME_MANIFEST, SIGNATURE, *build_cef.PAYLOAD)


def cargo_argv(binary, feature, image_version):
    if ROLES[feature][0] != binary:
        raise ValueError(f"{feature}: wrong binary target")
    # Without --target, output goes to target/<dir>/fixture, covered by the existing Cargo cache globs target/cargo-ci/*/deps.
    return ["cargo", "rustc", "--profile", "fixture", *split_options(feature), "--bin", binary,
            "--message-format=json-render-diagnostics", "--", "-C", f"link-arg=/VERSION:{image_version}"]


def cargo_image(binary, feature, image_version, env):
    if env.get("CARGO_BUILD_TARGET", TARGET) != TARGET:
        raise ValueError(f"requires a native {TARGET} compiler")
    result = subprocess.run(cargo_argv(binary, feature, image_version), cwd=ROOT, env=env,
                            text=True, encoding="utf-8", stdout=subprocess.PIPE, check=True)
    return split_artifact(result.stdout, feature, debug_assertions=True).read_bytes()


def build_environment(key):
    env = dict(os.environ)
    # Use the pinned native preparation when no CI prefix was configured, just
    # as tools/build_windows.py does. Reuse only within this isolated checkout.
    if "LAZTTY_REQUIRE_WINDOWS_KGP_SHM" not in env:
        ghostty = json.loads(subprocess.check_output([
            "pwsh", "-NoProfile", "-File", str(ROOT / ".github/actions/ghostty-vt/prepare-source.ps1"),
            "-Root", str(ROOT / "target/ghostty-native"), "-AsJson",
        ], cwd=ROOT, encoding="utf-8"))
        env.update(GHOSTTY_SOURCE_DIR=ghostty["source"], GHOSTTY_ZIG_SYSTEM_DIR=ghostty["deps"])
    build_cef.build(env)
    env.update({FIXTURE_KEY: key})
    return env


def fixture_manifest(archive):
    template = json.loads(DEFAULT_MANIFEST.read_text(encoding="utf-8"))
    manifest = render_manifest(template, version="0.0.0-ci", archive_name=archive.name,
                               download_base="https://fixture.invalid", digest=sha256(archive))
    for release_field in ("checkver", "autoupdate"):
        manifest.pop(release_field, None)
    return manifest


def pack_image(package, path, name):
    # Hash the actual byte stream that goes into the ZIP, not a second read of the stage.
    entry = ZipInfo.from_file(path, name)
    entry.compress_type = ZIP_DEFLATED
    digest = byte_digest()
    with path.open("rb") as image, package.open(entry, "w") as zipped:
        for block in iter(lambda: image.read(1024 * 1024), b""):
            digest.update(block)
            zipped.write(block)
    return {"sha256": digest.hexdigest()}


def package_fixture(source, dest, signing_key):
    """Write one ZIP. The caller owns the ephemeral key; there is no signing CLI."""
    for name in IMAGES:
        with (source / name).open("rb") as image:
            try:
                machine = pe_machine(image)
            except ValueError as error:
                raise RuntimeError(f"{name} must be a Windows x64 image") from error
            if machine != 0x8664:
                raise RuntimeError(f"{name} must be a Windows x64 image")
    hashes = {name: sha256(source / name) for name in IMAGES}
    body = encode_runtime_manifest(hashes).encode("utf-8")
    (source / RUNTIME_MANIFEST).write_bytes(body)
    (source / SIGNATURE).write_bytes(signing_key.sign(body))
    archive = dest / ARCHIVE
    binaries = {}
    with ZipFile(archive, "x", compression=ZIP_DEFLATED) as package:
        for path in sorted(source.rglob("*")):
            if not path.is_file():
                continue
            name = path.relative_to(source).as_posix()
            if name in hashes:
                binaries[name] = pack_image(package, path, name)
            else:
                package.write(path, name)
    identity = verify_generation_manifest(source, binaries)
    with ZipFile(archive) as package:
        build_cef.verify(package.read)
    (dest / "laztty.json").write_text(json.dumps(fixture_manifest(archive), indent=2) + "\n", encoding="utf-8")
    return archive, identity


def build_fixture(dest, signing_key, image_version, env):
    dest.mkdir()
    client = cargo_image("laztty", "client", image_version, env)
    server = cargo_image("laztty-server", "server-bin", image_version, env)
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        stage_distribution(client, "x64", stage, env)
        (stage / SERVER_IMAGE).write_bytes(server)
        return package_fixture(stage, dest, signing_key)


def verify_installed(archive, installed, shims):
    with ZipFile(archive) as package:
        for name in PAIR_FILES:
            if (installed / name).read_bytes() != package.read(name):
                raise RuntimeError(f"Scoop install does not match the ZIP: {name}")
    if not (shims / "laztty.exe").is_file() or any(shims.glob("laztty-server.*")):
        raise RuntimeError("Expected only the public Laztty executable shim")
    # The existing test_scoop_package.py also runs the installed shim.


def scoop_smoke(archive):
    scoop = ROOT / "target/scoop"
    script = scoop / "apps/scoop/current/bin/scoop.ps1"
    subprocess.run([sys.executable, str(ROOT / "tools/test_scoop_package.py"), str(archive.parent),
                    str(script)], cwd=ROOT, check=True)
    verify_installed(archive, scoop / "apps/laztty/current", scoop / "shims")


def build_development(dest):
    """Build a single non-publishable generation, reusing the signed fixture layout."""
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    key = Ed25519PrivateKey.generate()
    return build_fixture(dest, key, "8.1", build_environment(key.public_key().public_bytes_raw().hex()))


def run_native(legacy, a, b, legacy_sha256):
    harness = ROOT / "tools/check_session_generations_windows.py"
    a_sha256 = sha256(a)
    for previous, previous_sha, candidate, candidate_sha in (
        (legacy, legacy_sha256, a, a_sha256), (a, a_sha256, b, sha256(b)),
    ):
        subprocess.run([sys.executable, str(harness), "--previous-zip", str(previous),
                        "--previous-sha256", previous_sha, "--zip", str(candidate),
                        "--sha256", candidate_sha], cwd=ROOT, check=True)
    subprocess.run([sys.executable, str(harness), "--previous-zip", str(a),
                    "--previous-sha256", a_sha256, "--zip", str(b), "--sha256", sha256(b),
                    "--save-and-exit"], cwd=ROOT, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path, help="new directory for non-release fixtures")
    parser.add_argument("--one-generation", action="store_true",
                        help="build one signed development ZIP, not a rollout or two-generation test")
    parser.add_argument("--check-scoop", action="store_true", help="run the isolated, pinned Scoop checkout")
    parser.add_argument("--check-managed-connect", action="store_true",
                        help="verify a signed pair in an elevated, isolated hosted job only")
    parser.add_argument("--expect-source", help="expected checked-out commit for managed connect")
    parser.add_argument("--expect-tree", help="expected checked-out tree for managed connect")
    parser.add_argument("--legacy-zip", type=Path, help="trusted previous single-executable release ZIP")
    parser.add_argument("--legacy-sha256", help="expected SHA-256 for --legacy-zip")
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("requires native x64 Windows and Rust MSVC")
    if (args.legacy_zip is None) != (args.legacy_sha256 is None):
        parser.error("--legacy-zip and --legacy-sha256 must be provided together")
    if args.one_generation and args.legacy_zip is not None:
        parser.error("--legacy-zip requires two generations")
    if args.check_managed_connect:
        if args.legacy_zip is not None or not args.expect_source or not args.expect_tree:
            parser.error("managed connect requires --expect-source and --expect-tree, without --legacy-zip")
        from split_managed_smoke import check_runner, verify_managed_pair, verify_source
        from windows_rollout_preflight import windows_in_job

        check_runner(windows_in_job, ctypes.windll.shell32.IsUserAnAdmin)
        verify_source(ROOT, args.expect_source, args.expect_tree)
    elif args.expect_source is not None or args.expect_tree is not None:
        parser.error("source pins are for --check-managed-connect only")
    if args.legacy_zip is not None:
        from windows_rollout_preflight import check_native_runner, verified_archive

        check_native_runner()
        try:
            args.legacy_zip = verified_archive(args.legacy_zip, args.legacy_sha256)
        except (OSError, ValueError) as error:
            parser.error(str(error))

    if args.one_generation:
        dest = args.out.resolve()
        dest.parent.mkdir(parents=True, exist_ok=True)
        archive, identity = build_development(dest)
        if args.check_scoop:
            scoop_smoke(archive)
        if args.check_managed_connect:
            proof = verify_managed_pair(archive, identity["generation_id"])
            verify_source(ROOT, args.expect_source, args.expect_tree)
            report = proof | dict(
                fixture_only=True,
                generation_id=identity["generation_id"],
                source_sha=args.expect_source,
                source_tree=args.expect_tree,
            )
            (dest / "smoke.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"{archive} ({identity['generation_id']})")
        return

    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    output = args.out.resolve()
    output.mkdir(parents=True)
    signing_key = Ed25519PrivateKey.generate()
    public_key = signing_key.public_key().public_bytes_raw().hex()
    env = build_environment(public_key)
    # Distinct MSVC links, not post-build edits. Reuse dependencies between A/B
    # and require a different signed generation rather than assuming one.
    a, first = build_fixture(output / "a", signing_key, "8.1", env)
    b, second = build_fixture(output / "b", signing_key, "8.2", env)
    del signing_key
    if any(first[image]["sha256"] == second[image]["sha256"] for image in ("client_image", "server_image")):
        raise RuntimeError("Both split executable roles must be distinct between generations")
    if args.check_scoop:
        scoop_smoke(b)
    if args.legacy_zip is not None:
        run_native(args.legacy_zip, a, b, args.legacy_sha256)
    report = {"fixture_only": True, "archives": {path.parent.name: {"sha256": sha256(path), "runtime": ident}
                                               for path, ident in ((a, first), (b, second))},
              "scoop_shim_checked": args.check_scoop,
              "native_rollout_checked": args.legacy_zip is not None}
    if args.check_managed_connect:
        proof = verify_managed_pair(a, first["generation_id"], stopping_archive=b,
                                    stopping_generation=second["generation_id"])
        verify_source(ROOT, args.expect_source, args.expect_tree)
        report["managed_connect"] = proof | dict(source_sha=args.expect_source, source_tree=args.expect_tree)
    (output / "fixture-report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
