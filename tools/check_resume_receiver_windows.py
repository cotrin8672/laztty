"""Run the server's OSC 7577 integration test beside the pinned ConPTY runtime."""

from contextlib import contextmanager
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import time

from build_windows import ROOT, VERSION, binary_arch, stage_conpty

TEST = "session_server::resume::tests::real_pty_reports_reach_only_the_local_receiver"


@contextmanager
def conpty_directory(prefix):
    tmp = TemporaryDirectory(prefix=prefix)
    try:
        yield Path(tmp.name)
    finally:
        # OpenConsole can hold its image briefly after the PTY closes.
        deadline = time.monotonic() + 5
        while True:
            try:
                tmp.cleanup()
                break
            except PermissionError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.05)


def main():
    # Use Cargo's target selection, not the most recently modified test binary.
    build = subprocess.run(
        ["cargo", "test", "--locked", "-p", "laztty", "--bin", "laztty", "--no-run",
         "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8", check=True,
    )
    (binary,) = (
        Path(item["executable"]) for item in map(json.loads, build.stdout.splitlines())
        if item["reason"] == "compiler-artifact" and item["target"]["name"] == "laztty"
        and item["target"]["kind"] == ["bin"] and item["profile"]["test"] and item["executable"]
    )
    with conpty_directory("laztty-receive-") as directory:
        exe = directory / "receiver-test.exe"
        shutil.copyfile(binary, exe)
        stage_conpty(exe.parent, binary_arch(exe.read_bytes()))
        print(f"ConPTY {VERSION}, {binary.name}", flush=True)
        result = subprocess.run(
            [exe, "--ignored", "--exact", TEST, "--color", "never", "--format", "pretty"],
            stdout=subprocess.PIPE, encoding="utf-8", timeout=75,
        )
        print(result.stdout, flush=True)
        result.check_returncode()
        if f"test {TEST} ... ok" not in result.stdout.splitlines():
            raise SystemExit("The bundled ConPTY receiver test did not run")


if __name__ == "__main__":
    main()
