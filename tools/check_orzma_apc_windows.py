# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil==7.2.2", "cbor2>=5.6,<6"]
# ///
"""Exercise native Orzma on Logon and from the SSH-share GUI through a private loopback bridge.

The fixture's ssh.exe starts only this sibling Laztty image's existing bridge.
It does not use a network, installed SSH configuration, or user keys.
"""

import argparse
import base64
from contextlib import ExitStack
import ctypes as ct
import csv
from ctypes import wintypes as wt
from hashlib import sha256
import json
import os
import re
import secrets
import shutil
import subprocess
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time
import traceback
from unittest.mock import patch

from session_wire_probe import check_hello, with_fixture_bridge
from build_windows import binary_arch, install, stage_conpty
from distribution_desktop import bundle, fixture, pane_input, server
from distribution_desktop.orzma_geometry import complete_placements
from distribution_desktop.pointer_evidence import record_fixture_click, use_hosted_cursor_alignment
from distribution_desktop.window import (
    PrivateWindow, WindowEnum, api, bounds, cef_broker, check, child_processes, enum_desktop,
    input_desktop_name, kernel32, owner, private_webviews, reap, set_thread_dpi, window_class,
)

PAGE = (20, 173, 147)
CLICKED = (180, 52, 213)
TYPED = (44, 104, 234)
MARKERS = ((38, 140, 231), (171, 202, 43), (230, 117, 52),
           (37, 207, 219), (214, 163, 53), (205, 122, 183), (138, 45, 214), (25, 146, 170))
MENU = (218, 84, 29)
ENTRY = Path(__file__).resolve()



def raw_replies():
    stdin = api(kernel32, "GetStdHandle", wt.HANDLE, wt.DWORD)(-10)
    set_mode = api(kernel32, "SetConsoleMode", wt.BOOL, wt.HANDLE, wt.DWORD)
    check(set_mode(stdin, 0x0200))  # VT input without echo or line buffering.
    read = api(kernel32, "ReadConsoleW", wt.BOOL, wt.HANDLE, wt.LPWSTR, wt.DWORD,
               ct.POINTER(wt.DWORD), ct.c_void_p)

    def through_dsr():
        # The same PTY returns the ordinary DSR only after interpreting APC.
        data, chunk, count = "", ct.create_unicode_buffer(256), wt.DWORD()
        while len(data) < 4096:
            check(read(stdin, chunk, len(chunk), ct.byref(count), None))
            if not count.value:
                raise RuntimeError("ConPTY input closed before DSR")
            data += chunk[:count.value]
            if re.search(r"\x1b\[\d+;\d+R", data):
                return data
        raise RuntimeError("ConPTY input exceeded the probe reply bound")

    def key():
        char, count = ct.create_unicode_buffer(1), wt.DWORD()
        check(read(stdin, char, 1, ct.byref(count), None))
        return char[:count.value]

    return through_dsr, key


def marker_cells():
    mark, zero, one = "\U0010eeef", "\u0305", "\u030d"
    base = f"{fixture.ESC}[38;5;4;58;5;1m"

    def row(index, diacritic):
        return fixture.cup(index, 4) + base + mark + diacritic + zero + mark * 3

    return row(2, zero) + row(3, one) + f"{fixture.ESC}[0m"


