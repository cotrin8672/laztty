# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil==7.2.2"]
# ///
"""Verify offline Orzma on a local owner session, and that an SSH-shared session has no APC view."""

import argparse
import base64
import ctypes as ct
from ctypes import wintypes as wt
from hashlib import sha256
import json
import re
import secrets
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time
import traceback
from unittest.mock import patch

from build_windows import binary_arch, install, stage_conpty
from distribution_desktop import bundle, fixture, pane_input
from distribution_desktop.window import (
    PrivateWindow, WindowEnum, api, bounds, check, child_processes, enum_desktop,
    input_desktop_name, kernel32, owner, private_webviews, reap, set_thread_dpi, window_class,
)

PAGE = (20, 173, 147)
CLICKED = (180, 52, 213)
MARKERS = ((38, 140, 231), (171, 202, 43), (230, 117, 52), (37, 207, 219), (214, 163, 53))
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


def marker_cells():
    mark, zero, one = "\U0010eeef", "\u0305", "\u030d"
    base = f"{fixture.ESC}[38;5;4;58;5;1m"

    def row(index, diacritic):
        return fixture.cup(index, 4) + base + mark + diacritic + zero + mark * 3

    return row(2, zero) + row(3, one) + f"{fixture.ESC}[0m"


def child(case, mode):
    try:
        console = fixture.Console()
        read = raw_replies()
        console.send(f"{fixture.ESC}[?25l{fixture.ESC}[2J")
        fixture.mark_ready(case)
        view = b"""<!doctype html><meta charset="utf-8">
<style>html,body{margin:0;width:100%;height:100%;background:rgb(20,173,147)}</style>
<body><script>document.body.addEventListener('click', () => {
document.body.style.backgroundColor = 'rgb(180,52,213)';
});</script>"""
        encoded = base64.b64encode(view).decode("ascii")
        count = {"blocked": 1, "enabled": 2, "unicode": 5}[mode]
        for phase, marker in enumerate(MARKERS[:count]):
            while not (case / f"send-{phase}").is_file():
                time.sleep(0.02)
            if phase == 0:
                commands = (
                    f"{fixture.ESC}_Oa=q,i=700,e=T{fixture.ST}"
                    f"{fixture.ESC}_Oa=T,i=3,p=1,c=22,r=7,C=1,t=d;{encoded}{fixture.ST}"
                )
            elif phase == 1:
                commands = f"{fixture.ESC}_Oa=d,d=I,i=3{fixture.ST}"
            elif phase == 2:
                commands = (
                    f"{fixture.ESC}_Oa=q,i=700,e=T,U=1{fixture.ST}"
                    f"{fixture.ESC}_Oa=T,i=4,p=1,c=4,r=2,U=1,t=d;{encoded}{fixture.ST}"
                )
            elif phase == 3:
                commands = marker_cells()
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

    @WindowEnum
    def visit(candidate, _):
        pid = wt.DWORD()
        name = ct.create_unicode_buffer(32)
        owner(candidate, ct.byref(pid))
        if pid.value == window.pid:
            window_class(candidate, name, len(name))
            if name.value == "#32770":
                candidates.append(candidate)
        return True

    check(enum_desktop(window.desktop, visit, 0))
    if candidates:
        raise RuntimeError("Offline Orzma unexpectedly opened a dialog")


