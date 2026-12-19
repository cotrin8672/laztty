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
MOUSEEVENTF_MOVE, MOUSEEVENTF_DOWN, MOUSEEVENTF_UP = 1, 2, 4


class MouseInput(ct.Structure):
    _fields_ = [("x", wt.LONG), ("y", wt.LONG), ("data", wt.DWORD),
                ("flags", wt.DWORD), ("time", wt.DWORD), ("extra", ct.c_size_t)]


class Input(ct.Structure):
    # MOUSEINPUT is the largest member of the Win32 INPUT union.
    _fields_ = [("type", wt.DWORD), ("mouse", MouseInput)]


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
        return self.device_click(browser, name, offset)

    def device_click(self, browser, name, offset):
        window = self.window
        window.require_owner()
        switch = win.api(win.user32, "SwitchDesktop", wt.BOOL, wt.HANDLE)
        open_desktop = win.api(win.user32, "OpenDesktopW", wt.HANDLE, wt.LPCWSTR,
                               wt.DWORD, wt.BOOL, wt.DWORD)
        foreground = win.api(win.user32, "GetForegroundWindow", wt.HWND)
        set_cursor = win.api(win.user32, "SetCursorPos", wt.BOOL, ct.c_int, ct.c_int)
        from_point = win.api(win.user32, "WindowFromPoint", wt.HWND, wt.POINT)
        root_window = win.api(win.user32, "GetAncestor", wt.HWND, wt.HWND, wt.UINT)
        send_input = win.api(win.user32, "SendInput", wt.UINT, wt.UINT,
                             ct.POINTER(Input), ct.c_int)
        original_name = win.input_desktop_name()
        original = win.check(win.open_input_desktop(0, False, SWITCH_DESKTOP))
        target = None
        switched = False
        try:
            target = win.check(open_desktop(window.desktop_name, 0, False, SWITCH_DESKTOP))
            win.check(switch(target))
            switched = True
            assert win.input_desktop_name() == window.desktop_name != original_name
            window.focus_terminal()

            def device_pointer(point):
                win.check(win.set_thread_desktop(window.desktop))
                win.check(win.set_thread_dpi(ct.c_void_p(-4)))
                window.require_owner()
                screen = wt.POINT(*point)
                win.check(win.client_to_screen(window.hwnd, ct.byref(screen)))
                assert win.input_desktop_name() == window.desktop_name
                active = foreground()
                assert root_window(from_point(screen), 2) == window.hwnd, "click is not on the owned window"
                win.check(set_cursor(screen.x, screen.y))
                assert root_window(from_point(screen), 2) == window.hwnd
                # The real input stream supplies the button events, not an HWND message queue.
                payload = (Input * 2)(Input(0, MouseInput(0, 0, 0, MOUSEEVENTF_DOWN, 0, 0)),
                                      Input(0, MouseInput(0, 0, 0, MOUSEEVENTF_UP, 0, 0)))
                if send_input(len(payload), payload, ct.sizeof(Input)) != len(payload):
                    raise ct.WinError(ct.get_last_error())
                self.report["actual_input_device"] = {
                    "api": "SetCursorPos + SendInput", "screen_point": [screen.x, screen.y],
                    "private_desktop_became_input_desktop": True,
                    "foreground_was_owned": bool(active and root_window(active, 2) == window.hwnd),
                }
                return ()
            with ThreadPoolExecutor(max_workers=1) as executor:
                def device(point):
                    return executor.submit(device_pointer, point).result()

                with patch.object(window, "click", device):
                    return super().click(browser, name, offset)
        finally:
            try:
                if switched:
                    win.check(switch(original))
                    assert win.input_desktop_name() == original_name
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
                   actual_input=report.get("actual_input_device"))
    print(json.dumps(summary, indent=2), flush=True)
    (output / "comparison.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    if mode == "leave":
        assert original_status == 1 and "fractional-webview native WebView click" in report.get("error", "")
        assert has_down and has_up and has_leave and not sent and not click["events"], summary
        print("Reproduced native ingress without WebView2 forwarding after an explicit leave.")
    elif original_status != 0:
        raise SystemExit(original_status)


if __name__ == "__main__":
    if os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise SystemExit("Run this experiment on a disposable GitHub-hosted Windows desktop only")
    mode = sys.argv.pop(1)
    if mode not in ("control", "leave", "device"):
        raise SystemExit(f"Unknown experiment: {mode}")
    output = Path(sys.argv[sys.argv.index("--output") + 1])
    with patch.object(probe, "Motion", Experiment):
        result = probe.main()
    summarize(output, result)
