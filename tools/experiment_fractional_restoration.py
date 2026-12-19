# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Disposable verification: fail after the aligned click and require restoration."""
import ctypes as ct
from ctypes import wintypes as wt
import json
import os
from pathlib import Path
import sys
from unittest.mock import patch

import check_distribution_desktop as probe
from distribution_desktop import window as win

INJECTED = "injected failure after the owned hosted click"
original = probe.verify_click


def fail_after_post(window, browser, before, results, name, point, expected, *, click=None):
    if name != "fractional-webview":
        return original(window, browser, before, results, name, point, expected, click=click)
    if win.input_desktop_name() != window.desktop_name or click is None:
        raise RuntimeError("alignment was not active during the rehearsal")
    if tuple(click(point)) != (512, 513, 514):
        raise RuntimeError("expected an unmodified native click")
    raise RuntimeError(INJECTED)


if os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
    raise SystemExit("Disposable GitHub hosted Windows only")
check_cursor = win.api(win.user32, "GetCursorPos", wt.BOOL, ct.POINTER(wt.POINT))
input_before = win.input_desktop_name()
first, last = wt.POINT(), wt.POINT()
win.check(check_cursor(ct.byref(first)))
with patch.object(probe, "verify_click", fail_after_post):
    status = probe.main()
win.check(check_cursor(ct.byref(last)))
out = Path(sys.argv[sys.argv.index("--output") + 1])
report = json.loads((out / "result.json").read_text(encoding="utf-8"))
if status != 1 or report["passed"] or INJECTED not in report.get("error", ""):
    raise SystemExit("Expected the injected failure, not a pass or another error")
if input_before != win.input_desktop_name() or (first.x, first.y) != (last.x, last.y):
    raise SystemExit("Input desktop or cursor was not restored after the injected failure")
print("Observed the injected failure; original input desktop and cursor restored.")
