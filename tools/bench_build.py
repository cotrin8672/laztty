"""Compare Cargo development dependency debug-info settings on a frozen source copy."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import tempfile
import time


def build(source, target):
    env = dict(os.environ, CARGO_TARGET_DIR=str(target))
    started = time.perf_counter()
    subprocess.run(
        ["cargo", "build", "--locked", "--offline", "-p", "laztty"],
        cwd=source, env=env, check=True,
    )
    return time.perf_counter() - started


def compare(root, work, pairs):
    snapshot = work / "source"
    snapshot.mkdir()
    for name in ("Cargo.toml", "Cargo.lock"):
        shutil.copy2(root / name, snapshot / name)
    lock_digest = hashlib.sha256((snapshot / "Cargo.lock").read_bytes()).hexdigest()
    print(f"Frozen Cargo.lock SHA-256 {lock_digest}", flush=True)
    shutil.copytree(root / "crates", snapshot / "crates", ignore=shutil.ignore_patterns("target"))
    if (root / ".cargo").is_dir():
        shutil.copytree(root / ".cargo", snapshot / ".cargo")
    manifest = snapshot / "Cargo.toml"
    # Remove only this benchmark's optional dependency debug setting.
    profile = '[profile.dev.package."*"]\ndebug = false'
    baseline = re.sub(
        r'(?m)^\[profile\.dev\.package\."\*"\]\ndebug = false\n?',
        "",
        manifest.read_text(encoding="utf-8"),
    ).rstrip() + "\n"
    host = snapshot / "crates/laztty/src/host.rs"
    original = host.read_bytes()
    prompt = b'wide("laztty")'
    assert prompt in original, "update benchmark's window title edit for the current host"
    records = {"default": [], "deps-no-debug": []}
    for pair in range(pairs):
        order = list(records) if pair % 2 == 0 else list(reversed(records))
        for mode in order:
            print(f"\nPair {pair+1}, {mode}", flush=True)
            manifest.write_text(
                baseline + ("\n" + profile + "\n" if mode == "deps-no-debug" else ""),
                encoding="utf-8",
            )
            host.write_bytes(original)
            target = work / f"target-{pair}-{mode}"
            cold = build(snapshot, target)
            noop = build(snapshot, target)
            edits = []
            for n in range(3):
                host.write_bytes(original.replace(prompt, f'wide("build-test-{n}")'.encode(), 1))
                edits.append(build(snapshot, target))
            logical_bytes = sum(p.stat().st_size for p in target.rglob("*") if p.is_file())
            records[mode].append((cold, noop, statistics.median(edits), logical_bytes / 2**20))
            print(f"clean {cold:.2f}s, no-op {noop:.2f}s, edits {[round(e,2) for e in edits]}s, {logical_bytes/2**20:.1f} MiB", flush=True)
            if target.resolve().parent != work.resolve():
                raise RuntimeError(f"target outside temporary workspace: {target}")
            shutil.rmtree(target)
    print("\nProfile | clean s | no-op s | one-file edit s | target MiB")
    for mode, trials in records.items():
        print(mode, *(f"{statistics.median(values):.2f}" for values in zip(*trials)), sep=" | ")
    if hashlib.sha256((root / "Cargo.lock").read_bytes()).hexdigest() != lock_digest:
        print("The workspace lockfile changed during measurement; results refer to the frozen digest above.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pairs", type=int, default=2, help="number of paired clean builds")
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("--pairs must be at least one")
    with tempfile.TemporaryDirectory(prefix="laztty-build-") as tmp:
        compare(Path(__file__).resolve().parents[1], Path(tmp), args.pairs)
