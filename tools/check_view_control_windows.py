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
import tempfile
from uuid import uuid4

from check_session_generations_windows import Commands
from distribution_desktop import window
from distribution_desktop.bundle import extract, SPLIT_FORMAT, verify_generation_manifest
from split_managed_smoke import fixture_env
from win32_harness import wait_until
from windows_rollout_preflight import require_assertions, verified_archive


def exercise(archive, root):
    package = root / "image"
    images = extract(archive, package, allow_split=True)
    identity = verify_generation_manifest(package, images)
    if identity["layout"] != SPLIT_FORMAT:
        raise RuntimeError("expected a signed split Windows fixture")
    name = "view-test-" + uuid4().hex[:8]
    desktop = "laztty_verification_" + uuid4().hex
    handle = window.check(window.create_desktop(desktop, None, None, 0, window.DESKTOP_RIGHTS, None))
    env = fixture_env(Commands(root, desktop).env, root)
    (root / "laztty.ts").write_bytes((root / "XDG_CONFIG_HOME/laztty/laztty.ts").read_bytes())
    client = package / "laztty.exe"
    opened = []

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
        stale = target.copy()
        stale[4] = "stale-session"
        cli(*stale, "toggle-maximize-window", error="replaced")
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
        assert cli(*target, "--pane-id", str(second_info["pane_id"]), "scroll-by-line", "1") == {"result": "invoked"}
        print("two native windows: explicit view only, stale/missing IDs rejected, acknowledgment verified")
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
                import psutil
                image = root / "LOCALAPPDATA/laztty/runtimes" / identity["directory_key"] / "laztty-server.exe"
                for process in psutil.process_iter(["exe"]):
                    try:
                        exe = process.info.get("exe")
                        if exe and Path(exe) == image:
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
    args = parser.parse_args()
    require_assertions()
    if os.name != "nt":
        parser.error("native Windows is required")
    archive = verified_archive(args.zip, args.sha256)
    original = window.input_desktop_name()
    with tempfile.TemporaryDirectory(prefix="laztty-view-control-") as directory:
        exercise(archive, Path(directory))
    assert window.input_desktop_name() == original
