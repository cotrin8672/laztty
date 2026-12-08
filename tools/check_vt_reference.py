# /// script
# requires-python = ">=3.11"
# dependencies = ["pyte==0.8.2", "wcwidth==0.2.13"]
# ///
"""Replay the common VT fixtures with an independent emulator."""

import json
from pathlib import Path

import pyte


def main():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/vt-reference.json"
    for case in json.loads(path.read_text(encoding="utf-8")):
        screen = pyte.Screen(case["cols"], case["rows"])
        pyte.Stream(screen).feed(case["stream"])
        observed = (screen.display, [screen.cursor.x, screen.cursor.y])
        expected = (case["display"], case["cursor"])
        if observed != expected:
            raise SystemExit(f"{case['name']}: expected {expected!r}, got {observed!r}")
        print(case["name"])


if __name__ == "__main__":
    main()
