# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise local workspace recovery on a private Windows desktop at medium integrity.

uv run --script tools/check_workspace_recovery_windows.py --binary target/debug/laztty.exe
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import sys
import time
from tempfile import TemporaryDirectory

import psutil

from check_kitty_keyboard_windows import private_desktop
from check_session_server_windows import (
    F2, F4, USER, cleanup_servers, click_fraction, fixture_server, for_json, isolated_check,
    start_managed_server, stop_server,
)
from win32_harness import ROOT, command, wait_file, wait_until


def workspace(check, name):
    base = check.root / "LOCALAPPDATA/laztty/workspaces/v1"
    pointer = base / f"name-{hashlib.sha256(name.encode()).hexdigest()}.id"
    ident = wait_file(pointer)
    if len(ident) != 32 or any(c not in "0123456789abcdef" for c in ident):
        raise RuntimeError("Invalid fixture workspace ID")
    directory = base / ident
    owner = for_json(directory / "owner.json")
    server = psutil.Process(owner["pid"])
    if owner["build"] != check.report["sha256"] or not fixture_server(server, check):
        raise RuntimeError("Workspace does not belong to the fixture server")
    return directory, server


def saved_layout(directory, selected):
    # Wait for the committed index, including debounced focus changes.
    try:
        current = json.loads((directory / "index.json").read_bytes())["current"]
        path = directory / "generation-{number}-{suffix}.json".format(**current)
        state = json.loads(path.read_bytes())
    except (FileNotFoundError, PermissionError):
        return None
    layout = state["layout"]
    if len(layout["tabs"]) == 2 and len(layout["panes"]) == 3:
        if layout["last_location"][0] == layout["tabs"][selected]["id"]:
            return state


def shells(server, shell, count):
    def ready():
        found = [p for p in server.children(recursive=True) if Path(p.exe()) == shell]
        if len(found) > count:
            raise RuntimeError(f"Expected {count} shells, found {len(found)}")
        return found if len(found) == count else None
    return wait_until(ready, 10, f"{count} shell processes", interval=.05)


