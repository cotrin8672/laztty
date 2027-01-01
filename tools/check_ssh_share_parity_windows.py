# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "cbor2>=5.6,<6"]
# ///
"""Drive a private Windows SSH-share session through the real app/bridge and a local SSH test double."""

import argparse
import io
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from unittest.mock import patch

from check_kitty_keyboard_windows import post, private_desktop
from session_wire_probe import RESYNC, VERSION, encode_request, frame_lines, receive, window_view, with_fixture_bridge
from check_session_server_windows import USER, for_json, isolated_check, show_color
from distribution_desktop import link_trace
from distribution_desktop.fixture import Console
from distribution_desktop.pane_input import require_children, session_server
from distribution_desktop.window import PrivateWindow, bounds, child_processes, owner, pack_point, reap
from win32_harness import ProbeTimeout, wait_until

ENTRY = Path(__file__).resolve()
REMOTE = ("--via-ssh", "fixture.invalid")
SHARED = ("--ssh-share",)
INITIAL_PALETTE = (37, 55, 75)  # #25374b in the fixture profile below
PALETTE = (57, 88, 121)
DIVIDER = (228, 109, 41)
LINK = (230, 251, 103)
LINK_URL = "https://example.invalid/laztty-fixture"
LINK_ROW, LINK_COL, LINK_CELLS = 5, 6, 6
FILE_LINK_URL = "file:///C:/laztty-file-link-fixture.txt"
FILE_LINK_ROW = LINK_ROW + 2
ARGS = ["日本語 with spaces", "--a-child-flag"]
GUI_SESSION = "ssh-parity-gui"
PANE_HOST = "pane-fixture.invalid"

# The real laztty client still selects its fixed bridge command and strict SSH
# arguments. No sshd, network access, authentication setup or user profile is used.
SHIM = r"""
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["pane-fixture.invalid"] {
        let marker = std::env::current_exe().unwrap()
            .with_file_name(format!("ssh-pane-{}", std::process::id()));
        let pending = marker.with_file_name(format!("pending-ssh-pane-{}", std::process::id()));
        std::fs::write(&pending, &args[0]).unwrap();
        std::fs::rename(pending, marker).unwrap();
        println!("SSH pane fixture");
        let _ = std::io::stdin().read_line(&mut String::new());
        return;
    }
    assert!(args.ends_with(&["--".into(), "fixture.invalid".into(),
        "cmd.exe /d /c laztty.exe __session-bridge".into()]));
    for flag in ["-T", "BatchMode=yes", "StrictHostKeyChecking=yes", "ClearAllForwardings=yes"] {
        assert!(args.iter().any(|value| value == flag));
    }
    let exe = std::env::current_exe().unwrap().with_file_name("laztty.exe");
    if let Some(output) = std::env::var_os("LAZTTY_TEST_LINK_TRACE") {
        let status = std::process::Command::new(std::env::var_os("LAZTTY_TEST_LINK_PYTHON").unwrap())
            .arg(std::env::var_os("LAZTTY_TEST_LINK_ENTRY").unwrap())
            .arg("--fixture-link-trace").arg(&exe).arg(output).status().unwrap();
        std::process::exit(status.code().unwrap_or(1));
    }
    let mut bridge = std::process::Command::new(&exe).arg("__session-bridge").spawn().unwrap();
    std::fs::write(exe.with_file_name(format!("bridge-{}", bridge.id())), []).unwrap();
    std::process::exit(bridge.wait().unwrap().code().unwrap_or(1));
}
"""


