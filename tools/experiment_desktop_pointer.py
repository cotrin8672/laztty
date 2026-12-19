# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""One-off pointer diagnostics on the hosted Windows runner, using an unmodified release ZIP."""
from concurrent.futures import ThreadPoolExecutor
import ctypes as ct
from ctypes import wintypes as wt
from datetime import datetime
import json
import os
from pathlib import Path
import sys
from unittest.mock import patch

import check_distribution_desktop as probe
from distribution_desktop import window as win

MOVE, LEAVE, DOWN, UP = 0x200, 0x2A3, 0x201, 0x202
SWITCH_DESKTOP = 0x100

def forced_leave(window, point):
    window.require_owner()
    packet = win.pack_point(*point)
    messages = (MOVE, LEAVE, DOWN, UP)
    for message in messages:
        win.check(win.post(window.hwnd, message, int(message == DOWN),
                           0 if message == LEAVE else packet))
    return messages


class Experiment(probe.Motion):
    def click(self, browser, name, offset, *, blocked=False):
        if name != "fractional-webview" or mode == "control":
            return super().click(browser, name, offset, blocked=blocked)
        if mode == "leave":
            with patch.object(self.window, "click", lambda point: forced_leave(self.window, point)):
                return super().click(browser, name, offset, blocked=blocked)
        return self.aligned_click(browser, name, offset)

    def aligned_click(self, browser, name, offset):
        window = self.window
        window.require_owner()
        original_click = window.click
        switch = win.api(win.user32, "SwitchDesktop", wt.BOOL, wt.HANDLE)
        open_desktop = win.api(win.user32, "OpenDesktopW", wt.HANDLE, wt.LPCWSTR,
                               wt.DWORD, wt.BOOL, wt.DWORD)
        set_cursor = win.api(win.user32, "SetCursorPos", wt.BOOL, ct.c_int, ct.c_int)
        get_cursor = win.api(win.user32, "GetCursorPos", wt.BOOL, ct.POINTER(wt.POINT))
        from_point = win.api(win.user32, "WindowFromPoint", wt.HWND, wt.POINT)
        root_window = win.api(win.user32, "GetAncestor", wt.HWND, wt.HWND, wt.UINT)
        original_name = win.input_desktop_name()
        previous_cursor = wt.POINT()
        win.check(get_cursor(ct.byref(previous_cursor)))
        original = win.check(win.open_input_desktop(0, False, SWITCH_DESKTOP))
        target = None
        switched = False
        try:
            assert window.desktop_name != original_name
            target = win.check(open_desktop(window.desktop_name, 0, False, SWITCH_DESKTOP))
            win.check(switch(target))
            switched = True
            assert win.input_desktop_name() == window.desktop_name
            window.focus_terminal()

            def align_then_post(point):
                win.check(win.set_thread_desktop(window.desktop))
                win.check(win.set_thread_dpi(ct.c_void_p(-4)))
                window.require_owner()
                screen = wt.POINT(*point)
                win.check(win.client_to_screen(window.hwnd, ct.byref(screen)))
                assert win.input_desktop_name() == window.desktop_name
                assert root_window(from_point(screen), 2) == window.hwnd, "click is not on the owned window"
                win.check(set_cursor(screen.x, screen.y))
                actual = wt.POINT()
                win.check(get_cursor(ct.byref(actual)))
                assert (actual.x, actual.y) == (screen.x, screen.y)
                assert root_window(from_point(actual), 2) == window.hwnd
                self.report["aligned_cursor"] = {
                    "api": "SetCursorPos + original PostMessage", "screen_point": [screen.x, screen.y],
                    "verified_owner": True, "private_desktop_became_input_desktop": True,
                }
                return original_click(point)

            with ThreadPoolExecutor(max_workers=1) as executor:
                def click(point):
                    return executor.submit(align_then_post, point).result()

                with patch.object(window, "click", click):
                    return super().click(browser, name, offset)
        finally:
            try:
                if switched:
                    win.check(switch(original))
                    assert win.input_desktop_name() == original_name
                    win.check(set_cursor(previous_cursor.x, previous_cursor.y))
                    self.report["aligned_cursor_restored"] = True
            finally:
                if target is not None:
                    win.close_desktop(target)
                win.close_desktop(original)


def summarize(output, original_status):
    report = json.loads((output / "result.json").read_text(encoding="utf-8"))
    click = report["clicks"].get("fractional-webview")
    if not click:
        raise RuntimeError("Did not reach the fractional probe; see preserved artifacts")
    start = datetime.fromisoformat(click["started_utc"])
    end = datetime.fromisoformat(click["sampled_utc"])
    log = (output / "webview-input.log").read_text(encoding="utf-8")
    rows = [line for line in log.splitlines() if start <= datetime.fromisoformat(line.split()[0]) <= end]
    has_down = any('kind="left_down"' in line for line in rows)
    has_up = any('kind="left_up"' in line for line in rows)
    has_leave = any('kind="leave"' in line for line in rows)
    sent = [line for line in rows if "WebView2 SendMouseInput" in line]
    summary = dict(mode=mode, original_status=original_status, host_px=click["host_px"],
                   messages=click["win32_messages"], native_down=has_down, native_up=has_up,
                   native_leave=has_leave, sends=len(sent), dom_clicks=click["events"],
                   pointer_events=click["pointer_events"], native=rows,
                   aligned_cursor=report.get("aligned_cursor"),
                   restored=report.get("aligned_cursor_restored", False))
    print(json.dumps(summary, indent=2), flush=True)
    (output / "comparison.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    if mode == "leave":
        assert original_status == 1 and "fractional-webview native WebView click" in report.get("error", "")
        assert has_down and has_up and has_leave and not sent and not click["events"], summary
        print("Reproduced native ingress without WebView2 forwarding after an explicit leave.")
    if mode == "align":
        assert summary["aligned_cursor"] and summary["restored"]
        assert has_down and has_up and len(sent) == 2 and len(click["events"]) == 1
    if mode != "leave" and original_status != 0:
        raise SystemExit(original_status)


if __name__ == "__main__":
    if os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise SystemExit("Run this experiment on a disposable GitHub-hosted Windows desktop only")
    if sys.flags.optimize:
        raise SystemExit("Safety checks require unoptimized Python")
    mode = sys.argv.pop(1)
    if mode not in ("control", "leave", "align"):
        raise SystemExit(f"Unknown experiment: {mode}")
    output = Path(sys.argv[sys.argv.index("--output") + 1])
    with patch.object(probe, "Motion", Experiment):
        result = probe.main()
    summarize(output, result)
