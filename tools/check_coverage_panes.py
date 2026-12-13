"""Exercise the instrumented Windows host using the distribution's pane input checks."""

import argparse
import ctypes as ct
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

from distribution_desktop import pane_input
from distribution_desktop.bundle import RUNTIME, sha256
from distribution_desktop.window import check, input_desktop_name, set_thread_dpi


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--pane-input-fixture":
        return pane_input.child(Path(sys.argv[2]))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", type=Path, help="instrumented executable and staged ConPTY runtime")
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    stage = args.stage.resolve()
    binaries = {name: {"path": str(stage / name), "sha256": sha256(stage / name)} for name in RUNTIME}
    desktop = input_desktop_name()
    check(set_thread_dpi(ct.c_void_p(-4)))
    report = {"binaries": binaries}
    try:
        with TemporaryDirectory(prefix="laztty-panes-") as directory:
            pane_input.run(Path(directory) / "panes", Path(__file__).resolve(), binaries, args.output, report)
        if input_desktop_name() != desktop:
            raise RuntimeError("The Windows input desktop changed during verification")
    finally:
        (args.output / "probes.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