def fixture_child(folder, label, *args):
    Console().send(
        f"\x1b[?25l\x1b[2J\x1b[{LINK_ROW + 1};{LINK_COL + 1}H\x1b[38;2;230;251;103m"
        f"\x1b]8;;{LINK_URL}\x1b\\" + "W" * LINK_CELLS +
        "\x1b]8;;\x1b\\" "\x1b[0m"
        f"\x1b[{FILE_LINK_ROW + 1};{LINK_COL + 1}H\x1b]8;;{FILE_LINK_URL}\x1b\\"
        "FILE\x1b]8;;\x1b\\"
    )
    proof = {"cwd": os.getcwd(), "argv": list(args),
             "context": {key: os.environ[key] for key in (
                 "LAZTTY_EXE", "LAZTTY_SESSION", "LAZTTY_SESSION_ID",
                 "LAZTTY_PANE_ID", "LAZTTY_SESSION_SCOPE")}}
    marker = folder / f"{label}-{os.getpid()}.json"
    temporary = marker.with_suffix(".tmp")
    temporary.write_text(json.dumps(proof), encoding="utf-8")
    temporary.rename(marker)
    while True:
        time.sleep(.25)


def argv(folder, label, *args):
    return [sys.executable, str(ENTRY), "--fixture", str(folder), label, *args]


