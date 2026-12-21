# /// script
# requires-python = ">=3.13"
# dependencies = ["pillow>=11.2", "psutil==7.2.2", "pywinpty==3.1.2", "cbor2>=5.6,<6"]
# ///
"""Run the distribution's recovery scenarios as a standard user on private desktops."""

import argparse
import json
import re
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import traceback

from check_windows_native import ROOT, external_environment

PROGRAM_SHARDS = ("resume-1", "resume-2", "resume-3")
SHARDS = ("session", *PROGRAM_SHARDS)


def program_cases(all_cases, shard):
    if not all_cases or len(set(all_cases)) != len(all_cases):
        raise ValueError(f"Expected unique program recovery cases: {all_cases}")
    if shard is None:
        return all_cases
    if shard == "session":
        return ()
    cases = all_cases[PROGRAM_SHARDS.index(shard)::len(PROGRAM_SHARDS)]
    if not cases:
        raise ValueError(f"No program recovery cases for {shard}")
    return cases


def collect_reports(root, result):
    logs = root / "standard-user"
    parts = []
    for shard in SHARDS:
        log = logs / f"{shard}.log"
        data = log.read_bytes()
        if not data.strip():
            raise RuntimeError(f"Empty desktop log: {log}")
        parts.append(data)
    (logs / "run.log").write_bytes(b"".join(parts))
    if result != "success":
        raise RuntimeError(f"Desktop E2E matrix result: {result}")
    if json.loads((root / "result.json").read_text(encoding="utf-8"))["passed"] is not True:
        raise RuntimeError("Desktop motion and pane input did not pass")
    for mode in ("ask", "off"):
        report = json.loads((root / "program-resume" / mode / "result.json").read_text(encoding="utf-8"))
        if "error" in report or report.get("managed_server") is not True:
            raise RuntimeError(f"Invalid elevated recovery result for {mode}")


def run_suite(binary, out, env, log, all_cases, shard, bridge_fixture=None):
    start = time.monotonic()

    def run(tool, *args):
        print(f"[{time.monotonic() - start:.1f}s] Running {tool} {args}", file=log, flush=True)
        subprocess.run([sys.executable, f"tools/check_{tool}_windows.py", *args],
                       cwd=ROOT, env=env, check=True, stdout=log, stderr=subprocess.STDOUT)

    common = ("--managed-server", "--binary", binary)
    cases = program_cases(all_cases, shard)
    if cases:
        run("program_resume", *common, "--out", out / "resume",
            *(arg for case in cases for arg in ("--case", case)))
        completed = {path.parent.name for path in (out / "resume").glob("*/result.json")}
        if completed != set(cases):
            raise RuntimeError(f"Expected recovery results for {cases}, got {sorted(completed)}")
        if shard is not None:
            return
    run("workspace_recovery", *common, "--out", out / "workspace")
    run("ordinary_launch", *common, "--out", out / "ordinary")
    # This suite runs under a standard account, which must not switch or
    # restore the interactive desktop. The smoke still checks real clicks.
    bridge = ("--bridge-fixture", bridge_fixture) if bridge_fixture else ()
    run("orzma_apc", binary, out / "orzma-apc", "--unicode", *bridge)
    run("neovim_resume")


def main():
    from check_program_resume_windows import ALL_CASES, elevated

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--shard", choices=SHARDS, help="CI subset (default: full suite)")
    parser.add_argument("--orzma-bridge-fixture", type=Path, help="prebuilt SSH relay for the Orzma smoke")
    args = parser.parse_args()
    binary, out = args.binary.resolve(strict=True), args.out.resolve()
    out.mkdir(parents=True)
    with (out / "run.log").open("x", encoding="utf-8") as log:
        try:
            if elevated():
                raise RuntimeError("Recovery E2E requires a non-elevated process")
            # Record the integrity label without logging account or group names.
            groups = subprocess.check_output(["whoami.exe", "/groups", "/fo", "csv"])
            label = re.search(rb"S-1-16-\d+", groups)
            print("TokenElevation=0, integrity:", label[0].decode() if label else "unknown",
                  file=log, flush=True)
            if not __debug__:
                raise RuntimeError("Recovery E2E requires Python assertions")
            with TemporaryDirectory(prefix="laztty-apps-") as directory:
                apps = ("nu",) if args.shard in PROGRAM_SHARDS else ("nvim", "nu")
                env = external_environment(Path(directory), apps)
                env["PYTHONUTF8"] = "1"
                run_suite(binary, out, env, log, ALL_CASES, args.shard, args.orzma_bridge_fixture)
        except Exception:
            traceback.print_exc(file=log)
            raise
    print((out / "run.log").read_text(encoding="utf-8", errors="replace"))


if __name__ == "__main__":
    main()
