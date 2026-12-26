# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Prove that ordinary launches are independently named, detachable sessions."""

import json
import os
from pathlib import Path
import secrets

from check_session_server_windows import start_managed_server
from check_workspace_recovery_windows import run_private, shells, workspace
from win32_harness import wait_file, wait_until


def scenario(check):
    cmd = (Path(os.environ["SystemRoot"]) / "System32/cmd.exe").resolve()
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.ts"
    profile.parent.mkdir(exist_ok=True)
    profile.write_text(
        'import { config } from "laztty";\n'
        f"config({{ script: {{ timeLimit: 1000 }}, shell: {{ program: [{json.dumps(str(cmd))}, \"/d\", \"/q\"] }} }});\n",
        encoding="utf-8",
    )
    start_managed_server(check, check.desktop, "ordinary")
    sentinel = secrets.token_hex(16)
    check.env["LAZTTY_TEST_MARKER"] = sentinel
    first = check.open("ordinary", [], check.cwd, foreground=False)
    name, = json.loads(check.cli("list").stdout)
    assert name
    _, server = workspace(check, name)
    original, = shells(server, cmd, 1)
    assert Path(original.cwd()).samefile(check.cwd)
    assert original.environ()["LAZTTY_SESSION"] == name
    assert original.environ()["LAZTTY_TEST_MARKER"] == sentinel
    check.detach(first, force=True)
    assert original.is_running()
    folder = check.cwd / "日本語 work"
    folder.mkdir()
    other = check.open("ordinary-command", ["--cwd", folder, "--", cmd, "/d", "/q",
                       "/k", "echo %LAZTTY_TEST_MARKER%>launched.txt"],
                       check.root, foreground=False)
    wait_file(folder / "launched.txt", sentinel)
    names = json.loads(check.cli("list").stdout)
    assert len(names) == 2 and name in names
    second, = set(names) - {name}
    children = shells(server, cmd, 2)
    child, = [p for p in children if p.pid != original.pid]
    assert Path(child.cwd()).samefile(folder)
    assert child.environ()["LAZTTY_SESSION"] == second
    check.detach(other)
    attached = check.open("reattach", ["session", "attach", name], check.root,
                          foreground=False)
    assert original.is_running() and child.is_running()
    check.detach(attached)
    check.cli("close", name)
    wait_until(lambda: not original.is_running(), 12, "first shell to exit")
    assert child.is_running() and check.listed(second)
    check.cli("close", second)
    wait_until(lambda: not child.is_running(), 12, "second shell to exit")
    assert json.loads(check.cli("list").stdout) == []
    check.record("ordinary and command launches kept separate names, cwd, environment and PIDs",
                 original=original.pid, command=child.pid, server=server.pid)


if __name__ == "__main__":
    run_private(__doc__, "ordinary-launch", scenario)