def write_profile(path, command, background):
    values = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in command)
    path.write_text(f"""import {{ action, config, keymap }} from "laztty";
import {{ lazttyDark }} from "laztty/themes";

keymap.set("n", "<F9>", action.reloadConfig());
config({{
  script: {{ timeLimit: 1000 }},
  shell: {{ program: [{values}] }},
  window: {{ backdrop: "none", opacity: 1, startMaximized: false }},
  theme: {{ ...lazttyDark, background: {json.dumps(background)}, split: "#e46d29" }},
}});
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


def host_link(test, server_pid, name, pane):
    # The shared pipe authenticates Laztty's executable, not this Python process.
    # Ask the packaged bridge to connect normally and verify its server reply.
    def probe(send, exchange, read):
        assert exchange({"Attach": {"name": name}}) == "Ok"
        assert exchange("StartWindow") == "Ok"
        def fixture_frame():
            send(RESYNC)
            snapshot = window_view(read)["view"]["Snapshot"]
            frame = next(item for item in snapshot["panes"] if item["id"] == pane)
            lines = frame_lines(frame)
            if (lines[LINK_ROW][LINK_COL:LINK_COL + LINK_CELLS] == "W" * LINK_CELLS
                    and lines[FILE_LINK_ROW][LINK_COL:LINK_COL + 4] == "FILE"):
                return frame
        frame = wait_until(fixture_frame, 12, "both OSC 8 labels in the bridge frame")
        point = {"pane": pane, "col": LINK_COL + 2, "row": LINK_ROW, "offset": 0,
                 "revision": frame["screen_revision"], "preceding": False}
        send({"LinkAt": point})
        send(RESYNC)
        first = LINK_ROW * frame["rect"][2] + LINK_COL
        extent = {"start": first, "end": first + LINK_CELLS - 1}
        result = window_view(read).get("link")
        assert result == {"point": point, "link": [LINK_URL, extent]}, result
        # The real bridge must refuse even a syntactically valid file link.
        # Ensure we actually queried the labelled cell rather than an empty row.
        file_point = dict(point, row=FILE_LINK_ROW, col=LINK_COL + 1)
        send({"LinkAt": file_point})
        send(RESYNC)
        denied = window_view(read).get("link")
        assert denied == {"point": file_point, "link": None}, denied
        return result, denied

    with (test.output / "host-link-bridge-stderr.txt").open("wb") as errors:
        build = test.report["sha256"]
        for version, claimed in ((VERSION - 1, build), (VERSION, "different-build")):
            # Passing the right remote executable must not mask a different client build.
            reply = subprocess.run([test.binary, "__session-bridge"], cwd=test.root, env=test.env,
                                   input=encode_request({"Hello": {"version": version, "build": claimed}}, False),
                                   stdout=subprocess.PIPE, stderr=errors, check=True, timeout=15)
            data = io.BytesIO(reply.stdout)
            error = receive(data.read, False)
            assert error.get("Error") and not data.read(1), error
        result = with_fixture_bridge(test.binary, test.root, test.env, errors,
                                     build, server_pid, probe)
    link, denied = result
    test.record("verified SSH bridge returned the exact OSC 8 URL and denied file link",
                link=link, denied=denied)


def hover_link(test, client, trace):
    def ink():
        # The first terminal row can be covered by the window chrome. The
        # fixture's sixth-row link must be found in the terminal body instead.
        frame = client.capture()
        top = 40
        rect = bounds(frame.crop((0, top, frame.width, frame.height)), LINK)
        return (rect[0], rect[1] + top, rect[2], rect[3] + top) if rect else None

    left, top, right, bottom = wait_until(ink, 12, "SSH link text in the terminal body")
    point = ((left + right) // 2, (top + bottom) // 2)
    test.record("SSH link glyph located in terminal body", point=point)

    neutral = (point[0], top - max(16, bottom - top + 8))
    assert neutral[1] >= 40, neutral
    before = link_trace.evidence(trace)

    def neutral_reply():
        now = link_trace.evidence(trace)
        requests = [item["point"] for item in now["request"][len(before["request"]):]
                    if "point" in item and item["point"]["row"] != LINK_ROW]
        return next((item for item in now["response"][len(before["response"]):]
                     if item.get("point") in requests and not item.get("fixture_url")), None)

    # Use real cursor changes on the owned CI desktop. Let the normal pointer
    # events resolve the preceding blank cell before moving onto the link.
    # A real mouse leave is still delivered and may clear the hover normally.
    with client.aligned_pointer(True, lambda _: None) as move:
        move(neutral)
        try:
            blank = wait_until(neutral_reply, 5, "SSH GUI response for the adjacent plain cell")
            test.record("SSH GUI resolved the adjacent plain cell", point=blank["point"])
        except ProbeTimeout:
            test.record("no plain-cell reply observed before moving onto the link", position=neutral)
        move(point)
        wait_until(
            lambda: (rect := ink()) and rect[3] > bottom,
            12, "SSH link underline after entering from a plain cell",
        )
    test.record("remote OSC 8 hover reached the local link renderer; no browser launch",
                point=point, glyph_bounds=(left, top, right, bottom))


def drag_split(test, client, name, pane):
    def divider():
        rect = bounds(client.capture(), DIVIDER)
        if rect and rect[2] - rect[0] <= 12 and rect[3] - rect[1] >= 100:
            return rect
        return None

    def width():
        panes = cli_json(test, "panes", name, *SHARED)
        return next(p["rect"][2] for p in panes if p["pane_id"] == pane)

    left, top, right, bottom = wait_until(divider, 12, "painted shared split divider")
    x, y = (left + right) // 2, (top + bottom) // 2
    before = width()
    start, end = (x, y), (x + 40, y)

    def drag(point):
        location = pack_point(*point)
        if point == start:
            post(client.hwnd, 0x0200, 0, location)
            post(client.hwnd, 0x0201, 1, location)
        else:
            assert point == end
            post(client.hwnd, 0x0200, 1, location)
            post(client.hwnd, 0x0202, 0, location)

    with client.aligned_pointer(True, drag) as move:
        move(start)
        move(end)
        after = wait_until(lambda: (value := width()) > before and value, 12, "shared split moved")
    test.record("drag in SSH GUI resized the host pane", before=before, after=after)


@contextmanager
def session_window(test, desktop, label, arguments, *, foreground=True):
    assert desktop.startswith("laztty_verification_")

    def on_owned_desktop(action):
        with private_desktop(desktop):
            return action()

    # Reuse the normal session-window open/close check (including its graceful
    # shutdown wait). Keep any desktop association off the pointer controller.
    with ThreadPoolExecutor(max_workers=1) as worker:
        client = worker.submit(on_owned_desktop, lambda: test.open(
            label, arguments, test.cwd, desktop=desktop, foreground=foreground,
        )).result()
        try:
            yield client
        finally:
            worker.submit(on_owned_desktop, lambda: test.detach(client)).result()


def new_session(test, desktop, name, proof_dir):
    write_profile(test.profile, argv(proof_dir, "host"), "#25374b")
    with session_window(test, desktop, f"new-{name}", [
        "session", "new", name, *SHARED, "--config-file", test.profile, "--cwd", test.cwd,
    ]):
        child_proof(proof_dir, "host")
        panes = cli_json(test, "panes", name, *SHARED)
        assert len(panes) == 1 and cli_json(test, "panes", name, *REMOTE) == panes, panes
    test.record("SSH and direct CLI found the same panes", session=name)
    return panes[0]["pane_id"]


def close_if_running(test, name):
    if name in cli_json(test, "list", *SHARED):
        test.cli("close", name, *SHARED)


def cli_scenario(test, desktop, proof_dir):
    name = "ssh-parity-cli"
    try:
        pane = new_session(test, desktop, name, proof_dir)
        proof = child_proof(proof_dir, "host")
        context = proof["context"]
        assert context["LAZTTY_SESSION_SCOPE"] == "ssh-share", context
        assert context["LAZTTY_SESSION"] == name and context["LAZTTY_PANE_ID"] == str(pane), context
        resolved = subprocess.run([context["LAZTTY_EXE"], "session", "panes"],
                                  env=dict(test.env, **context), cwd=test.cwd,
                                  capture_output=True, encoding="utf-8", timeout=15)
        assert resolved.returncode == 0, resolved
        assert json.loads(resolved.stdout) == cli_json(test, "panes", name, *SHARED)
        stale = dict(context, LAZTTY_SESSION_ID="stale")
        rejected = subprocess.run([context["LAZTTY_EXE"], "session", "panes"],
                                  env=dict(test.env, **stale), cwd=test.cwd,
                                  capture_output=True, encoding="utf-8", timeout=15)
        assert rejected.returncode == 1 and "has been replaced" in rejected.stderr, rejected
        cwd = test.cwd / "relative directory"
        cwd.mkdir()
        for command, label, flags in (
            ("split", "split", ("--pane-id", str(pane), "--right")),
            ("new-tab", "tab", ()),
        ):
            created = cli_json(test, command, name, *REMOTE, *flags, "--cwd", cwd.name,
                               "--", *argv(proof_dir, label, *ARGS))
            proof = child_proof(proof_dir, label)
            assert created["result"] == "created", created
            assert Path(proof["cwd"]).samefile(cwd) and proof["argv"] == ARGS, proof
        markers = set(test.root.glob("ssh-pane-*"))
        ssh = cli_json(test, "new-tab", name, *REMOTE, "--ssh-host", PANE_HOST)
        marker = wait_until(lambda: next(iter(set(test.root.glob("ssh-pane-*")) - markers), None),
                            12, "SSH host from control CLI")
        assert marker.read_text(encoding="utf-8") == PANE_HOST
        assert ssh["result"] == "created" and ssh["pane_id"] != pane
        test.record("SSH split and new tab preserved argv and resolved cwd on host")
        before = cli_json(test, "panes", name, *SHARED)
        # Focus/resize now share PaneTarget with the new actions. Exercise
        # their actual explicit remote resolution without selecting any GUI.
        assert cli_json(test, "focus", name, *REMOTE, "--pane-id", str(pane), "--right") == {
            "result": "focused", "moved": False,
        }
        assert cli_json(test, "resize", name, *REMOTE, "--pane-id", str(pane),
                        "--right", "--cells", "1") == {"result": "resized", "resized": True}
        resized = cli_json(test, "panes", name, *SHARED)
        assert resized != before
        before = resized
        replies = exchange(test, name, [
            {"op": "panes"},
            {"op": "resize", "pane_id": pane, "direction": "right", "cells": 1},
            {"op": "panes"},
        ])
        assert replies[0] == {"result": "panes", "panes": before}, replies
        assert replies[1] == {"result": "resized", "resized": True}, replies
        after = cli_json(test, "panes", name, *SHARED)
        assert after != before and replies[2] == {"result": "panes", "panes": after}, replies
        test.record("SSH control stdio agreed with the direct client and changed the split")
        test.cli("close", name, *REMOTE)
        assert cli_json(test, "list", *SHARED) == []
        test.record("close via SSH removed the same shared session")
    finally:
        close_if_running(test, name)


def gui_scenario(test, desktop, proof_dir, server_pid):
    name = GUI_SESSION
    pane = new_session(test, desktop, name, proof_dir)
    profile_dir = test.root / "remote"
    profile_dir.mkdir()
    profile = profile_dir / "laztty.ts"
    write_profile(profile, ["not-the-host-default.exe"], "#25374b")
    trace = test.output / "link-trace"
    trace.mkdir()
    environment = dict(test.env, LAZTTY_TEST_LINK_TRACE=str(trace),
                       LAZTTY_TEST_LINK_PYTHON=sys.executable, LAZTTY_TEST_LINK_ENTRY=str(ENTRY))
    remote = PrivateWindow(
        test.binary, profile_dir, test.output / "via-ssh-stderr.txt", None,
        arguments=("session", "attach", name, *REMOTE), desktop_name=desktop,
        input_trace=test.output / "ssh-native-pointer.log", environment=environment,
    )
    hover_failure = None
    try:
        host_link(test, server_pid, name, pane)
        try:
            hover_link(test, remote, trace)
        except ProbeTimeout as error:
            # An image assertion may fail after input restoration. Still test
            # settings and the divider; do not defer any ownership/input error.
            hover_failure = error
            test.record("SSH hover assertion failed", error=str(error))
        # The local window observes the host palette but cannot override an
        # older SSH view. The host shell remains independent of both colors.
        with session_window(test, desktop, "local-observer", [
            "session", "attach", name, *SHARED, "--config-file", test.profile,
        ], foreground=False) as observer:
            # A valid HWND and resize grips do not prove the observer has painted yet.
            show_color(observer, INITIAL_PALETTE, "local observer rendered the original shared palette")
            test.record("local observer rendered the original shared palette")
            write_profile(profile, ["not-the-host-default.exe"], "#395879")
            remote.focus_terminal()
            remote.key(0x78)  # F9: ReloadConfiguration
            show_color(observer, PALETTE, "SSH reload reached the shared palette")
            test.record("oldest SSH attachment reloaded the host palette")

        command = cli_json(test, "split", name, *REMOTE, "--pane-id", str(pane), "--right")
        assert command["result"] == "created", command
        drag_split(test, remote, name, pane)
        assert cli_json(test, "new-tab", name, *REMOTE)["result"] == "created"
        wait_until(lambda: len(list(proof_dir.glob("host-*.json"))) == 3, 12,
                   "host default after an SSH settings reload")
        test.record("SSH reload left the host's default program intact")
    finally:
        # Do not mask the original assertion or skip cleanup if its HWND disappeared.
        hwnd, pid = remote.hwnd, remote.pid
        hwnd_thread = owner(hwnd, None)
        children = child_processes(remote.pid)
        exit_code = remote.close()
        reap(children)
        observed = link_trace.evidence(trace)
        test.record("SSH GUI LinkAt wire evidence", **observed, pid=pid, hwnd=hwnd,
                    hwnd_thread_before_close=hwnd_thread, exit_code_after_close=exit_code)
    assert any(event.get("connected") for event in observed["response"]), "trace did not see StartWindow"
    assert not any("error" in event for event in observed["request"]), observed["request"]
    assert exit_code == 0, exit_code
    if hover_failure is not None:
        raise hover_failure


def check_ssh_flag_entrypoints(test):
    for arguments in (("attach", "unused"), ("list",)):
        result = test.cli(*arguments, "--ssh", PANE_HOST, required=False)
        assert result.returncode == 2 and "unexpected argument '--ssh'" in result.stderr, (
            arguments, result.returncode, result.stderr,
        )
        assert "--via-ssh" in result.stderr and "--ssh-share" not in result.stderr, result.stderr
    test.record("packaged attach and list reject --ssh and suggest --via-ssh")

    for label, name, arguments in (
        ("ordinary-ssh-pane", None, ("--ssh", PANE_HOST)),
        ("named-ssh-pane", "named-ssh-pane", ("session", "new", "named-ssh-pane", "--ssh", PANE_HOST)),
    ):
        case = test.root / label
        case.mkdir()
        before = set(test.root.glob("ssh-pane-*"))
        with patch.dict(test.env, {"LOCALAPPDATA": str(case)}), patch.dict(
            os.environ, test.env, clear=True,
        ), session_server(test.binary, case, test.output, test.report["sha256"],
                          label, name=name) as (server_pid, desktop):
            with session_window(test, desktop, label, [
                *arguments, "--no-config", "--cwd", test.cwd,
            ]):
                marker = wait_until(lambda: next(iter(set(test.root.glob("ssh-pane-*")) - before), None),
                                    12, f"{label} fixture process")
                assert marker.read_text(encoding="utf-8") == PANE_HOST
                require_children(server_pid, [{"pid": int(marker.name.removeprefix("ssh-pane-"))}])
                sessions = cli_json(test, "list")
                assert len(sessions) == 1 and (name is None or sessions == [name]), sessions
                # A split package admits only its pinned client on the pipe, so a
                # raw wire probe cannot query this pane's links here. The SSH-pane
                # file-link refusal is covered by Multiplexer::is_local_program and
                # the session link_at scope tests.
                assert len(cli_json(test, "panes", sessions[0])) == 1
                test.record(f"{label} opened a real hosted SSH pane", host=PANE_HOST)


def scenario(test):
    test.report.update(managed_server=True, transport="fixture-local SSH double to real bridge")
    cli_dir, gui_dir = (test.root / label for label in ("cli-children", "gui-children"))
    for folder in (cli_dir, gui_dir):
        folder.mkdir()
    check_ssh_flag_entrypoints(test)
    # Like the packaged-Desktop E2E, the controller stays on its own input
    # desktop. The helper opens only the isolated server/window desktop.
    with patch.dict(os.environ, test.env, clear=True), session_server(
        test.binary, test.root, test.output, test.report["sha256"], "ssh-parity",
        name=GUI_SESSION, ssh_share=True,
    ) as (server_pid, desktop):
        test.record("managed server ready on isolated pipe", pid=server_pid)
        # Both subcases are required. Finish CLI first, even if GUI later fails.
        cli_scenario(test, desktop, cli_dir)
        gui_scenario(test, desktop, gui_dir, server_pid)
        assert len(list(test.root.glob("bridge-*"))) >= 7, "missing bridge connections"

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if (os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"):
        parser.error("requires an isolated GitHub-hosted Windows runner")
    USER.SetProcessDPIAware()
    with TemporaryDirectory(prefix="laztty-ssh-parity-") as folder:
        root = Path(folder).resolve()
        test = isolated_check(args.binary, root, args.output.resolve())
        subprocess.run(["rustc", "--edition=2024", "-", "-o", root / "ssh.exe"],
                       input=SHIM, check=True, text=True, cwd=root)
        test.env["PATH"] = f"{root}{os.pathsep}{test.env['PATH']}"
        test.finish(lambda: scenario(test))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--fixture-link-trace"]:
        sys.exit(link_trace.relay(Path(sys.argv[2]), Path(sys.argv[3]), LINK_URL))
    if sys.argv[1:2] == ["--fixture"]:
        fixture_child(Path(sys.argv[2]), sys.argv[3], *sys.argv[4:])
    else:
        main()
