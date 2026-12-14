# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Compare direct Windows argv with portable-pty and check eight OSC 7577 frames.

cargo build --locked -p laztty-core --example resume_probe
uv run --script tools/check_resume_launch_windows.py target/debug/examples/resume_probe.exe
"""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from build_windows import VERSION, binary_arch, stage_conpty


def run_probe(command, **kwargs):
    try:
        return subprocess.run(command, **kwargs)
    except subprocess.TimeoutExpired:
        # TimeoutExpired includes the full command line.
        raise SystemExit("Probe timed out") from None
    except OSError:
        raise SystemExit("Probe launch failed") from None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--system", action="store_true", help="check argv with the Windows inbox ConPTY and report OSC transport")
    parser.add_argument("--require-argv0", action="store_true", help="fail if ConPTY rewrites argv[0]")
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("Windows required")

    with TemporaryDirectory(prefix="resume probe ") as tmp:
        root = Path(tmp).resolve()
        exe = root / "probe.exe"
        shutil.copyfile(args.binary, exe)
        # The original probe doubles as the same-name executable in the cwd.
        for directory in (root / "A", root / "B"):
            directory.mkdir()
            shutil.copyfile(exe, directory / exe.name)
        env = os.environ.copy()
        if args.system:
            env["LAZTTY_PROBE_SYSTEM"] = "1"
            env["PATH"] = str(Path(os.environ["SystemRoot"]) / "System32")
            print("System ConPTY", flush=True)
        else:
            env.pop("LAZTTY_PROBE_SYSTEM", None)
            stage_conpty(root, binary_arch(exe.read_bytes()))
            print(f"ConPTY package {VERSION}", flush=True)
        env.pop("LAZTTY_PROBE_IMAGE", None)
        env.pop("LAZTTY_PROBE_PTY", None)
        env.pop("OSC7577_TOKEN", None)
        direct = run_probe(
            [exe.name, "", ";", "$(abc)", "with space\\", 'a"b', "日本語"],
            executable=exe,
            env={**env, "LAZTTY_PROBE_IMAGE": str(exe)},
            timeout=10,
        )
        if direct.returncode:
            raise SystemExit("Direct launch failed to preserve image and argv")
        print("Direct launch: image and all seven arguments matched", flush=True)
        result = run_probe([exe], cwd=root, env=env, timeout=30)
        if result.returncode == 2 and not args.require_argv0:
            print("Resume blocked: argv[0] mismatch (use --require-argv0 to enforce)")
            return
        raise SystemExit(result.returncode)


if __name__ == "__main__":
    main()
