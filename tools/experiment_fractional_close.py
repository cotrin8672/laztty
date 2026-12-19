# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Disposable A/B, preserving all existing assertions and instrumenting GUI shutdown only."""
import os
import sys
from time import monotonic
from unittest.mock import patch

import check_distribution_desktop as probe
from distribution_desktop import window as win


class TracedWindow(win.PrivateWindow):
    def close(self):
        start = monotonic()
        post, terminate = win.post, win.terminate

        def log_post(hwnd, message, wp, lp):
            result = post(hwnd, message, wp, lp)
            if message == 0x0010:
                print(f"close WM_CLOSE hwnd={hwnd} posted={bool(result)}", flush=True)
            return result

        def log_terminate(process, status):
            print(f"close harness forced terminate after {monotonic()-start:.3f}s", flush=True)
            return terminate(process, status)

        with patch.object(win, "post", log_post), patch.object(win, "terminate", log_terminate):
            status = super().close()
        print(f"close process status={status} duration={monotonic()-start:.3f}s", flush=True)
        return status


if os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
    raise SystemExit("Hosted Windows diagnostics only")
mode = sys.argv.pop(1)
if mode not in {"aligned", "unaligned"}:
    raise SystemExit("Unknown comparison mode")
with patch.object(probe, "PrivateWindow", TracedWindow):
    if mode == "unaligned":
        with patch.object(win, "use_hosted_cursor_alignment", lambda _enabled: False):
            raise SystemExit(probe.main())
    raise SystemExit(probe.main())
