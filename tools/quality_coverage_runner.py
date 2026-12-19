"""Use exit-time counters for the Windows core unit suite only.

Other harnesses can kill instrumented helpers: preserve their continuous
profile, and leave the separately staged E2E executable untouched.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic


def profile_for(executable, profile):
    if not re.fullmatch(r"laztty_core-[0-9a-f]+\.exe", Path(executable).name, re.ASCII):
        return profile
    path = Path(profile)
    # cargo-llvm-cov 0.9.4 prefixes %c when --continuous-mode is active.
    if path.name != "%claztty-%8m.profraw":
        raise ValueError(f"unexpected continuous profile name: {path.name}")
    return str(path.with_name("laztty-core-exit-%8m.profraw"))


def main(argv):
    env = os.environ.copy()
    env["LLVM_PROFILE_FILE"] = profile_for(argv[0], env["LLVM_PROFILE_FILE"])
    result = subprocess.run(argv, env=env, check=False).returncode
    if result or env["LLVM_PROFILE_FILE"] == os.environ["LLVM_PROFILE_FILE"]:
        return result
    # This commit lives ONLY on a measurement branch, never in the product PR.
    # Count the normal Cargo run above towards coverage. The repeated runs
    # use their own temp profiles: no duplicate counts or extra E2E evidence.
    with open(argv[0], "rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    for lap in range(21):
        mode = "baseline" if lap == 10 else "candidate"
        with TemporaryDirectory(prefix="cargo-profile-measure-") as tmp:
            profile = os.environ["LLVM_PROFILE_FILE"] if mode == "baseline" else env["LLVM_PROFILE_FILE"]
            child = dict(env, LLVM_PROFILE_FILE=str(Path(tmp) / Path(profile).name))
            started = monotonic()
            run = subprocess.run(argv, env=child, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            seconds = monotonic() - started
            out = run.stdout.decode("utf-8", errors="replace")
            count = re.search(r"test result: ok[.] (\d+) passed; 0 failed;", out)
            raws = list(Path(tmp).glob("*.profraw"))
            if run.returncode or not count or int(count[1]) == 0 or not any(p.stat().st_size for p in raws):
                sys.stderr.write(out)
                return run.returncode or 1
            print("[core-profile-pair] " + json.dumps(dict(lap=lap, mode=mode, seconds=round(seconds, 3),
                  passed=int(count[1]), sha256=digest, raw_files=len(raws))), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
