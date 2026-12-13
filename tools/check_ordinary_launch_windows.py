# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Prove that ordinary launches are independently named, detachable sessions."""

import argparse
import json
import os
from pathlib import Path
import secrets
from tempfile import TemporaryDirectory

from check_kitty_keyboard_windows import private_desktop
from check_workspace_recovery_windows import cleanup_servers, isolated_check, shells, workspace
from win32_harness import ROOT, wait_file, wait_until


def scenario(check, desktop):
    cmd = (Path(os.environ["SystemRoot"]) / "System32/cmd.exe").resolve()
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.lua"
    profile.parent.mkdir(exist_ok=True)
    profile.write_text("return {default_prog={" + json.dumps(str(cmd)) + ",'/d','/q'}}")
    sentinel = secrets.token_hex(16)
    check.env["LAZTTY_TEST_MARKER"] = sentinel
    first = check.open("ordinary", [], check.cwd, desktop=desktop, foreground=False)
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
                       check.root, desktop=desktop, foreground=False)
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
                          desktop=desktop, foreground=False)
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/ordinary-launch")
    args = parser.parse_args()
    with private_desktop() as (desktop, _), TemporaryDirectory(prefix="laztty-ordinary-") as tmp:
        check = isolated_check(args.binary, Path(tmp).resolve(), args.out)
        try:
            check.finish(lambda: scenario(check, desktop))
        finally:
            cleanup_servers(check)


if __name__ == "__main__":
    main()
