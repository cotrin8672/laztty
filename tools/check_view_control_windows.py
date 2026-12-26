# /// script
# requires-python = ">=3.11"
# dependencies = ["psutil==7.2.2", "pillow>=11.2"]
# ///
"""Exercise the actual CLI against two GUI windows on a non-input desktop."""

import argparse
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from uuid import uuid4

from check_session_generations_windows import Commands
from check_session_protocol_windows import endpoint
from check_session_server_windows import DesktopProcess
from distribution_desktop import window
from distribution_desktop.bundle import extract, SPLIT_FORMAT, verify_generation_manifest
from split_managed_smoke import check_runner, control, fixture_env, require_absent
from win32_harness import wait_until
from windows_rollout_preflight import require_assertions, verified_archive, windows_in_job


ROW_COUNT = 120


def row_color(index):
    return 40 + (index % 12) * 16, 40 + (index // 12) * 16, 80


def write_profile(root):
    # Real PTY output, one unique solid background per row. The final row is
    # kept visible and the process stays alive until the test closes the session.
    rows = [
        f"\x1b[48;2;{r};{g};{b}m" + " " * 32 + "\x1b[0m"
        for r, g, b in map(row_color, range(ROW_COUNT))
    ]
    child = root / "rows.py"
    data = "\r\n".join(rows).encode()
    child.write_text("import sys, threading\n"
                     f"sys.stdout.buffer.write({data!r})\n"
                     "sys.stdout.buffer.flush()\nthreading.Event().wait()\n", encoding="utf-8")
    profile = root / "laztty.ts"
    profile.write_text('import { config } from "laztty";\n'
                       "config(" + json.dumps({"script": {"timeLimit": 1000},
                                               "shell": {"program": [sys.executable, "-u", str(child)]}}) + ");\n",
                       encoding="utf-8")


def visible_rows(gui):
    image = gui.capture().convert("RGB")
    palette = {row_color(i): i for i in range(ROW_COUNT)}
    rows = []
    previous = None
    for y in range(image.height):
        r, g, b = image.getpixel((32, y))
        # Normal native capture may round an RGB component by a few levels.
        rounded = (40 + 16 * round((r - 40) / 16), 40 + 16 * round((g - 40) / 16), 80)
        index = palette.get(rounded) if all(abs(a - b) <= 3 for a, b in zip((r, g, b), rounded)) else None
        if index is not None and index != previous:
            rows.append(index)
        previous = index
    return rows


def at_bottom(gui):
    def rows():
        result = visible_rows(gui)
        if len(result) > 3 and result[-1] == ROW_COUNT - 1 and all(b == a + 1 for a, b in zip(result, result[1:])):
            return result
    return wait_until(rows, 20, "complete PTY history fixture at the bottom", interval=0.1)


def exercise(archive, root, managed_server=False):
    package = root / "image"
    images = extract(archive, package, allow_split=True)
    identity = verify_generation_manifest(package, images)
    if identity["layout"] != SPLIT_FORMAT:
        raise RuntimeError("expected a signed split Windows fixture")
    name = "view-test-" + uuid4().hex[:8]
    desktop = "laztty_verification_" + uuid4().hex
    handle = window.check(window.create_desktop(desktop, None, None, 0, window.DESKTOP_RIGHTS, None))
    env = fixture_env(Commands(root, desktop).env, root)
    write_profile(root)
    client = package / "laztty.exe"
    opened = []
    managed = None

    def cli(*args, error=None):
        result = subprocess.run([client, "session", *args], env=env, cwd=root,
                                capture_output=True, timeout=20)
        if error is None:
            if result.returncode:
                raise RuntimeError(result.stderr.decode(errors="replace"))
            return json.loads(result.stdout)
        assert result.returncode != 0, result.stdout
        assert error.encode() in result.stderr, result.stderr

    def listed(count):
        def read():
            try:
                value = cli("view", "list", name)
            except RuntimeError:
                return None
            return value if len(value["views"]) == count else None
        return wait_until(read, 30, f"{count} live native views", interval=0.1)

    def open_gui(*args):
        result = window.PrivateWindow(client, root, root / ("gui-" + str(len(opened)) + ".log"),
                                      None, arguments=("session", *args), desktop_name=desktop,
                                      webview_profile_override=False, environment=env)
        opened.append(result)
        return result

    user = ctypes.windll.user32
    user.IsZoomed.argtypes = [ctypes.c_void_p]
    try:
        if managed_server:
            # Reuse the hosted split fixture's signed, owned server approach.
            # Hosted Jobs intentionally prohibit ordinary detached server launch.
            from _winapi import WaitNamedPipe
            require_absent(control(client, package, env, name))
            managed = DesktopProcess(desktop, package / "laztty-server.exe", ["__session-server"],
                                     package, env, root / "server.log")
            def listening():
                if managed.poll() is not None:
                    raise RuntimeError("managed test server exited: " + (root / "server.log").read_text(errors="replace"))
                try:
                    WaitNamedPipe(endpoint(identity["generation_id"]), 100)
                    return True
                except FileNotFoundError:
                    return False
            wait_until(listening, 20, "owned signed server listening", interval=0.1)
        first = open_gui("new", name)
        first_list = listed(1)
        first_id = first_list["views"][0]["view_id"]
        second = open_gui("attach", name)
        both = listed(2)
        second_info = next(view for view in both["views"] if view["view_id"] != first_id)
        assert both["session_id"] == first_list["session_id"]
        target = ["view", "run", name, "--session-id", both["session_id"], "--view-id",
                  str(second_info["view_id"])]
        before = bool(user.IsZoomed(first.hwnd)), bool(user.IsZoomed(second.hwnd))
        other = target.copy()
        other[-1] = str(max(view["view_id"] for view in both["views"]) + 1)
        cli(*other, "toggle-maximize-window", error="unknown local window view")
        cli("view", "run", name, "--session-id", "stale-session", "--view-id", str(second_info["view_id"]),
            "toggle-maximize-window", error="replaced")
        cli(*target, "--pane-id", str(second_info["pane_id"] + 1),
            "scroll-by-line", "1", error="not active")
        cli(*target, "activate-key-table", "missing-configured-key-table", error="not configured")
        assert before == (bool(user.IsZoomed(first.hwnd)), bool(user.IsZoomed(second.hwnd)))
        assert cli(*target, "toggle-maximize-window") == {"result": "invoked"}
        wait_until(lambda: bool(user.IsZoomed(second.hwnd)) != before[1], 10, "selected window maximized")
        assert bool(user.IsZoomed(first.hwnd)) == before[0]
        assert cli(*target, "toggle-maximize-window") == {"result": "invoked"}
        wait_until(lambda: bool(user.IsZoomed(second.hwnd)) == before[1], 10, "selected window restored")
        assert bool(user.IsZoomed(first.hwnd)) == before[0]
        cli(*target, "set-cursor-color", "#123", error="expected #RRGGBB")
        first_rows = at_bottom(first)
        second_rows = at_bottom(second)
        assert second_rows[0] > 0, "fixture did not create scrollback"
        pane_target = [*target, "--pane-id", str(second_info["pane_id"])]
        assert cli(*pane_target, "scroll-by-line", "-1") == {"result": "invoked"}
        expected = [second_rows[0] - 1, *second_rows[:-1]]
        wait_until(lambda: visible_rows(second) == expected, 12, "selected view scrolls exactly one row", interval=0.1)
        assert visible_rows(first) == first_rows, "scroll changed the other view"
        assert cli(*pane_target, "scroll-by-line", "1") == {"result": "invoked"}
        wait_until(lambda: visible_rows(second) == second_rows, 12, "scroll returns to original rows", interval=0.1)
        assert visible_rows(first) == first_rows
        print("two native windows: explicit view only, stale/missing IDs rejected, maximize and actual one-row scroll verified")
    finally:
        try:
            if opened:
                subprocess.run([client, "session", "close", name], env=env, cwd=root,
                               capture_output=True, timeout=15)
            for gui in reversed(opened):
                gui.close()
        finally:
            # Never stop a process from the user's installed package.
            # Match the unique fixture storage directory and signed generation.
            try:
                if managed is not None:
                    if managed.poll() is None:
                        managed.terminate()
                        managed.wait(10)
                    managed.close()
                import psutil
                image = root / "LOCALAPPDATA/laztty/runtimes" / identity["directory_key"] / "laztty-server.exe"
                for process in psutil.process_iter(["exe", "cmdline"]):
                    try:
                        exe = process.info.get("exe")
                        fixture_child = str(root / "rows.py") in (process.info.get("cmdline") or ())
                        if (exe and Path(exe) == image) or fixture_child:
                            process.terminate()
                            process.wait(10)
                    except (psutil.AccessDenied, psutil.NoSuchProcess):
                        pass
            finally:
                window.check(window.close_desktop(handle))



if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zip", required=True, type=Path)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--managed-server", action="store_true", help="use a signed server owned by this private desktop (hosted Jobs)")
    args = parser.parse_args()
    require_assertions()
    if os.name != "nt":
        parser.error("native Windows is required")
    archive = verified_archive(args.zip, args.sha256)
    if args.managed_server:
        check_runner(windows_in_job, ctypes.windll.shell32.IsUserAnAdmin)
    original = window.input_desktop_name()
    with tempfile.TemporaryDirectory(prefix="laztty-view-control-") as directory:
        exercise(archive, Path(directory), args.managed_server)
    assert window.input_desktop_name() == original
