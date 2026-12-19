# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil==7.2.2"]
# ///
"""Exercise offline Orzma APC with a development executable on a private Windows desktop."""

import argparse
import base64
from contextlib import closing
import ctypes as ct
from ctypes import wintypes as wt
import json
import re
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time
import traceback
from unittest.mock import patch

from build_windows import binary_arch, install, stage_conpty
from check_session_protocol_windows import Wire, endpoint
from distribution_desktop import bundle, fixture, pane_input
from distribution_desktop.window import (
    PrivateWindow, WindowEnum, api, bounds, check, child_processes, enum_desktop,
    input_desktop_name, kernel32, owner, post, reap, set_thread_dpi, user32, window_class,
)

PAGE = (20, 173, 147)
CLICKED = (180, 52, 213)
BLOCKED = (230, 91, 31)
MARKERS = ((38, 140, 231), (171, 202, 43), (32, 201, 100), (6, 123, 221))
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

    return through_dsr


def child(case):
    try:
        console = fixture.Console()
        read = raw_replies()
        console.send(f"{fixture.ESC}[?25l{fixture.ESC}[2J")
        fixture.mark_ready(case)
        for phase, marker in enumerate(MARKERS):
            while not (case / f"send-{phase}").is_file():
                time.sleep(0.02)
            red, green, blue = PAGE if phase == 2 else BLOCKED
            html = f"""<!doctype html><meta charset="utf-8">
<style>html,body{{margin:0;width:100%;height:100%;background:rgb({red},{green},{blue})}}</style>
<body><script>document.body.addEventListener('click', () => {{
document.body.style.backgroundColor = 'rgb(180,52,213)';
}});</script>"""
            encoded = base64.b64encode(html.encode()).decode("ascii")
            if phase == 2:
                # The window's owner decision and PTY output travel on
                # separate queues. Do not send the page until the grant is live.
                deadline = time.monotonic() + 8
                while True:
                    console.send(f"{fixture.ESC}_Oa=q,i=700,e=T{fixture.ST}{fixture.ESC}[6n")
                    answer = read()
                    if f"{fixture.ESC}_Oi=700,e=T;OK{fixture.ST}" in answer:
                        break
                    if time.monotonic() >= deadline:
                        raise RuntimeError(f"Owner approval did not enable the PTY capability: {answer!r}")
                    time.sleep(0.02)
            command = f"{fixture.ESC}_Oa=T,i={phase + 1},p=1,c=22,r=7,C=1,t=d;{encoded}{fixture.ST}"
            console.send(fixture.cup(3, 3) + command + fixture.mark(0, 0, marker, 4) + f"{fixture.ESC}[6n")
            frame_replies = re.findall(r"\x1b_O([^\x1b]*)\x1b\\", read())
            note = case / f"reply-{phase}.tmp"
            note.write_text(json.dumps(frame_replies), encoding="ascii")
            note.rename(case / f"reply-{phase}")
        while True:
            time.sleep(0.1)
    except Exception:
        (case / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


def consent(window, *, allow):
    """Answer only Laztty's own visible modal on the isolated test desktop."""
    get_owner = api(user32, "GetWindow", wt.HWND, wt.HWND, wt.UINT)
    get_item = api(user32, "GetDlgItem", wt.HWND, wt.HWND, ct.c_int)

    def dialog():
        matches = []

        @WindowEnum
        def visit(candidate, _):
            pid = wt.DWORD()
            name = ct.create_unicode_buffer(32)
            owner(candidate, ct.byref(pid))
            if pid.value == window.pid and get_owner(candidate, 4) == window.hwnd:
                window_class(candidate, name, len(name))
                if name.value == "#32770":
                    matches.append(candidate)
            return True

        check(enum_desktop(window.desktop, visit, 0))
        if len(matches) > 1:
            raise RuntimeError(f"Expected one owner consent dialog, found {len(matches)}")
        return matches[0] if matches else None

    window.focus_terminal()
    window.key(0x75)  # F6 is the test-only allow key.
    modal = window.until(dialog, "Laztty Orzma consent dialog")
    # Queue a click on the test modal's actual Yes/No button (IDYES=6, IDNO=7).
    check(post(check(get_item(modal, 6 if allow else 7)), 0x00F5, 0, 0))  # BM_CLICK
    window.until(lambda: dialog() is None, "consent dialog closed")


def probe(window, case, output, report, *, hosted):
    def send(phase, name):
        (case / f"send-{phase}").touch(exist_ok=False)

        def rendered():
            error = case / "child-error.txt"
            if error.is_file():
                raise RuntimeError(error.read_text(encoding="utf-8"))
            frame = window.capture()
            return frame if bounds(frame, MARKERS[phase]) and (case / f"reply-{phase}").is_file() else None

        frame = window.until(rendered, f"{name}: ordinary terminal output after APC")
        frame.save(output / f"{name}.png")
        replies = json.loads((case / f"reply-{phase}").read_bytes())
        report.setdefault("pty_replies", {})[name] = replies
        expected = ["i=3,p=1;OK"] if phase == 2 else []
        if replies != expected:
            raise RuntimeError(f"{name}: expected Orzma replies {expected}, observed {replies}")
        return frame

    def absent(frame):
        if any(bounds(frame, color) for color in (PAGE, CLICKED, BLOCKED)):
            raise RuntimeError("Unexpected WebView pixels without consent")

    absent(send(0, "ungranted"))
    # Consent requires a genuinely foreground attachment. On the hosted
    # runner, keep the same owned private input desktop for the full gesture
    # through its PTY reply, just as for the subsequent native page click.
    with window.aligned_click(hosted) as click:
        consent(window, allow=False)
        absent(send(1, "declined"))
        consent(window, allow=True)
        send(2, "granted")
        try:
            page = window.until(lambda: bounds(window.capture(), PAGE), "approved Orzma HTML page", timeout=20)
        except RuntimeError:
            window.capture().save(output / "last-page-frame.png")
            raise
        window.capture().save(output / "approved-page.png")
        point = ((page[0] + page[2]) // 2, (page[1] + page[3]) // 2)
        click(point)
        window.until(lambda: bounds(window.capture(), CLICKED), "offline JavaScript click result")
        window.capture().save(output / "clicked.png")
        window.focus_terminal()
        window.key(0x76)  # F7 is the test-only revoke key.
        window.until(lambda: not bounds(window.capture(), CLICKED), "revoked page removed")
        absent(send(3, "revoked"))
    report.update(ungranted=True, declined=True, approved=True, page_click=True, revoked=True)


def run(args, output, case, report):
    data = args.binary.read_bytes()
    binary = case / "stage" / "laztty.exe"
    stage_conpty(binary.parent, binary_arch(data))
    install(binary, data)
    binaries = {name: {"path": str(binary.parent / name), "sha256": bundle.sha256(binary.parent / name)}
                for name in bundle.RUNTIME}
    build = binaries[binary.name]["sha256"]
    launch = ", ".join(json.dumps(arg, ensure_ascii=False)
                       for arg in (sys.executable, str(ENTRY), "--fixture", str(case)))
    (case / "laztty.lua").write_text(f"""local laztty = require 'laztty'
return {{
  default_prog = {{ {launch} }},
  font = 'Consolas', font_size = 12,
  keys = {{
    {{ key = 'F6', action = laztty.action.AllowOrzmaApc }},
    {{ key = 'F7', action = laztty.action.RevokeOrzmaApc }},
  }},
}}
""", encoding="utf-8")
    check(set_thread_dpi(ct.c_void_p(-4)))
    # This only changes this test driver's inherited environment; no registry
    # settings, user profiles, or globally enabled WebView debugging.
    with patch.dict("os.environ", {"LAZTTY_DEV_ORZMA_APC": "1",
                                   "RUST_LOG": "warn,laztty::webview_bootstrap=debug"}):
        with pane_input.session_server(binary, case, output, build, "orzma-apc") as (server, desktop):
            with closing(Wire(endpoint(build), {server})) as wire:
                if "orzma-apc-offline-v2" not in wire.handshake(build)["features"]:
                    raise RuntimeError("The owner test server does not advertise the development APC capability")
            # WebView2 gives this environment override precedence over the
            # unique profile requested by each offline page. Keep LOCALAPPDATA
            # private, but let the application create and verify those profiles.
            window = PrivateWindow(
                binary, case, output / "client.log", None, desktop_name=desktop,
                webview_profile_override=False,
            )
            try:
                window.until(lambda: (case / "ready").is_file(), "owned ConPTY child")
                pane_input.require_children(server, [json.loads((case / "ready").read_bytes())])
                report["runtime"] = bundle.loaded_runtime(server, binaries, localappdata=case)
                probe(window, case, output, report, hosted=args.hosted)
            finally:
                children = child_processes(window.pid)
                report["gui_exit"] = window.close()
                reap(children)
    if report["gui_exit"] != 0:
        raise RuntimeError(f"Laztty exited with {report['gui_exit']}")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--fixture":
        child(Path(sys.argv[2]))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--hosted", action="store_true",
                        help="use the existing hosted-only native cursor alignment")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True)
    report = {"passed": False, "windows_build": sys.getwindowsversion().build}
    original = input_desktop_name()
    try:
        with TemporaryDirectory(prefix="laztty-orzma-apc-") as folder:
            run(args, output, Path(folder), report)
        if input_desktop_name() != original:
            raise RuntimeError("The original input desktop was not restored")
        report["passed"] = True
    except Exception:
        report["error"] = traceback.format_exc()
        print(report["error"], file=sys.stderr)
    finally:
        (output / "result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