def child(case, mode):
    try:
        console = fixture.Console()
        read, read_key = raw_replies()
        console.send(f"{fixture.ESC}[?25l{fixture.ESC}[2J")
        fixture.mark_ready(case)
        view = b"""<!doctype html><meta charset="utf-8">
<style>html,body{margin:0;width:100%;height:100%;background:rgb(20,173,147)}</style>
<body><script>
const field = document.createElement('input');
field.setAttribute('aria-label', 'page input');
field.style.cssText = 'position:fixed;width:1px;height:1px;opacity:0';
document.body.addEventListener('click', () => {
  if (!field.isConnected) document.body.append(field);
  field.focus();
  document.body.style.backgroundColor = 'rgb(180,52,213)';
});
field.addEventListener('input', e => {
  if (e.isTrusted && field.value === 'jzjk')
    document.body.style.backgroundColor = 'rgb(44,104,234)';
});</script>"""
        encoded = base64.b64encode(view).decode("ascii")
        virtual = base64.b64encode(view + b"""<script>
let bad = false;
document.body.addEventListener('click', e => {
  bad ||= e.clientX < innerWidth * .75 || e.clientY >= innerHeight * .5;
  if (bad) document.body.style.backgroundColor = 'red';
});</script>""").decode("ascii")
        count = {"enabled": 3, "unicode": 8}[mode]
        for phase, marker in enumerate(MARKERS[:count]):
            while not (case / f"send-{phase}").is_file():
                if phase == 2 and (request := case / "read-key").is_file():
                    request.unlink()
                    note = case / "terminal-key.tmp"
                    note.write_text(read_key(), encoding="utf-8")
                    note.rename(case / "terminal-key")
                time.sleep(0.02)
            if phase == 0:
                commands = (
                    f"{fixture.ESC}_Oa=q,i=700,e=T{fixture.ST}"
                    f"{fixture.ESC}_Oa=T,i=3,p=1,c=22,r=7,C=1,t=d;{encoded}{fixture.ST}"
                )
            elif phase == 1:
                commands = (fixture.cup(10, 12)
                            + f"{fixture.ESC}_Oa=p,i=3,p=1,c=12,r=3,C=1{fixture.ST}")
            elif phase == 2:
                commands = f"{fixture.ESC}_Oa=d,d=I,i=3{fixture.ST}"
            elif phase == 3:
                commands = (
                    f"{fixture.ESC}_Oa=q,i=700,e=T,U=1{fixture.ST}"
                    f"{fixture.ESC}_Oa=T,i=4,p=1,c=4,r=2,U=1,t=d;{virtual}{fixture.ST}"
                )
            elif phase in (4, 6):
                commands = marker_cells()
            elif phase == 5:
                commands = fixture.mark(2, 5, MENU, 2)
            else:
                commands = f"{fixture.ESC}_Oa=d,d=I,i=4{fixture.ST}"
            console.send(fixture.cup(3, 3) + commands + fixture.mark(0, 0, marker, 4) + f"{fixture.ESC}[6n")
            replies = re.findall(r"\x1b_O([^\x1b]*)\x1b\\", read())
            note = case / f"reply-{phase}.tmp"
            note.write_text(json.dumps(replies), encoding="ascii")
            note.rename(case / f"reply-{phase}")
        while True:
            time.sleep(0.1)
    except Exception:
        (case / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


def require_no_modal(window):
    """Only inspect windows owned by our test process on its private desktop."""
    candidates = []
    owners = {window.pid, *(p.pid for p in child_processes(window.pid))}

    @WindowEnum
    def visit(candidate, _):
        pid = wt.DWORD()
        name = ct.create_unicode_buffer(32)
        owner(candidate, ct.byref(pid))
        if pid.value in owners:
            window_class(candidate, name, len(name))
            if name.value == "#32770":
                candidates.append(candidate)
        return True

    check(enum_desktop(window.desktop, visit, 0))
    if candidates:
        raise RuntimeError("Offline Orzma unexpectedly opened a dialog")


def probe(windows, case, output, report, *, hosted, unicode, prewarm=False, keyboard=False, keep_until_exit=False):
    aligned = use_hosted_cursor_alignment(hosted)
    brokers = {}

    def send(phase, name, expected):
        (case / f"send-{phase}").touch(exist_ok=False)
        frames = {}
        reply_data = None
        reply_path = case / f"reply-{phase}"
        for label, window in windows.items():
            def rendered():
                require_no_modal(window)
                error = case / "child-error.txt"
                if error.is_file():
                    raise RuntimeError(error.read_text(encoding="utf-8"))
                frame = window.capture()
                if not bounds(frame, MARKERS[phase]):
                    return None
                try:
                    data = reply_path.read_bytes()
                except (FileNotFoundError, PermissionError):
                    return None
                return frame, data

            frame, reply_data = window.until(rendered, f"{label} {name}: terminal output after APC")
            frame.save(output / f"{label}-{name}.png")
            frames[label] = frame
        replies = json.loads(reply_data)
        report.setdefault("pty_replies", {})[name] = replies
        if replies != expected:
            raise RuntimeError(f"{name}: expected Orzma replies {expected}, observed {replies}")
        return frames

    def shown(name, phase, cells):
        # DSR confirms APC processing, not a completed WebView composition.
        last = {}
        frames = {}

        def projected():
            for label, window in windows.items():
                require_no_modal(window)
                frame = frames[label] = window.capture()
                last[label] = bounds(frame, MARKERS[phase]), bounds(frame, PAGE)
            return complete_placements(last, cells)

        try:
            locations = windows["owner"].until(projected, f"{name} matching rendered rectangles", timeout=20)
        except RuntimeError as error:
            raise RuntimeError(f"{name}: last (grid marker, page) rectangles: {last}") from error
        for label, frame in frames.items():
            frame.save(output / f"{label}-{name}.png")
        for label, window in windows.items():
            broker, profile = cef_broker(window, case)
            if brokers.setdefault(label, (broker, profile)) != (broker, profile):
                raise RuntimeError(f"{name}: placement replaced the {label} broker")
        if len({profile for _, profile in brokers.values()}) != len(windows):
            raise RuntimeError(f"{name}: GUI attachments shared a browser profile")
        report.setdefault("cef_pids", {})[name] = {k: p.pid for k, (p, _) in brokers.items()}
        report.setdefault("placements", {})[name] = locations
        return locations

    def removed(name, color, retain=False):
        for label, window in windows.items():
            window.until(lambda: not bounds(window.capture(), color), f"{label} {name}")
            require_no_modal(window)
        if retain:
            if not all(p.is_running() and path.is_dir() for p, path in brokers.values()):
                raise RuntimeError("Last page deletion terminated a retained broker")
            return
        windows["owner"].until(
            lambda: all(not p.is_running() and not path.exists() for p, path in brokers.values())
            and not private_webviews(case), f"{name}: private browser and profile removed",
        )
        brokers.clear()
        report["browser_closed"] = True

    if prewarm:
        for label, window in windows.items():
            def ready():
                try:
                    return bool(cef_broker(window, case)[0].children())
                except RuntimeError:
                    return False
            window.until(ready, f"{label} prewarmed browser")
            brokers[label] = cef_broker(window, case)
        report["cef_pids"] = {"prewarm": {k: p.pid for k, (p, _) in brokers.items()}}
    elif private_webviews(case):
        raise RuntimeError("CEF started before the first page with prewarm disabled")

    send(0, "mounted", ["i=700,e=T;OK", "i=3,p=1;OK"])
    mounted = shown("page", 0, (3, 3, 22, 7))
    send(1, "placed-again", ["i=3,p=1;OK"])
    moved = shown("moved", 1, (12, 10, 12, 3))
    if mounted["owner"] == moved["owner"]:
        raise RuntimeError("a=p did not move or resize the presentation")

    for label, window in windows.items():
        left, top, right, bottom = moved[label]

        def verify_focus_release():
            window.until(lambda: bounds(window.capture(), CLICKED), f"{label} page-local click result")
            # CEF OSR has no focus HWND. Verify actual input destinations on
            # both sides of F6 rather than inferring focus from GetFocus.
            if aligned:
                window.until(lambda: window.owned_focus() == window.hwnd, f"{label} GUI owns keyboard")
            for key in "JZJK":  # both a mismatch and a terminal-only 'jk' mapping
                window.key(ord(key))
            window.until(lambda: bounds(window.capture(), TYPED),
                         f"{label} page received the complete native text jzjk")
            report.setdefault("webview_native_edit", {})[label] = "jzjk"
            window.key(0x75)  # F6 routes to ReleaseWebViewFocus.
            if aligned:
                window.until(lambda: window.owned_focus() == window.hwnd,
                             f"{label} focus returned to its terminal")
            key = "v" if label == "owner" else "u"
            (case / "read-key").touch(exist_ok=False)
            window.key(ord(key.upper()))
            reply = case / "terminal-key"
            window.until(reply.is_file, f"{label} ConPTY read the post-F6 key")
            received = reply.read_text(encoding="utf-8")
            reply.unlink()
            if received != key:
                raise RuntimeError(f"{label}: expected {key!r} only after F6, got {received!r}")
            report.setdefault("post_release_key", {})[label] = received
            window.until(lambda: bounds(window.capture(), TYPED), f"{label} page still visible")
            if aligned:
                report.setdefault("native_focus_release", {})[label] = True

        after = verify_focus_release if aligned else None
        point = ((left + right) // 2, (top + bottom) // 2)
        with (record_fixture_click(window, output, report, label, point, moved[label]),
              window.aligned_click(hosted, after=after) as click):
            click(point)
            # On an inactive private desktop we can post keys and verify both
            # destinations, but GetGUIThreadInfo requires the input desktop.
            if keyboard and not aligned:
                verify_focus_release()
            final_color = TYPED if aligned or keyboard else CLICKED
            window.until(lambda: bounds(window.capture(), final_color), f"{label} final page state")
            window.capture().save(output / f"{label}-clicked.png")
        if label == "owner" and "ssh_guest" in windows:
            require_no_modal(windows["ssh_guest"])
            if not bounds(windows["ssh_guest"].capture(), PAGE):
                raise RuntimeError("The owner's in-page click changed the guest's private WebView")
    send(2, "deleted", ["i=3;OK"])
    removed("deleted page removed", TYPED if aligned or keyboard else CLICKED,
            retain=unicode or keep_until_exit)
    report.update(no_modal=True, rendered=True, page_click=True, deleted=True)

    if unicode:
        registered = send(3, "virtual-template", ["i=700,e=T,U=1;OK", "i=4,p=1;OK"])
        if any(bounds(frame, PAGE) for frame in registered.values()):
            raise RuntimeError("A virtual Orzma template rendered before its marker cells arrived")
        send(4, "unicode-markers", [])
        pages = shown("unicode-page", 4, (4, 2, 4, 2))
        send(5, "unicode-menu", [])
        def check_cells(label, name, color, covered):
            window = windows[label]
            left, top, right, bottom = pages[label]
            w, h = (right - left) // 4, (bottom - top) // 2

            def capture():
                frame = window.capture().convert("RGB")
                for row in range(2):
                    for col in range(4):
                        expected = MENU if covered and row == 0 and col in (1, 2) else color
                        point = left + col * w + w // 2, top + row * h + h // 2
                        if frame.getpixel(point) != expected:
                            return None
                return frame

            window.until(capture, f"{label} {name}").save(output / f"{label}-{name}.png")

        for label, window in windows.items():
            check_cells(label, "fragmented", PAGE, True)
            left, top, right, bottom = pages[label]
            w, h = (right - left) // 4, (bottom - top) // 2
            window.click((left + w + w // 2, top + h // 2))
            window.click((right - w // 2, top + h // 2))
            check_cells(label, "fragment-click", CLICKED, True)
        send(6, "unicode-restore", [])
        for label in windows:
            # All eight cells must retain the clicked DOM, including the gap.
            check_cells(label, "restored", CLICKED, False)
        report["unicode_partial_overwrite"] = True
        deleting = time.monotonic()
        send(7, "unicode-deleted", ["i=4;OK"])
        removed("Unicode-marker page removed", CLICKED)
        report["cleanup_seconds"] = time.monotonic() - deleting
        if report["cleanup_seconds"] < 3.9:
            raise RuntimeError("Retained broker exited before the four-second deadline")
        report.update(unicode_markers_rendered=True, unicode_page_deleted=True)
    return brokers



def application_parent_evidence(case):
    """Observe the real profile parent without modifying its owner or ACL."""
    user_rows = list(csv.reader(subprocess.check_output(
        ["whoami.exe", "/user", "/fo", "csv", "/nh"]
    ).decode("ascii", errors="replace").splitlines()))
    if len(user_rows) != 1 or len(user_rows[0]) != 2:
        raise RuntimeError("Cannot identify the fixture user's SID")
    integrity = set(re.findall(
        rb"S-1-16-[0-9]+", subprocess.check_output(["whoami.exe", "/groups", "/fo", "csv", "/nh"])
    ))
    if len(integrity) != 1:
        raise RuntimeError("Cannot identify the fixture process's integrity level")
    env = dict(os.environ, LAZTTY_TEST_PARENT=str(case / "laztty"))
    owner_sid = subprocess.check_output(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
         "[IO.Directory]::GetAccessControl($env:LAZTTY_TEST_PARENT, [Security.AccessControl.AccessControlSections]::Owner)"
         ".GetOwner([System.Security.Principal.SecurityIdentifier]).Value"],
        env=env, text=True, timeout=15,
    ).strip()
    evidence = {"user_sid": user_rows[0][1], "owner_sid": owner_sid,
                "integrity": integrity.pop().decode("ascii")}
    if evidence["owner_sid"] != evidence["user_sid"]:
        raise RuntimeError(f"New profile parent must be owned by the token user: {evidence}")
    return evidence


def wait_record(window, path, description, validate):
    """Validate the first readable copy of a fixture's atomically published record."""
    def ready():
        try:
            data = path.read_bytes()
        except (FileNotFoundError, PermissionError):
            # Windows can list the published name while it still denies a reader.
            return False
        validate(json.loads(data))
        return True

    window.until(ready, description)


def run(args, output, case, report, *, ssh_share):
    data = args.binary.read_bytes()
    source = args.binary.resolve()
    if server.is_split(source):
        (case / "stage").mkdir()
        binary = server.copy_package(source, case / "stage")
    else:
        binary = case / "stage" / "laztty.exe"
        stage_conpty(binary.parent, binary_arch(data))
        # The complete image identifies the pipe. Do not risk hitting an existing
        # user's session even if running this fixture with the same release binary.
        install(binary, data + secrets.token_bytes(32))
        shutil.copytree(source.with_name("cef"), binary.with_name("cef"))
    binaries = server.images(binary)
    build = server.build_id(binary)
    report.update(source_sha256=sha256(data).hexdigest(), fixture_sha256=build)
    if ssh_share:
        ssh = binary.with_name("ssh.exe")
        if args.bridge_fixture is not None:
            install(ssh, args.bridge_fixture.read_bytes())
        else:
            source = ENTRY.with_name("distribution_desktop") / "orzma_ssh_fixture.rs"
            subprocess.run(["rustc", "--edition=2024", str(source), "-o", str(ssh)], check=True, cwd=case)
    mode = "unicode" if args.unicode else "enabled"
    keep_until_exit = not (args.unicode or args.no_retention)
    retention = "" if keep_until_exit else f", webviewKeepAliveSeconds: {4 if args.unicode else 0}"
    launch = ", ".join(json.dumps(arg, ensure_ascii=False)
                       for arg in (sys.executable, str(ENTRY), "--fixture", str(case), mode))
    (case / "laztty.ts").write_text(f"""import {{ action, config, keymap }} from "laztty";

config({{
  window: {{ webviewPrewarm: {json.dumps(args.prewarm)}{retention} }},
  script: {{ timeLimit: 1000 }},
  shell: {{ program: [{launch}] }},
  font: {{ family: "Consolas", size: 12 }},
}});
keymap.set("n", "<F6>", action.releaseWebviewFocus());
keymap.set("n", "jk", action.releaseWebviewFocus());
""", encoding="utf-8")
    check(set_thread_dpi(ct.c_void_p(-4)))
    # Nothing leaves this fixture's process environment or private desktop.
    env = {"RUST_LOG": "warn,laztty::webview_bootstrap=debug"}
    if ssh_share:
        env["PATH"] = str(binary.parent) + ";" + os.environ["PATH"]
    if (case / "laztty").exists():
        raise RuntimeError("Orzma ownership fixture requires a fresh application parent")
    with patch.dict("os.environ", env):
        name = "orzma-apc-share" if ssh_share else None
        owner_args = ("session", "new", name, "--ssh-share") if name else ()
        with pane_input.session_server(binary, case, output, build, "orzma-apc",
                                       name=name, ssh_share=ssh_share) as (server_pid, desktop):
            @patch.dict(os.environ, RUST_LOG=env["RUST_LOG"] + ",laztty::webview_input=debug")
            def open_window(label, arguments):
                # One GUI per private input desktop, matching independent
                # clients and keeping overlapping windows out of hit testing.
                window = PrivateWindow(
                    binary, case, output / f"{label}-client.log", None, arguments=arguments,
                    desktop_name=desktop if label == "owner" else None, webview_profile_override=False,
                )

                def close():
                    children = child_processes(window.pid)
                    report.setdefault("gui_exits", {})[label] = window.close()
                    try:
                        if label in retained:
                            broker, profile = retained[label]
                            if broker.is_running() or profile.exists():
                                raise RuntimeError(f"{label}: retained host or profile survived GUI exit")
                    finally:
                        reap(children)
                    if report["gui_exits"][label] != 0:
                        raise RuntimeError(f"{label} GUI exited with {report['gui_exits'][label]}")

                fixtures.callback(close)
                return window

            retained = {}
            with ExitStack() as fixtures:
                owner = open_window("owner", owner_args)
                wait_record(owner, case / "ready", "owned ConPTY child",
                            lambda pane: pane_input.require_children(server_pid, [pane]))
                report["runtime"] = bundle.loaded_runtime(server_pid, binaries)
                windows = {"owner": owner}
                if name:
                    windows["ssh_guest"] = open_window(
                        "ssh_guest", ("session", "attach", name, "--via-ssh", "fixture.invalid")
                    )
                    reply_file = binary.with_name("orzma-bridge-hello.json")
                    wait_record(windows["ssh_guest"], reply_file, "fixture-local SSH bridge Hello",
                                lambda reply: check_hello(reply, build, server_pid, host_desktop=False))
                    with (output / "ssh-role-stderr.log").open("wb") as errors:
                        with_fixture_bridge(binary, case, env, errors, build, server_pid,
                                            lambda _send, _exchange, _read: None)
                    report["ssh_attachment_role"] = "bridge to fixture PID; host-only recovery rejected"
                    report["transport"] = "loopback via SSH client and laztty __session-bridge"
                retained = probe(windows, case, output, report, hosted=args.hosted, unicode=args.unicode,
                                 keyboard=args.keyboard, prewarm=args.prewarm, keep_until_exit=keep_until_exit)
                evidence = application_parent_evidence(case)
                print("application_parent", json.dumps(evidence), flush=True)
                if args.hosted and evidence["integrity"] != "S-1-16-12288":
                    raise RuntimeError("Hosted ownership regression must use High integrity")
                report["application_parent"] = evidence
            if keep_until_exit:
                report.update(browser_closed=True, retained_until_exit=True)


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--fixture":
        child(Path(sys.argv[2]), sys.argv[3])
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--bridge-fixture", type=Path, help="prebuilt test-only SSH relay executable")
    parser.add_argument("--hosted", action="store_true",
                        help="use the existing hosted-only native cursor alignment")
    parser.add_argument("--prewarm", action="store_true")
    parser.add_argument("--keyboard", action="store_true",
                        help="exercise rapid page typing and F6 routing on an inactive desktop")
    lifetime = parser.add_mutually_exclusive_group()
    lifetime.add_argument("--no-retention", action="store_true", help="test zero-second host retention")
    lifetime.add_argument("--unicode", action="store_true",
                          help="verify virtual placement and four-second retention")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True)
    report = {"passed": False, "windows_build": sys.getwindowsversion().build}
    original = input_desktop_name()
    try:
        for name, ssh_share in (("logon_owner", False), ("ssh_share", True)):
            details = report[name] = {}
            folder = output / name
            folder.mkdir()
            with TemporaryDirectory(prefix="laztty-orzma-apc-") as case:
                run(args, folder, Path(case), details, ssh_share=ssh_share)
            if input_desktop_name() != original:
                raise RuntimeError("The original input desktop was not restored")
        local, shared = report["logon_owner"], report["ssh_share"]
        if local["pty_replies"] != shared["pty_replies"]:
            raise RuntimeError("Logon and SSH-share servers returned different APC replies")

        def relative_placements(result, attachment):
            anchor_x, anchor_y, *_ = result["placements"]["page"][attachment]
            return {name: (left - anchor_x, top - anchor_y, right - left, bottom - top)
                    for name, mounts in result["placements"].items()
                    for left, top, right, bottom in [mounts[attachment]]}

        expected = relative_placements(local, "owner")
        for attachment in ("owner", "ssh_guest"):
            actual = relative_placements(shared, attachment)
            if actual != expected:
                raise RuntimeError(f"{attachment}: different placement geometry than Logon: {actual}")
        report["same_placement_geometry"] = expected
        report["passed"] = True
    except Exception:
        report["error"] = traceback.format_exc()
        print(report["error"], file=sys.stderr)
    finally:
        (output / "result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