def probe(window, case, output, report, *, hosted, ssh_share, unicode):
    def send(phase, name, expected):
        (case / f"send-{phase}").touch(exist_ok=False)

        def rendered():
            require_no_modal(window)
            error = case / "child-error.txt"
            if error.is_file():
                raise RuntimeError(error.read_text(encoding="utf-8"))
            frame = window.capture()
            return frame if bounds(frame, MARKERS[phase]) and (case / f"reply-{phase}").is_file() else None

        frame = window.until(rendered, f"{name}: ordinary terminal output after APC")
        frame.save(output / f"{name}.png")
        replies = json.loads((case / f"reply-{phase}").read_bytes())
        report.setdefault("pty_replies", {})[name] = replies
        if replies != expected:
            raise RuntimeError(f"{name}: expected Orzma replies {expected}, observed {replies}")
        return frame

    if ssh_share:
        frame = send(0, "ssh-share-blocked", [])
        if any(bounds(frame, color) for color in (PAGE, CLICKED)) or private_webviews(case):
            raise RuntimeError("Offline Orzma created a WebView in an SSH-shared session")
        report["apc_blocked"] = True
        return

    send(0, "mounted", ["i=700,e=T;OK", "i=3,p=1;OK"])

    def page_pixels():
        require_no_modal(window)
        return bounds(window.capture(), PAGE)

    try:
        page = window.until(page_pixels, "offline Orzma HTML page without a dialog", timeout=20)
    except RuntimeError:
        window.capture().save(output / "last-page-frame.png")
        raise
    window.capture().save(output / "page.png")
    if not private_webviews(case):
        raise RuntimeError("Rendered offline page did not use a private browser profile")
    point = ((page[0] + page[2]) // 2, (page[1] + page[3]) // 2)
    with window.aligned_click(hosted) as click:
        click(point)
        window.until(lambda: bounds(window.capture(), CLICKED), "offline JavaScript click result")
        window.capture().save(output / "clicked.png")
        send(1, "deleted", ["i=3;OK"])
        window.until(lambda: not bounds(window.capture(), CLICKED), "deleted page removed")
    require_no_modal(window)
    window.until(lambda: not private_webviews(case), "deleted page browser profile closed")
    report.update(no_modal=True, rendered=True, page_click=True, deleted=True, browser_closed=True)

    if unicode:
        registered = send(2, "virtual-template", ["i=700,e=T,U=1;OK", "i=4,p=1;OK"])
        if bounds(registered, PAGE) or private_webviews(case):
            raise RuntimeError("A virtual Orzma template rendered before its marker cells arrived")
        send(3, "unicode-markers", [])
        window.until(page_pixels, "Unicode-marker Orzma HTML page", timeout=20)
        window.capture().save(output / "unicode-page.png")
        if not private_webviews(case):
            raise RuntimeError("Unicode-marker page did not use a private browser profile")
        send(4, "unicode-deleted", ["i=4;OK"])
        window.until(lambda: not bounds(window.capture(), PAGE), "Unicode-marker page removed")
        window.until(lambda: not private_webviews(case), "Unicode-marker page browser closed")
        require_no_modal(window)
        report.update(unicode_markers_rendered=True, unicode_page_deleted=True)


def run(args, output, case, report, *, ssh_share):
    data = args.binary.read_bytes()
    binary = case / "stage" / "laztty.exe"
    stage_conpty(binary.parent, binary_arch(data))
    # The complete image identifies the pipe. Do not risk hitting an existing
    # user's session even if running this fixture with the same release binary.
    install(binary, data + secrets.token_bytes(32))
    binaries = {name: {"path": str(binary.parent / name), "sha256": bundle.sha256(binary.parent / name)}
                for name in bundle.RUNTIME}
    build = binaries[binary.name]["sha256"]
    report.update(source_sha256=sha256(data).hexdigest(), fixture_sha256=build)
    mode = "blocked" if ssh_share else "unicode" if args.unicode else "enabled"
    launch = ", ".join(json.dumps(arg, ensure_ascii=False)
                       for arg in (sys.executable, str(ENTRY), "--fixture", str(case), mode))
    (case / "laztty.lua").write_text(f"""return {{
  default_prog = {{ {launch} }},
  font = 'Consolas', font_size = 12,
}}
""", encoding="utf-8")
    check(set_thread_dpi(ct.c_void_p(-4)))
    # This only changes this test driver's inherited environment; no registry
    # settings, user profiles, or globally enabled WebView debugging.
    with patch.dict("os.environ", {"RUST_LOG": "warn,laztty::webview_bootstrap=debug"}):
        name = "orzma-apc-share" if ssh_share else None
        arguments = ("session", "new", name, "--ssh-share") if name else ()
        with pane_input.session_server(binary, case, output, build, "orzma-apc",
                                       name=name, ssh_share=ssh_share) as (server, desktop):
            # WebView2 gives this environment override precedence over the
            # unique profile requested by each offline page. Keep LOCALAPPDATA
            # private, but let the application create and verify those profiles.
            window = PrivateWindow(
                binary, case, output / "client.log", None, arguments=arguments,
                desktop_name=desktop, webview_profile_override=False,
            )
            try:
                window.until(lambda: (case / "ready").is_file(), "owned ConPTY child")
                pane_input.require_children(server, [json.loads((case / "ready").read_bytes())])
                report["runtime"] = bundle.loaded_runtime(server, binaries, localappdata=case)
                probe(window, case, output, report,
                      hosted=args.hosted, ssh_share=ssh_share, unicode=args.unicode)
            finally:
                children = child_processes(window.pid)
                report["gui_exit"] = window.close()
                reap(children)
    if report["gui_exit"] != 0:
        raise RuntimeError(f"Laztty exited with {report['gui_exit']}")


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--fixture":
        child(Path(sys.argv[2]), sys.argv[3])
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--hosted", action="store_true",
                        help="use the existing hosted-only native cursor alignment")
    parser.add_argument("--unicode", action="store_true",
                        help="also verify virtual placement using a 4-by-2 block of Unicode markers")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True)
    report = {"passed": False, "windows_build": sys.getwindowsversion().build}
    original = input_desktop_name()
    try:
        for name, ssh_share in (("ssh_share", True), ("logon_owner", False)):
            details = report[name] = {}
            folder = output / name
            folder.mkdir()
            with TemporaryDirectory(prefix="laztty-orzma-apc-") as case:
                run(args, folder, Path(case), details, ssh_share=ssh_share)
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
