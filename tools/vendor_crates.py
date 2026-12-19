#!/usr/bin/env python3
"""Manage vendored upstream crates and their `.patch` files under `vendor/`.

Usage:
    python tools/vendor_crates.py check [portable-pty|libghostty-vt|all]
    python tools/vendor_crates.py diff [portable-pty|libghostty-vt|all]
    python tools/vendor_crates.py update <portable-pty|libghostty-vt> [--ref <version-or-rev>]
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request


REPO_ROOT = Path(__file__).resolve().parent.parent
VENDOR_ROOT = REPO_ROOT / "vendor"
USER_AGENT = "laztty-vendor-crates"


@dataclass(frozen=True)
class VendorSpec:
    name: str
    kind: str  # "crates.io" or "github"
    upstream_name: str
    default_ref: str
    sha256: str | None
    subdir: str | None
    prune_paths: tuple[str, ...]
    copy_from_archive: tuple[tuple[str, str], ...] = ()

    @property
    def vendor_dir(self) -> Path:
        return VENDOR_ROOT / self.name

    @property
    def patch_file(self) -> Path:
        return VENDOR_ROOT / f"{self.name}.patch"

    def archive_url(self, ref: str) -> str:
        if self.kind == "crates.io":
            return f"https://static.crates.io/crates/{self.upstream_name}/{self.upstream_name}-{ref}.crate"
        if self.kind == "github":
            return f"https://github.com/{self.upstream_name}/archive/{ref}.tar.gz"
        raise ValueError(f"unsupported vendor kind: {self.kind}")

    def extracted_root_name(self, ref: str) -> str:
        if self.kind == "crates.io":
            return f"{self.upstream_name}-{ref}"
        if self.kind == "github":
            repo = self.upstream_name.split("/")[-1]
            return f"{repo}-{ref}"
        raise ValueError(f"unsupported vendor kind: {self.kind}")


SPECS: dict[str, VendorSpec] = {
    "portable-pty": VendorSpec(
        name="portable-pty",
        kind="crates.io",
        upstream_name="portable-pty",
        default_ref="0.9.0",
        sha256="b4a596a2b3d2752d94f51fac2d4a96737b8705dddd311a32b9af47211f08671e",
        subdir=None,
        prune_paths=(
            ".cargo_vcs_info.json",
            "Cargo.lock",
            "Cargo.toml.orig",
            "examples",
        ),
    ),
    "libghostty-vt": VendorSpec(
        name="libghostty-vt",
        kind="github",
        upstream_name="Uzaaft/libghostty-rs",
        default_ref="89a9fb1ff115026ec3c0c52953f9fe8ba520b96c",
        sha256=None,
        subdir="crates/libghostty-vt",
        prune_paths=("tests",),
        copy_from_archive=(("LICENSE", "LICENSE"),),
    ),
}


def download_archive(url: str, dest: Path, expected_sha256: str | None) -> None:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req) as resp, dest.open("wb") as out:
        shutil.copyfileobj(resp, out)
    if expected_sha256 is not None:
        actual = hashlib.sha256(dest.read_bytes()).hexdigest()
        if actual != expected_sha256:
            raise RuntimeError(
                f"SHA-256 mismatch for {url}: expected {expected_sha256}, got {actual}"
            )


def prepare_upstream_tree(
    spec: VendorSpec,
    archive_path: Path,
    ref: str,
    dest_dir: Path,
) -> None:
    with tempfile.TemporaryDirectory() as extract_tmp:
        extract_root = Path(extract_tmp)
        with tarfile.open(archive_path, "r:gz") as tf:
            tf.extractall(extract_root, filter="data")

        repo_dir = extract_root / spec.extracted_root_name(ref)
        if not repo_dir.is_dir():
            candidates = [p for p in extract_root.iterdir() if p.is_dir()]
            if len(candidates) != 1:
                raise RuntimeError(f"unexpected archive layout in {archive_path}")
            repo_dir = candidates[0]

        src_dir = repo_dir / spec.subdir if spec.subdir else repo_dir
        if not src_dir.is_dir():
            raise RuntimeError(f"subdir {spec.subdir!r} not found in {archive_path}")

        shutil.copytree(src_dir, dest_dir)
        for rel_src, rel_dst in spec.copy_from_archive:
            src_file = repo_dir / rel_src
            if src_file.is_file():
                dst_file = dest_dir / rel_dst
                dst_file.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src_file, dst_file)

    prune_tree(dest_dir, spec.prune_paths)


def prune_tree(root: Path, rel_paths: tuple[str, ...]) -> None:
    for rel in rel_paths:
        target = root / rel
        if target.is_dir():
            shutil.rmtree(target)
        elif target.exists():
            target.unlink()


def compute_patch(upstream_dir: Path, vendor_dir: Path) -> str:
    with tempfile.TemporaryDirectory() as stage_tmp:
        stage = Path(stage_tmp)
        shutil.copytree(upstream_dir, stage / "a")
        shutil.copytree(vendor_dir, stage / "b")
        proc = subprocess.run(
            [
                "git",
                "diff",
                "--no-index",
                "--no-prefix",
                "--binary",
                "--",
                "a",
                "b",
            ],
            cwd=stage,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
        )
        if proc.returncode not in (0, 1):
            raise RuntimeError(f"git diff failed ({proc.returncode}): {proc.stderr}")
        return proc.stdout


def apply_patch(target_dir: Path, patch_file: Path) -> None:
    patch_text = patch_file.read_text(encoding="utf-8")
    if not patch_text.strip():
        return
    proc = subprocess.run(
        [
            "git",
            "apply",
            "--whitespace=nowarn",
            "-p1",
            str(patch_file.resolve()),
        ],
        cwd=target_dir,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"git apply failed for {patch_file.name}:\n{proc.stderr or proc.stdout}"
        )


def verify_trees_equal(expected_dir: Path, actual_dir: Path) -> str | None:
    diff = compute_patch(expected_dir, actual_dir)
    return diff if diff else None


def fetch_and_prepare(spec: VendorSpec, ref: str, dest_dir: Path) -> None:
    expected_sha = spec.sha256 if ref == spec.default_ref else None
    with tempfile.TemporaryDirectory() as dl_tmp:
        archive = Path(dl_tmp) / "upstream.tar.gz"
        download_archive(spec.archive_url(ref), archive, expected_sha)
        prepare_upstream_tree(spec, archive, ref, dest_dir)


def resolve_targets(target: str) -> list[VendorSpec]:
    if target == "all":
        return list(SPECS.values())
    if target not in SPECS:
        raise SystemExit(f"unknown crate: {target} (choose from {', '.join(SPECS)}, all)")
    return [SPECS[target]]


def cmd_diff(target: str) -> int:
    for spec in resolve_targets(target):
        with tempfile.TemporaryDirectory() as tmp:
            upstream_dir = Path(tmp) / "upstream"
            fetch_and_prepare(spec, spec.default_ref, upstream_dir)
            patch = compute_patch(upstream_dir, spec.vendor_dir)
        spec.patch_file.write_text(patch, encoding="utf-8", newline="\n")
        print(f"wrote {spec.patch_file.relative_to(REPO_ROOT)} ({len(patch.splitlines())} lines)")
    return 0


def cmd_check(target: str) -> int:
    failed = False
    for spec in resolve_targets(target):
        if not spec.patch_file.is_file():
            print(f"MISSING patch file: {spec.patch_file}", file=sys.stderr)
            failed = True
            continue
        with tempfile.TemporaryDirectory() as tmp:
            rebuilt_dir = Path(tmp) / "rebuilt"
            fetch_and_prepare(spec, spec.default_ref, rebuilt_dir)
            apply_patch(rebuilt_dir, spec.patch_file)
            drift = verify_trees_equal(rebuilt_dir, spec.vendor_dir)
        if drift:
            print(
                f"DRIFT detected in {spec.vendor_dir.relative_to(REPO_ROOT)} "
                f"vs upstream {spec.default_ref} + {spec.patch_file.name}:",
                file=sys.stderr,
            )
            print(drift, file=sys.stderr)
            failed = True
        else:
            print(f"OK: {spec.name} ({spec.default_ref}) matches {spec.patch_file.name}")
    return 1 if failed else 0


def cmd_update(target: str, ref: str | None) -> int:
    if target == "all":
        raise SystemExit("update requires a single crate name (not 'all')")
    spec = resolve_targets(target)[0]
    chosen_ref = ref or spec.default_ref
    with tempfile.TemporaryDirectory() as tmp:
        rebuilt_dir = Path(tmp) / "rebuilt"
        fetch_and_prepare(spec, chosen_ref, rebuilt_dir)
        if spec.patch_file.is_file():
            apply_patch(rebuilt_dir, spec.patch_file)
        if spec.vendor_dir.exists():
            shutil.rmtree(spec.vendor_dir)
        shutil.copytree(rebuilt_dir, spec.vendor_dir)
    print(f"updated {spec.vendor_dir.relative_to(REPO_ROOT)} from {chosen_ref}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_check = sub.add_parser("check", help="Verify vendored trees match upstream + .patch")
    p_check.add_argument("target", nargs="?", default="all")

    p_diff = sub.add_parser("diff", help="Regenerate vendor/<crate>.patch from upstream")
    p_diff.add_argument("target", nargs="?", default="all")

    p_update = sub.add_parser("update", help="Re-vendor a crate from upstream and apply .patch")
    p_update.add_argument("target", choices=sorted(SPECS))
    p_update.add_argument("--ref", default=None, help="Upstream version or git revision")

    args = parser.parse_args(argv)
    if args.command == "check":
        return cmd_check(args.target)
    if args.command == "diff":
        return cmd_diff(args.target)
    if args.command == "update":
        return cmd_update(args.target, args.ref)
    raise AssertionError(f"unhandled command: {args.command}")


if __name__ == "__main__":
    raise SystemExit(main())
