"""Use exit-time counters for self-contained Windows unit suites.

Other harnesses can kill instrumented helpers: preserve their continuous
profile, and leave the separately staged E2E executable untouched.
"""
import os
from pathlib import Path
import re
import subprocess
import sys


def profile_for(executable, profile):
    suite = re.fullmatch(
        r"laztty_(core|display|geometry|render|session|wire)-[0-9a-f]+\.exe",
        Path(executable).name, re.ASCII,
    )
    if not suite:
        return profile
    path = Path(profile)
    # cargo-llvm-cov 0.9.4 prefixes %c when --continuous-mode is active.
    if path.name != "%claztty-%8m.profraw":
        raise ValueError(f"unexpected continuous profile name: {path.name}")
    return str(path.with_name(f"laztty-{suite[1]}-exit-%8m.profraw"))


def main(argv):
    env = os.environ.copy()
    env["LLVM_PROFILE_FILE"] = profile_for(argv[0], env["LLVM_PROFILE_FILE"])
    return subprocess.run(argv, env=env, check=False).returncode


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
