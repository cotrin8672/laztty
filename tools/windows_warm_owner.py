"""Decide only whether the optional dev-push coverage cache warmer is needed."""
import os
import re
import subprocess

from ci_quality_checks import required_jobs


def quality_will_build(paths):
    # Do not assume a particular verified-merge outcome. In case of doubt,
    # warm normally rather than relying on an optional measurement.
    return all("host-coverage" in required_jobs(plan, "push", paths) for plan in ("all", "reused"))


def owner(env):
    if env.get("GITHUB_EVENT_NAME") != "push" or env.get("GITHUB_REF") != "refs/heads/dev":
        return "warmer"
    bounds = (env.get("PUSH_BEFORE", ""), env.get("GITHUB_SHA", ""))
    if not all(re.fullmatch("[a-f0-9]{40}", rev) and rev != "0"*40 for rev in bounds):
        return "warmer"
    diff = subprocess.run(["git", "diff", "--no-renames", "--name-only", "-z", *bounds, "--"],
                          capture_output=True)
    if diff.returncode:
        return "warmer"
    paths = os.fsdecode(diff.stdout).split("\0")
    return "quality" if quality_will_build(paths) else "warmer"


if __name__ == "__main__":
    print(owner(os.environ))
