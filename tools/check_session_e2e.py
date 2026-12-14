# /// script
# requires-python = ">=3.13"
# dependencies = ["pillow>=11.2", "psutil==7.2.2", "pywinpty==3.1.2"]
# ///
"""Run the distribution's recovery scenarios as a standard user on private desktops."""

import argparse
import re
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import traceback

from check_program_resume_windows import ALL_CASES, elevated
from check_windows_native import ROOT, external_environment


def run_suite(binary, out, env, log):
    start = time.monotonic()

    def run(tool, *args):
        print(f"[{time.monotonic() - start:.1f}s] Running {tool} {args}", file=log, flush=True)
        subprocess.run([sys.executable, f"tools/check_{tool}_windows.py", *args],
                       cwd=ROOT, env=env, check=True, stdout=log, stderr=subprocess.STDOUT)

    common = ("--managed-server", "--binary", binary)
    run("program_resume", *common, "--out", out / "resume",
        *(arg for case in ALL_CASES for arg in ("--case", case)))
    run("workspace_recovery", *common, "--out", out / "workspace")
    run("ordinary_launch", *common, "--out", out / "ordinary")
    for mode in ("blur", "split-blur"):
        run("shared_webview", *common, "--view", binary.with_name("laztty-view.exe"),
            "--out", out / mode, "--" + mode)
    run("neovim_resume")


def standard_user(binary, out):
    # Match PowerShell's own Start-UnelevatedProcess. runas returns before its
    # child, so wait for the child's explicit result in this fresh directory.
    cmd = subprocess.list2cmdline([sys.executable, str(Path(__file__).resolve()),
                                  str(binary), str(out), "--child"])
    subprocess.run(["runas.exe", "/trustlevel:0x20000", cmd], check=True)
    start = time.monotonic()
    while not (out / "finished").exists():
        limit = 14 * 60 if (out / "run.log").exists() else 45
        if time.monotonic() - start >= limit:
            raise TimeoutError(f"No E2E completion marker in {out}")
        time.sleep(1)
    print((out / "run.log").read_text(encoding="utf-8", errors="replace"))
    if (out / "finished").read_text() != "passed":
        raise RuntimeError("Standard-user session E2E failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    binary, out = args.binary.resolve(strict=True), args.out.resolve()
    if not args.child:
        out.mkdir(parents=True)
        if elevated():
            return standard_user(binary, out)
    result = "failed"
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
                env = external_environment(Path(directory), ("nvim", "nu"))
                env["PYTHONUTF8"] = "1"
                run_suite(binary, out, env, log)
            result = "passed"
        except Exception:
            traceback.print_exc(file=log)
    if args.child:
        (out / "status.tmp").write_text(result)
        (out / "status.tmp").rename(out / "finished")
    else:
        print((out / "run.log").read_text(encoding="utf-8", errors="replace"))
    if result != "passed":
        raise SystemExit(1)


if __name__ == "__main__":
    main()
