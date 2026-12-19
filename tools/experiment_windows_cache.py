"""One-off read-only CI evidence for #232 and #234. Never merged or released."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from time import monotonic

from windows_warm_owner import owner


def output(*argv):
    return subprocess.check_output(argv, text=True, encoding="utf-8").strip()


def stage(target, label):
    started = monotonic()
    env = {**os.environ, "CARGO_TARGET_DIR": str(target), "CARGO_TERM_COLOR": "never"}
    run = subprocess.run(["cargo", "+stable", "test", "--locked", "--workspace", "--no-run"],
                         env=env, capture_output=True)
    log = run.stderr.decode("utf-8", errors="replace")
    print(log[-2500:], flush=True)
    run.check_returncode()
    crates = re.findall(r"^\s*Compiling (\S+) ", log, flags=re.M)
    result = dict(stage=label, seconds=round(monotonic()-started, 2), compiled=len(crates),
                  crates=sorted(set(crates)), test_executables=log.count("Executable "))
    print("[cache-stage] "+json.dumps(result), flush=True)
    return result


def keys():
    return dict(legacy=hashlib.sha256(Path("Cargo.lock").read_bytes()).hexdigest(),
                sources=output(sys.executable, "tools/windows_cargo_cache_key.py", "sources"),
                graph=output(sys.executable, "tools/windows_cargo_cache_key.py", "build"))


def main():
    root = Path(os.environ["CARGO_TARGET_DIR"]).resolve()
    original = output("git", "rev-parse", "HEAD")
    before = keys()
    stage(root, "prepare-seed")
    # Exactly the repository's normal pre-save cleanup; disk-only seed.
    subprocess.run(["cargo", "+stable", "clean", "--workspace", "--frozen", "--target-dir", str(root)], check=True)
    crate = Path("crates") / "ci-local-key-probe"
    (crate/"src").mkdir(parents=True)
    (crate/"Cargo.toml").write_text('[package]\nname="ci-local-key-probe"\nversion="0.0.0"\nedition="2024"\n')
    (crate/"src/lib.rs").write_text("pub const PROBE: usize = 1;\n")
    p=Path("Cargo.toml")
    p.write_text(p.read_text().replace("members = [\n", 'members = [\n    "crates/ci-local-key-probe",\n', 1))
    subprocess.run(["cargo", "+stable", "metadata", "--offline", "--format-version", "1",
                    "--filter-platform", "x86_64-pc-windows-msvc"], stdout=subprocess.DEVNULL, check=True)
    after = keys()
    print("[cache-keys] "+json.dumps([before, after]), flush=True)
    assert before["legacy"] != after["legacy"] and before["sources"] == after["sources"] and before["graph"] == after["graph"]
    # The old dev cache falls back only within the same lock checksum. There
    # is no saved build for this never-published, workspace-only lock change.
    # Run that cold path and the warm path on the same modified workspace;
    # both use real Cargo, same machine/toolchain/features. No cache is saved.
    cold = Path(os.environ["RUNNER_TEMP"]) / "unseen-legacy-lock"
    assert not cold.exists()
    a=stage(cold,"legacy-cold-after-internal-change")
    b=stage(root,"candidate-warm-after-same-change")
    assert b["compiled"] < a["compiled"] and b["test_executables"] == a["test_executables"] > 0
    subprocess.run(["git","add","--","Cargo.toml","Cargo.lock",str(crate)],check=True)
    subprocess.run(["git","-c","user.name=CI probe","-c","user.email=ci@users.noreply.github.com",
                    "commit","-m","Local-only cache-probe fixture"],check=True)
    env=dict(os.environ,GITHUB_EVENT_NAME="push",GITHUB_REF="refs/heads/dev",PUSH_BEFORE=original,
             GITHUB_SHA=output("git","rev-parse","HEAD"))
    outcome = owner(env)
    assert outcome == "quality" and owner(dict(env,GITHUB_EVENT_NAME="workflow_dispatch")) == "warmer"
    print("[warm-route] simulated native dev push: "+outcome+"; standalone manual: warmer",flush=True)


if __name__ == "__main__":
    main()
