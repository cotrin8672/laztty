# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Drive a private Windows SSH-share session through the real app/bridge and a local SSH test double."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

from check_kitty_keyboard_windows import post, private_desktop
from check_session_server_windows import USER, for_json, isolated_check, show_color, start_managed_server
from distribution_desktop.fixture import Console
from distribution_desktop.window import bounds, pack_point
from win32_harness import wait_until

ENTRY = Path(__file__).resolve()
REMOTE = ("--via-ssh", "fixture.invalid")
SHARED = ("--ssh-share",)
PALETTE = (57, 88, 121)
DIVIDER = (228, 109, 41)
LINK = (230, 251, 103)
ARGS = ["日本語 with spaces", "--a-child-flag"]

# The real laztty client still selects its fixed bridge command and strict SSH
# arguments. No sshd, network access, authentication setup or user profile is used.
SHIM = r"""
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(args.ends_with(&["--".into(), "fixture.invalid".into(),
        "cmd.exe /d /c laztty.exe __session-bridge".into()]));
    for flag in ["-T", "BatchMode=yes", "StrictHostKeyChecking=yes", "ClearAllForwardings=yes"] {
        assert!(args.iter().any(|value| value == flag));
    }
    let exe = std::env::current_exe().unwrap().with_file_name("laztty.exe");
    let mut bridge = std::process::Command::new(&exe).arg("__session-bridge").spawn().unwrap();
    std::fs::write(exe.with_file_name(format!("bridge-{}", bridge.id())), []).unwrap();
    std::process::exit(bridge.wait().unwrap().code().unwrap_or(1));
}
"""


def fixture_child(folder, label, *args):
    Console().send(
        "\x1b[?25l\x1b[2J\x1b[H\x1b[38;2;230;251;103m"
        "\x1b]8;;https://example.invalid/laztty-fixture\x1b\\WWWWWW"
        "\x1b]8;;\x1b\\" "\x1b[0m"
    )
    proof = {"cwd": os.getcwd(), "argv": list(args)}
    (folder / f"{label}-{os.getpid()}.json").write_text(json.dumps(proof), encoding="utf-8")
    while True:
        time.sleep(.25)


def argv(folder, label, *args):
    return [sys.executable, str(ENTRY), "--fixture", str(folder), label, *args]


def lua(path, command, background):
    values = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in command)
    path.write_text(f"""local l = require 'laztty'
return {{
    default_prog = {{ {values} }},
    colors = {{ background = "{background}", split = "#e46d29" }},
    keys = {{{{ key = 'F9', action = l.action.ReloadConfiguration }}}},
}}
""", encoding="utf-8")


def cli_json(test, *args):
    return json.loads(test.cli(*args).stdout)


def exchange(test, name, requests):
    result = subprocess.run(
        [test.binary, "session", "control", name, "--stdio", *REMOTE],
        input="".join(json.dumps(message) + "\n" for message in requests),
        cwd=test.root, env=test.env, text=True, encoding="utf-8",
        capture_output=True, check=True, timeout=30,
    )
    return [json.loads(line) for line in result.stdout.splitlines()]


def child_proof(folder, label):
    path = wait_until(lambda: next(folder.glob(f"{label}-*.json"), None), 12, label)
    return for_json(path)


