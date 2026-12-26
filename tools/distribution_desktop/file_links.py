"""Click real VT links on the packaged, private desktop and observe the TS handler."""

import ctypes as ct
from ctypes import wintypes as wt
import json
from pathlib import Path
import sys

from . import fixture, pane_input, server
from .window import (WM_LBUTTONDOWN, WM_LBUTTONUP, api, bounds, check, kernel32, pack_point, post,
                     user32)

COLORS = {"file": (230, 251, 103), "missing": (44, 219, 154), "web": (243, 155, 131)}
ROWS = {"file": 4, "missing": 8, "web": 12}
WEB = "https://example.invalid/laztty-file-link"


class CursorInfo(ct.Structure):
    _fields_ = [("size", wt.DWORD), ("flags", wt.DWORD), ("cursor", wt.HANDLE), ("point", wt.POINT)]


get_cursor_info = api(user32, "GetCursorInfo", wt.BOOL, ct.POINTER(CursorInfo))
load_cursor = api(user32, "LoadCursorW", wt.HANDLE, wt.HINSTANCE, ct.c_void_p)
IDC_HAND = 32649


def pointer_is_hand():
    info = CursorInfo(ct.sizeof(CursorInfo))
    check(get_cursor_info(ct.byref(info)))
    return bool(info.flags & 1) and info.cursor == load_cursor(None, ct.c_void_p(IDC_HAND))


def press(window, point):
    """Queue only the button messages once the real hover is drawn.

    The aligned cursor already rests on the glyph and Windows delivered the
    hover. A queued synthetic move here could be followed by a pointer leave
    that drops the click before the server's link reply.
    """
    location = pack_point(*point)
    check(post(window.hwnd, WM_LBUTTONDOWN, 1, location))
    check(post(window.hwnd, WM_LBUTTONUP, 0, location))


def paths(case):
    return case / "document with spaces.txt", case / "missing document.txt"


def urls(case):
    document, missing = paths(case)
    return {"file": document.as_uri(), "missing": missing.as_uri(), "web": WEB}