def ready_pane(check, client, label, *, split=False):
    # Discovering cmd.exe can precede installation of its PTY in the restored pane.
    # Wait for its green prompt in the right split or the left half of the new tab.
    start = time.monotonic()

    def prompt():
        frame = client.image()
        w, h = frame.size
        left, right = (w // 2, w) if split else (0, w // 2)
        crop = frame.crop((left, 0, right, h // 2))
        return any(
            count > 80 and g > 150 and r < 100 and b < 100
            for count, (r, g, b) in crop.getcolors(crop.width * crop.height)
        )

    wait_until(prompt, 10, f"{label} cmd prompt", interval=.05)
    check.record("cmd prompt visible", label=label, elapsed_ms=round((time.monotonic() - start) * 1000))
    command(client.hwnd, f">{label}.txt echo %LAZTTY_PANE_ID%")
    return int(wait_file(check.cwd / f"{label}.txt"))


def crash(check, client, directory, server, selected, children):
    check.detach(client)
    wait_until(lambda: saved_layout(directory, selected), 10, "committed tab selection")
    stop_server(check, server)
    wait_until(lambda: all(not p.is_running() for p in children), 10, "old shells to exit")
    saved = saved_layout(directory, selected)
    start_managed_server(check, check.desktop, f"after-{server.pid}")
    assert saved and json.loads(check.cli("list").stdout) == []
    candidates = json.loads(check.cli("recover", "--list").stdout)
    assert isinstance(candidates, list) and len(candidates) == 1, candidates
    candidate = candidates[0]
    assert set(candidate) == {"name", "generation", "saved_at_unix_ms", "reason"}
    assert candidate["name"] == saved["name"]
    assert candidate["generation"] == saved["saved_generation"]
    assert candidate["saved_at_unix_ms"] == (directory / "index.json").stat().st_mtime_ns // 1_000_000
    assert candidate["reason"] == "unclean shutdown"
    check.record("server stopped, recovery available", pid=server.pid, **candidate)


def retry_failed_shell(check, name, directory, hidden, profile, shell):
    # Make the same executable path available only after the window has
    # rendered the failure. The active pane must accept a second click.
    missing = check.root / "missing-test-shell.exe"
    original = profile.read_text(encoding="utf-8")
    argv = json.dumps(str(shell), ensure_ascii=False)
    assert original.count(argv) == 1
    profile.write_text(original.replace(argv, json.dumps(str(missing), ensure_ascii=False)), encoding="utf-8")
    retry = check.open("retry", ["session", "recover", name], check.root)
    recovered, server = workspace(check, name)
    assert recovered == directory

    def failure_marker():
        frame = retry.image()
        w, h = frame.size
        area = frame.crop((int(.45 * w), int(.35 * h), int(.74 * w), int(.67 * h)))
        # The three-line failure message spans more rows than "Starting".
        bounds = area.convert("L").point(lambda x: 255 if x > 140 else 0).getbbox()
        if bounds and bounds[3] - bounds[1] > 30:
            return frame

    wait_until(failure_marker, 12, "shell failure message", interval=.1).save(check.output / "failure.png")
    shutil.copyfile(shell, missing)
    # Observe the negative condition for a full second after the executable
    # becomes available. Neither fallback nor automatic retry is allowed.
    until = time.monotonic() + 1
    while True:
        assert not any(Path(p.exe()) in (shell, missing) for p in server.children(recursive=True))
        if time.monotonic() >= until:
            break
        time.sleep(.05)
    assert failure_marker() is not None
    click_fraction(retry, .5)
    children = shells(server, missing, 1)
    assert ready_pane(check, retry, "retry-after-failure") == hidden
    check.record("shell launch failure followed by click to retry", pid=children[0].pid, pane=hidden)
    crash(check, retry, directory, server, 1, children)
    profile.write_text(original, encoding="utf-8")


def split_profile(check, shell, default, *, ask=False):
    # A four-cell green bar lets ready_pane wait for this cmd prompt on screen.
    check.env["PROMPT"] = "$E[48;2;32;240;64m$S$S$S$S$E[0m$G"
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.lua"
    profile.parent.mkdir(exist_ok=True)
    argv = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in [str(shell), *default])
    profile.write_text(f"""local act = require('laztty').action
return {{
  default_prog = {{ {argv} }},
  {'program_resume = { mode = "ask" },' if ask else ''}
  keys = {{
    {{ key = 'F2', action = act.SplitPane {{ direction = 'Right' }} }},
    {{ key = 'F4', action = act.SpawnTab }},
    {{ key = 'F5', action = act.activate_tab(0) }},
    {{ key = 'F6', action = act.activate_tab(1) }},
  }}
}}
""", encoding="utf-8")
    return profile


def run(check):
    name = f"recovery-{secrets.token_hex(8)}"
    shell = (Path(os.environ["SystemRoot"]) / "System32/cmd.exe").resolve()
    default = ["/d", "/q", "/v:off"]
    profile = split_profile(check, shell, default)
    start_managed_server(check, check.desktop, "create")
    new = ["session", "new", name, "--cwd", check.cwd]
    first = check.open("create", [*new, "--", shell, "/d", "/q", "/v:on"], check.root)
    directory, server = workspace(check, name)
    left = ready_pane(check, first, "left")
    first.key(F2)
    shells(server, shell, 2)
    right = ready_pane(check, first, "right", split=True)
    first.key(F4)
    original = shells(server, shell, 3)
    hidden = ready_pane(check, first, "hidden")
    assert len({left, right, hidden}) == 3
    assert any(p.cmdline()[1:] == ["/d", "/q", "/v:on"] for p in original)
    first.key(0x74)  # F5
    crash(check, first, directory, server, 0, original)

    conflict = check.cli("new", name, required=False)
    assert conflict.returncode != 0 and "recover or discard" in conflict.stderr, conflict
    assert f"laztty session recover {name} --discard" in conflict.stderr, conflict
    restored = check.open("recover", ["session", "recover", name], check.root)
    recovered, server = workspace(check, name)
    assert recovered == directory and check.listed(name)
    conflict = check.cli("recover", name, required=False)
    assert conflict.returncode != 0 and f"session attach {name}" in conflict.stderr, conflict
    check.record("saved name protected and duplicate recovery redirected to attach")
    visible = shells(server, shell, 2)
    for fraction, expected in ((.25, left), (.75, right)):
        click_fraction(restored, fraction)
        assert ready_pane(check, restored, f"restored-{expected}", split=expected == right) == expected
    assert set(shells(server, shell, 2)) == set(visible)
    assert all(p.cmdline()[1:] == default for p in visible)
    check.record("only split tab started with fresh defaults", pids=[p.pid for p in visible])
    restored.key(0x75)  # F6
    active = shells(server, shell, 3)
    assert set(visible) < set(active) and all(p.cmdline()[1:] == default for p in active)
    assert ready_pane(check, restored, "restored-hidden") == hidden
    check.record("hidden tab started on selection", pids=[p.pid for p in active])
    crash(check, restored, directory, server, 1, active)

    retry_failed_shell(check, name, directory, hidden, profile, shell)
    check.cli("recover", name, "--discard")
    assert json.loads(check.cli("recover", "--list").stdout) == []
    reused = check.open("reuse", new, check.root)
    fresh, server = workspace(check, name)
    assert fresh != directory
    child, = shells(server, shell, 1)
    check.detach(reused)
    check.cli("close", name)
    wait_until(lambda: not child.is_running(), 10, "reused session to close")
    assert not check.listed(name) and json.loads(check.cli("recover", "--list").stdout) == []
    check.record("discard, name reuse and explicit close verified", name=name)


def run_private(description, label, scenario):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements" / label)
    parser.add_argument("--managed-server", action="store_true",
                        help="start each server inside a runner that forbids job breakaway")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    USER.SetProcessDPIAware()
    with private_desktop() as (desktop, _), TemporaryDirectory(prefix=f"laztty-{label}-") as tmp:
        check = isolated_check(args.binary, Path(tmp).resolve(), args.out)
        check.desktop = desktop
        check.report.update(managed_server=args.managed_server)
        try:
            check.finish(lambda: scenario(check))
        finally:
            cleanup_servers(check)


if __name__ == "__main__":
    run_private(__doc__, "workspace-recovery", run)