def hover_link(test, client):
    left, top, right, bottom = wait_until(
        lambda: bounds(client.image(), LINK), 12, "SSH link text",
    )
    point = pack_point((left + right) // 2, (top + bottom) // 2)
    post(client.hwnd, 0x0200, 0, point)  # WM_MOUSEMOVE
    wait_until(
        lambda: (rect := bounds(client.image(), LINK)) and rect[3] > bottom,
        12, "SSH link underline",
    )
    test.record("remote OSC 8 hover reached the local link renderer; no browser launch")


def drag_split(test, client, name, pane):
    def divider():
        rect = bounds(client.image(), DIVIDER)
        if rect and rect[2] - rect[0] <= 12 and rect[3] - rect[1] >= 100:
            return rect
        return None

    def width():
        panes = cli_json(test, "panes", name, *SHARED)
        return next(p["rect"][2] for p in panes if p["pane_id"] == pane)

    left, top, right, bottom = wait_until(divider, 12, "painted shared split divider")
    x, y = (left + right) // 2, (top + bottom) // 2
    before = width()
    start, end = pack_point(x, y), pack_point(x + 40, y)
    for message, buttons, point in (
        (0x0200, 0, start), (0x0201, 1, start), (0x0200, 1, end), (0x0202, 0, end),
    ):
        post(client.hwnd, message, buttons, point)
    after = wait_until(lambda: (value := width()) > before and value, 12, "shared split moved")
    test.record("drag in SSH GUI resized the host pane", before=before, after=after)


def scenario(test, desktop):
    name = "ssh-parity"
    test.desktop = desktop
    test.report.update(managed_server=True, transport="fixture-local SSH double to real bridge")
    start_managed_server(test, desktop, name, ssh_share=True)
    proof_dir = test.root / "children"
    proof_dir.mkdir()
    cwd = test.cwd / "relative directory"
    cwd.mkdir()
    host_command = argv(proof_dir, "host")
    lua(test.profile, host_command, "#25374b")
    local = test.open("new-local-shared", [
        "session", "new", name, *SHARED, "--config-file", test.profile, "--cwd", test.cwd,
    ], test.cwd)
    child_proof(proof_dir, "host")
    panes = cli_json(test, "panes", name, *SHARED)
    assert len(panes) == 1 and cli_json(test, "panes", name, *REMOTE) == panes, panes
    test.detach(local)

    # The SSH attachment becomes the oldest live view; the second local GUI
    # observes the host palette rather than the SSH window's own config.
    remote_profile = test.root / "remote.lua"
    lua(remote_profile, ["not-the-host-default.exe"], "#25374b")
    remote = test.open("via-ssh", ["session", "attach", name, *REMOTE,
                                   "--config-file", remote_profile], test.root)
    observer = test.open("local-observer", ["session", "attach", name, *SHARED,
                                            "--config-file", test.profile], test.cwd,
                         foreground=False)
    hover_link(test, remote)
    lua(remote_profile, ["not-the-host-default.exe"], "#395879")
    remote.key(0x78)  # F9: ReloadConfiguration
    show_color(observer, PALETTE, "SSH reload reached the shared palette")
    test.record("oldest SSH attachment reloaded the host palette")

    pane = str(panes[0]["pane_id"])
    for command, label, flags in (
        ("split", "split", ("--pane-id", pane, "--right")),
        ("new-tab", "tab", ()),
    ):
        created = cli_json(test, command, name, *REMOTE, *flags, "--cwd", cwd.name,
                           "--", *argv(proof_dir, label, *ARGS))
        proof = child_proof(proof_dir, label)
        assert created["result"] == "created", created
        assert Path(proof["cwd"]).samefile(cwd) and proof["argv"] == ARGS, proof
        if command == "split":
            drag_split(test, remote, name, int(pane))
    test.record("SSH split and new tab preserved argv and resolved cwd on host")

    assert cli_json(test, "new-tab", name, *REMOTE)["result"] == "created"
    wait_until(lambda: len(list(proof_dir.glob("host-*.json"))) == 2, 12,
               "host default after an SSH settings reload")
    test.record("SSH reload left the host's default program intact")
    before = cli_json(test, "panes", name, *SHARED)
    replies = exchange(test, name, [
        {"op": "panes"},
        {"op": "resize", "pane_id": int(pane), "direction": "right", "cells": 1},
        {"op": "panes"},
    ])
    assert replies[0] == {"result": "panes", "panes": before}, replies
    assert replies[1] == {"result": "resized", "resized": True}, replies
    after = cli_json(test, "panes", name, *SHARED)
    assert after != before and replies[2] == {"result": "panes", "panes": after}, replies
    test.record("SSH control stdio agreed with the direct client and changed the split")

    test.detach(observer)
    test.detach(remote)
    test.cli("close", name, *REMOTE)
    assert cli_json(test, "list", *SHARED) == []
    assert len(list(test.root.glob("bridge-*"))) >= 7, "missing bridge connections"
    test.record("close via SSH removed the same shared session")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if (os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"):
        parser.error("requires an isolated GitHub-hosted Windows runner")
    USER.SetProcessDPIAware()
    with TemporaryDirectory(prefix="laztty-ssh-parity-") as folder, private_desktop() as (desktop, _):
        root = Path(folder).resolve()
        test = isolated_check(args.binary, root, args.output.resolve())
        subprocess.run(["rustc", "--edition=2024", "-", "-o", root / "ssh.exe"],
                       input=SHIM, check=True, text=True, cwd=root)
        test.env["PATH"] = f"{root}{os.pathsep}{test.env['PATH']}"
        test.finish(lambda: scenario(test, desktop))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--fixture"]:
        fixture_child(Path(sys.argv[2]), sys.argv[3], *sys.argv[4:])
    else:
        main()