def fixture_child(case):
    console = fixture.Console()
    stdin = api(kernel32, "GetStdHandle", wt.HANDLE, wt.DWORD)(-10)
    set_mode = api(kernel32, "SetConsoleMode", wt.BOOL, wt.HANDLE, wt.DWORD)
    check(set_mode(stdin, 0x0200))  # VT input, without echo and line buffering.
    read = api(kernel32, "ReadConsoleW", wt.BOOL, wt.HANDLE, ct.c_void_p, wt.DWORD,
               ct.POINTER(wt.DWORD), ct.c_void_p)
    units = (ct.c_char * 1024)()
    count = wt.DWORD()
    with (case / "input.utf16").open("wb", buffering=0) as capture:
        console.send(f"{fixture.ESC}[?25l{fixture.ESC}[2J")
        for label, url in urls(case).items():
            red, green, blue = COLORS[label]
            console.send(fixture.cup(ROWS[label], 6)
                         + f"{fixture.ESC}[38;2;{red};{green};{blue}m{fixture.ESC}]8;;{url}{fixture.ST}"
                         + "OPEN LINK" + f"{fixture.ESC}]8;;{fixture.ST}{fixture.ESC}[0m")
        console.send(fixture.cup(18, 0))
        fixture.mark_ready(case)
        while True:
            check(read(stdin, units, len(units) // 2, ct.byref(count), None))
            if not count.value:
                return
            capture.write(units[:count.value * 2])


def prepare(case, entry):
    case.mkdir()
    document, _ = paths(case)
    document.write_text("Private file-link fixture; never open a default application.", encoding="utf-8")
    command = json.dumps([sys.executable, str(entry), "--file-link-fixture", str(case)])
    (case / "laztty.ts").write_text(f'''import {{ action, config, run }} from "laztty";
import {{ lazttyDark }} from "laztty/themes";
config({{
  script: {{ timeLimit: 1000 }},
  shell: {{ program: {command} }},
  font: {{ family: "Consolas", size: 12 }},
  window: {{ backdrop: "none", opacity: 1, startMaximized: false, cols: 80, rows: 20 }},
  theme: {{ ...lazttyDark, background: "#17283f", foreground: "#efefef" }},
  openLink(link) {{
    // Send a synchronous acknowledgement to the actual originating ConPTY.
    // Do not launch an external app or alter the user's file associations.
    run(action.sendText(JSON.stringify(link) + "\\n"));
    return "handled";
  }},
}});
''', encoding="utf-8")


def received(case):
    text = (case / "input.utf16").read_bytes().decode("utf-16-le")
    if text and not text.endswith(("\r", "\n")):
        return None  # The PTY may split input across reads.
    return [json.loads(line) for line in text.splitlines() if line]


def expect(window, case, expected):
    def matched():
        actual = received(case)
        if actual is None:
            return None
        if actual != expected[:len(actual)]:
            raise RuntimeError(f"Unexpected openLink acknowledgement: {actual!r}")
        return actual == expected
    window.until(matched, "exact openLink input")
    return expected


def run(case, entry, binaries, output, report):
    prepare(case, entry)
    binary = Path(binaries["laztty.exe"]["path"])
    build = server.build_id(binary)
    expected = []
    with (pane_input.session_server(binary, case, output, build, "file-links") as (owner, desktop),
          pane_input.gui(binary, case, output, desktop, "file-links",
                         input_trace=output / "file-links-pointer.log") as window):
        ready = window.until(lambda: (case / "ready").is_file(), "file-link PTY fixture")
        assert ready
        pane_input.require_children(owner, [json.loads((case / "ready").read_text(encoding="utf-8"))])
        window.focus_terminal()
        report["points"] = {}
        targets = urls(case)

        def click(label, verify):
            box = window.until(lambda: bounds(window.capture(), COLORS[label]), f"{label} link glyph")
            point = ((box[0] + box[2]) // 2, (box[1] + box[3]) // 2)
            # Enter the link from a plain cell above it, as a real pointer does.
            neutral = (point[0], box[1] - max(16, box[3] - box[1] + 8))
            report["points"][label] = point

            def gesture(at):
                if at != point:
                    return None
                # The link's hover reply draws its underline below the glyph;
                # press only then, still on the worker attached to the desktop.
                window.until(lambda: (rect := bounds(window.capture(), COLORS[label])) and rect[3] > box[3],
                             f"{label} link underline after hovering")
                report.setdefault("hand_cursor", {})[label] = pointer_is_hand()
                press(window, at)
                return "hover-then-click"

            # Keep the real hosted input desktop active until the matching
            # reply and callback have been observed, not merely until posting
            # the buttons. Restoring it earlier can deliver a real pointer leave.
            with window.aligned_pointer(True, gesture) as move:
                move(neutral)
                move(point)
                verify()

        try:
            # The web link first: it separates the click path from file checks.
            expected.append({"url": WEB, "paneId": 0})
            click("web", lambda: expect(window, case, expected))
            expected.append({"url": targets["file"], "path": str(paths(case)[0]), "paneId": 0})
            click("file", lambda: expect(window, case, expected))
            click("missing", lambda: window.until(
                lambda: "Cannot open file link" in pane_input.window_title(window),
                "native rejection of the missing document",
            ))
            expect(window, case, expected)
            report["acknowledgements"] = expected
            report["missing_rejected"] = True
        except Exception:
            report["observed_input"] = (case / "input.utf16").read_bytes().decode("utf-16-le", errors="replace")
            report["window_title"] = pane_input.window_title(window)
            try:
                report["focused"] = window.owned_focus() is not None
            except Exception as error:  # Evidence only; keep the original failure.
                report["focused"] = repr(error)
            window.capture().save(output / "file-link-failure.png")
            # Artifacts are not always reachable; put the evidence in the job log.
            print(f"file-link failure: title={report['window_title']!r} "
                  f"input={report['observed_input']!r} points={report.get('points')!r} "
                  f"hand={report.get('hand_cursor')!r} focused={report['focused']!r}", flush=True)
            for log in (output / "file-links.log", output / "file-links-server.log",
                        output / "file-links-pointer.log"):
                if log.is_file():
                    tail = log.read_text(encoding="utf-8", errors="replace").splitlines()[-40:]
                    print(f"--- {log.name} (last {len(tail)} lines)", *tail, sep="\n", flush=True)
            raise
    print("Private desktop: file URI and web link callbacks matched; missing document rejected", flush=True)
