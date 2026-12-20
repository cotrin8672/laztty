# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise per-window WebView2 pages and Orzma in isolated named sessions.
Use --socket to test directory assets, or --placement for local RPC and overlays.
Use --blur or --split-blur to change tabs or split the pane during a drag.
"""
import argparse
import ctypes
from ctypes import wintypes
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time


def fixture(view):
    # Keep stdout on ConPTY so the interactive window launcher is exercised.
    failed = subprocess.run([view, "session", "attach", "missing-" + secrets.token_hex(6)],
                            stderr=subprocess.PIPE, timeout=30)
    Path("launch.json").write_text(json.dumps([failed.returncode, failed.stderr.decode(errors="replace")]))
    # The PTY can start before the first GUI. Start the form's initial
    # composition deadline only when the test can interact with the window.
    deadline = time.monotonic() + 45
    while not Path("window-ready").exists():
        if time.monotonic() > deadline:
            raise TimeoutError("first window did not open")
        time.sleep(.02)
    with open("reply", "wb") as output, open("stderr", "wb") as errors:
        proc = subprocess.Popen([view, "view", "--rows", "12", "--cols", "50", "form.html"],
                                stdout=output, stderr=errors)
        Path("pid").write_text(str(proc.pid))
        if "--read-keys" in sys.argv:
            Path("terminal").write_text(input(), encoding="utf-8")
        Path("status").write_text(str(proc.wait()))
    time.sleep(90)


def placement_fixture():
    from distribution_desktop.fixture import connect_control
    from distribution_desktop.pointer_evidence import POINTER_TRACE
    import os
    import traceback

    try:
        with connect_control() as control, control.makefile("rb") as source:
            control.settimeout(75)

            def send(op, **fields):
                control.sendall(json.dumps(dict(op=op, **fields)).encode() + b"\n")

            def receive(op=None):
                for line in source:
                    msg = json.loads(line)
                    if msg.get("op") == op:
                        if not msg.get("ok", True):
                            raise RuntimeError(msg)
                        return msg
                raise EOFError("placement socket closed")

            def mount(color, cols, rows, z, **anchor):
                html = """<!doctype html><style>body{margin:0;background:#COLOR}</style>
                <script>
                let n = 0;
                const trace = CAPTURE_POINTER;
                window.onclick = async e => {
                  const color = await window.orzma.call('hit', {
                    x:e.clientX, y:e.clientY, n:++n, pointer_events:trace.splice(0)
                  });
                  document.body.style.background = color;
                };
                </script>""".replace("COLOR", color).replace("CAPTURE_POINTER", POINTER_TRACE)
                send("register", kind="inline", html=html)
                instance = receive()["instance"]
                send("laztty.mount", instance=instance, cols=cols, rows=rows,
                     zindex=z, offset=dict(x=2, y=3), reqId=color, **anchor)
                assert receive("laztty.mount_result")["reqId"] == color
                return instance

            send("hello", token=os.environ["ORZMA_TOKEN"])
            parent = mount("bf5287", 28, 12, 4, viewport=dict(row=2, col=3))
            child = mount("3176dc", 14, 6, 5, relative_to=dict(instance=parent, row=2, col=2))
            results = []
            for i, (target, count, color) in enumerate([
                (child, 1, "#3ba96e"), (parent, 1, "#af61e4"), (child, 2, "#ce813c")
            ]):
                event = receive("call")
                assert event["instance"] == target and event["method"] == "hit", event
                assert event["params"]["n"] == count, event
                results.append(event["params"])
                if i < 2:
                    # Do not change the DOM. Exercise both reparenting directions
                    # and change hit testing independently of page lifetime.
                    for step in range(2):
                        req = f"{i}-{step}"
                        send("laztty.update", instance=child, reqId=req,
                             zindex=-1 if step == 0 else 5, interactive=bool(i))
                        assert receive("laztty.update_result")["reqId"] == req
                        time.sleep(.18)
                send("reply", reqId=event["reqId"], ok=True, value=color)
            Path("hits.json").write_text(json.dumps(results))
            wait_file_local = Path("close-parent")
            while not wait_file_local.exists():
                time.sleep(.05)
            send("unmount", instance=parent)
            time.sleep(90)
    except Exception:
        Path("stderr").write_text(traceback.format_exc())
        Path("status").write_text("1")
        raise


if __name__ == "__main__" and sys.argv[1:2] == ["--placement-fixture"]:
    placement_fixture()
    sys.exit()


# ConPTY launches this mode with Python -I -S. It cannot import sibling modules.
if __name__ == "__main__" and sys.argv[1:2] == ["--fixture"]:
    fixture(sys.argv[2])
    sys.exit()

if __name__ == "__main__" and sys.argv[1:2] == ["--socket-fixture"]:
    from distribution_desktop import fixture as socket_fixture
    socket_fixture.PAGE = Path.cwd() / "socket.html"
    console = socket_fixture.Console()
    console.send(socket_fixture.mark(9, 3, (204, 113, 17), 8))
    with socket_fixture.connect_control() as control:
        socket_fixture.mount(console, control, cols=30, rows=10)
        console.send(socket_fixture.cup(18, 0))
        time.sleep(90)
    sys.exit()

import psutil
from check_kitty_keyboard_windows import (
    VK_CONTROL, VK_LCONTROL, attached_keyboard, focus, hold_modifier, private_desktop, tap,
)
from check_session_server_windows import start_managed_server, USER, cleanup_servers, fixture_server, isolated_check
from distribution_desktop.pointer_evidence import enable_native_pointer_log, now_utc, verify_placement_hits
from distribution_desktop.window import GuiThreadInfo, gui_info, capture_client, client_to_screen, pack_point, bounds
from e2e_retry import retry_timeout
from webview_bootstrap_trace import verify_bootstrap
from win32_harness import ROOT, ProbeTimeout, pane_keys_complete, wait_until, wait_file

PAGE = """<!doctype html><meta charset=utf-8>
<style>
body{margin:0;background:#1974ad}
button,textarea{display:block;box-sizing:border-box;margin:4px;width:154px;height:42px;border:none}
#inc{background:#ae4425}
#edit{background:#76b31a}
#done{background:#ba56cf}
</style>
<button id=inc>Increment</button>
<textarea id=edit></textarea>
<button id=done>Submit</button>
<script>
let counter = 0, initial = null, page = Math.random().toString(36), wheel = 0;
document.addEventListener("wheel", e => {
  if (e.deltaY > 0) { wheel++; document.body.style.background = "#394c80"; }
});
inc.onclick = () => {initial = page; inc.style.background = "#28a285";inc.innerText = ++counter};
// The edit marker means the expected value is present, even if the native view regains focus.
const paintEdit = () => {edit.style.background = edit.value === "7" ? "#24bdcd" : "#6654ac"};
edit.onfocus = edit.oninput = paintEdit;
done.onclick = () => window.orzma.emit("submit", {counter,initial,page,wheel,text:edit.value});
</script>"""


def marker(check, client, rgb, label, *, seconds=18):
    def read():
        if (check.cwd / "status").exists():
            raise RuntimeError((check.cwd / "stderr").read_text(errors="replace"))
        image = capture_client(client.hwnd)
        box = bounds(image, rgb)
        if box and box[2] - box[0] > 30:
            image.save(check.output / f"{label}.png")
            return (box[0] + box[2]) // 2, (box[1] + box[3]) // 2
    try:
        return wait_until(read, seconds, label)
    except Exception:
        capture_client(client.hwnd).save(check.output / "failure.png")
        raise


def click(check, client, rgb, label, *, expected=None):
    point = marker(check, client, rgb, label)
    with attached_keyboard(USER.GetWindowThreadProcessId(client.hwnd, None)):
        focus(client.hwnd)
        USER.SendMessageW(client.hwnd, 0x86, 1, 0)
        USER.SendMessageW(client.hwnd, 0x07, 0, 0)
        # Approach from a different pixel even after a layer change.
        time.sleep(.2)
        for kind, dx in ((0x200, -3), (0x200, 0), (0x201, 0), (0x202, 0)):
            assert USER.PostMessageW(client.hwnd, kind, int(kind == 0x201), pack_point(point[0] + dx, point[1]))
        # Detaching the input queues mid-gesture can cancel capture before
        # the queued button-up. Keep them attached until the page responds.
        if expected:
            marker(check, client, *expected)
        else:
            time.sleep(.2)


def scenario(check, view, desktop):
    name = "surface-" + secrets.token_hex(5)
    check.report["session"] = name
    check.profile.write_text("return { font_size = 12 }", encoding="utf-8")
    (check.cwd / "form.html").write_text(PAGE, encoding="utf-8")
    def launch(label, *args):
        return check.open(label, ["session", *args], check.root, foreground=False, desktop=desktop)
    a = launch("first", "new", name, "--config-file", check.profile, "--cwd", check.cwd, "--", sys._base_executable,
               "-I", "-S", Path(__file__).resolve(), "--fixture", view)
    (check.cwd / "window-ready").touch()
    status, diagnostic = json.loads(wait_file(check.cwd / "launch.json"))
    assert status == 1 and "is unavailable" in diagnostic, (status, diagnostic)
    # marker reports the form's stderr if it exited before the first frame.
    click(check, a, (174, 68, 37), "initial",
          expected=((40, 162, 133), "first-sees-click"))
    caller = psutil.Process(int(wait_file(check.cwd / "pid")))
    # Elevated sessions intentionally do not write a persistent workspace.
    server, = (parent for parent in caller.parents() if fixture_server(parent, check))
    check.record("caller", pid=caller.pid)
    b = launch("second", "attach", name, "--config-file", check.profile)
    x, y = marker(check, b, (174, 68, 37), "second-fresh-counter")
    marker(check, a, (40, 162, 133), "first-keeps-counter")
    click(check, b, (174, 68, 37), "second-focus",
          expected=((40, 162, 133), "second-increment"))
    screen = wintypes.POINT(x, y)
    assert client_to_screen(b.hwnd, ctypes.byref(screen))
    assert USER.PostMessageW(b.hwnd, 0x200, 0, pack_point(x,y))
    assert USER.PostMessageW(b.hwnd, 0x20A, 0xFF880000, pack_point(screen.x,screen.y))
    marker(check, b, (57,76,128), "second-sees-wheel")
    click(check, b, (118, 179, 26), "text-control",
          expected=((102, 84, 172), "textarea-focused"))
    # MoveFocus transfers native focus to the WebView2 child. Returning
    # focus to laztty here would make the test type into the PTY.
    state = GuiThreadInfo(ctypes.sizeof(GuiThreadInfo))
    assert gui_info(USER.GetWindowThreadProcessId(b.hwnd, None), ctypes.byref(state))
    assert state.focus and state.focus != b.hwnd and USER.IsChild(b.hwnd, state.focus), state.focus
    tap(state.focus, ord("7"))
    marker(check, b, (36, 189, 205), "second-sees-edit")
    marker(check, a, (118, 179, 26), "first-independent-edit")
    assert not any(p.cmdline()[1:] == ["__surface-host"] for p in server.children())
    check.detach(a, force=True)
    marker(check, b, (36, 189, 205), "second-keeps-edit")
    check.detach(b, force=True)
    assert caller.is_running()
    c = launch("third", "attach", name, "--config-file", check.profile)
    marker(check, c, (174, 68, 37), "reattached-fresh-counter")
    marker(check, c, (118, 179, 26), "reattached-fresh-text")
    click(check, c, (174,68,37), "increment-again",
          expected=((40,162,133), "reattached-incremented"))
    click(check, c, (186, 86, 207), "submit")
    assert wait_file(check.cwd / "status") == "0"
    result = json.loads((check.cwd / "reply").read_bytes())
    assert result["counter"] == 1 and result["text"] == "", result
    assert result["wheel"] == 0 and result["page"] == result["initial"] and result["page"], result
    check.record("submitted once", **result)
    check.detach(c)
    check.cli("close", name)


def blur_scenario(check, view, desktop, split):
    name = "blur-" + secrets.token_hex(5)
    check.profile.write_text("""local act = require('laztty').action
return {
  default_prog = { 'cmd.exe', '/d', '/q' },
  keys = {
    { key = 'F2', action = act.SplitPane { direction = 'Right' } },
    { key = 'F4', action = act.SpawnTab },
    { key = 'F5', action = act.activate_tab(0) },
    { key = 'F6', action = act.ReleaseWebViewFocus },
    { key = '7', mods = 'CTRL', action = act.SendString('after-') },
    { key = 'v', mods = 'CTRL', action = function() return act.SendString('mapped\\r') end },
  }
}
""", encoding="utf-8")
    (check.cwd / "form.html").write_text("""<!doctype html><meta charset=utf-8>
<style>
body{margin:0;background:#1974ad}
button{display:block;width:160px;height:60px;border:none}
#drag{background:#ae4425}
#done{background:#ba56cf}
#edit{background:#76b31a;width:150px;height:36px}
</style>
<button id=drag>Drag</button><button id=done>Submit</button>
<textarea id=edit></textarea>
<script>
const events = [];
let pointerId;
edit.onfocus = () => {edit.style.background = "#6654ac"};
edit.onkeydown = e => {
  e.preventDefault();
  if (e.ctrlKey && e.key.toLowerCase() === "v") {
    events.push(["Ctrl+V", document.hasFocus()]);
    document.body.style.background = "#1974ad";
    edit.style.background = "#2676bc";
  }
};
drag.onpointerdown = e => {
  pointerId = e.pointerId;
  drag.setPointerCapture(e.pointerId);
  events.push(["down", e.buttons, document.hasFocus()]);
};
drag.onpointermove = e => {
  if (e.buttons === 1 && events.length === 1) {
    events.push(["drag", e.buttons, document.hasFocus()]);
    drag.style.background = "#28a285";
  }
};
// WebView2 may release capture before delivering the synthetic up outside
// the viewport. Observe the whole document and catch an accidental click.
drag.onclick = () => events.push(["unexpected click"]);
window.onpointerup = e => {
  // The later clicks to focus the textarea and submit are separate gestures.
  if (e.target === edit || e.target === done) return;
  events.push(["up", e.buttons, document.hasFocus()]);
  drag.style.background = "#24bdcd";
};
window.onblur = () => {
  events.push(["blur", document.hasFocus(), drag.hasPointerCapture(pointerId)]);
  document.body.style.background = "#394c80";
};
done.onclick = () => window.orzma.emit("submit", {events});
</script>""", encoding="utf-8")
    client = check.open("drag", ["session", "new", name, "--config-file", check.profile,
        "--cwd", check.cwd, "--", sys._base_executable,
        "-I", "-S", Path(__file__).resolve(), "--fixture", view, "--read-keys"],
        check.root, foreground=False, desktop=desktop)
    (check.cwd / "window-ready").touch()
    x, y = marker(check, client, (174, 68, 37), "before-drag")
    hwnd = client.hwnd

    def host_focus(label):
        state = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        assert gui_info(USER.GetWindowThreadProcessId(hwnd, None), ctypes.byref(state))
        check.record(label, window=hwnd, focus=state.focus)
        if label in ("dragging", "editing"):
            assert state.focus and USER.IsChild(hwnd, state.focus), state.focus
        else:
            assert state.focus == hwnd, state.focus
        return state.focus
    with attached_keyboard(USER.GetWindowThreadProcessId(hwnd, None)):
        focus(hwnd)
        USER.SendMessageW(hwnd, 0x86, 1, 0)
        USER.SendMessageW(hwnd, 0x07, 0, 0)
        assert USER.PostMessageW(hwnd, 0x200, 0, pack_point(x, y))
        assert USER.PostMessageW(hwnd, 0x201, 1, pack_point(x, y))
        assert USER.PostMessageW(hwnd, 0x200, 1, pack_point(x + 16, y))
        marker(check, client, (40, 162, 133), "dragging")
        # The local controller receives accelerator keys on its child HWND.
        child = host_focus("dragging")
        if split:
            # The form remains visible in the inactive pane. The submit click
            # below must also refocus it after the drag has been released.
            tap(child, 0x71)
        else:
            tap(child, 0x73)  # F4: open a terminal tab without releasing the drag.

            def hidden():
                image = capture_client(hwnd)
                if not bounds(image, (40, 162, 133)) and not bounds(image, (186, 86, 207)):
                    image.save(check.output / "hidden.png")
                    return True

            wait_until(hidden, 10, "old tab hidden")
            check.record("drag hidden", hwnd=hwnd, start=[x, y], end=[x + 16, y])
            tap(hwnd, 0x74)  # F5: restore the old tab.
        # Require the host-generated release and blur before posting WM_LBUTTONUP.
        marker(check, client, (36, 189, 205), "drag-released")
        host_focus("released")
        marker(check, client, (57, 76, 128), "page-blurred")
        assert USER.PostMessageW(hwnd, 0x202, 0, pack_point(x + 16, y))
    # Use a Lua callback and cancel the DOM default so neither side accesses the clipboard.
    click(check, client, (118, 179, 26), "edit",
          expected=((102, 84, 172), "textarea-focused"))
    terminal = check.cwd / "terminal"
    with attached_keyboard(USER.GetWindowThreadProcessId(hwnd, None)):
        child = host_focus("editing")
        with hold_modifier(child, VK_CONTROL, VK_LCONTROL):
            tap(child, ord("V"))
            wait_until(lambda: terminal.exists() or bounds(capture_client(hwnd), (38, 118, 188)),
                       10, "Ctrl+V in the focused textarea")
            assert not terminal.exists(), f"Ctrl+V leaked to the terminal: {wait_file(terminal)!r}"
        tap(child, 0x75)  # F6: return input to the terminal with the form still visible.
        marker(check, client, (57, 76, 128), "focus-released")
        with hold_modifier(hwnd, VK_CONTROL, VK_LCONTROL):
            tap(hwnd, ord("7"))  # Prefix distinguishes this line from an earlier leaked callback.
            tap(hwnd, ord("V"))
            received = wait_file(terminal, "mapped")
            check.record("terminal after release", received=received)
            assert pane_keys_complete(received, "after-mapped"), received
    click(check, client, (186, 86, 207), "submit")
    assert wait_file(check.cwd / "status") == "0"
    result = json.loads((check.cwd / "reply").read_bytes())
    check.record("drag events", **result)
    assert result["events"] == [
        ["down", 1, True], ["drag", 1, True], ["up", 0, True], ["blur", False, False],
        ["Ctrl+V", True], ["blur", False, False],
    ], result
    check.detach(client)
    check.cli("close", name)


def socket_scenario(check, desktop):
    name = "socket-" + secrets.token_hex(5)
    check.report["session"] = name
    check.profile.write_text("return { font_size = 12 }", encoding="utf-8")
    (check.cwd / "socket.html").write_text("""<!doctype html><meta charset=utf-8>
        <style>body{margin:0}button{width:160px;height:65px;background:#247dc6;border:none}</style>
        <button onclick="this.style.background='#1dca90'">Click</button>""", encoding="utf-8")
    a = check.open("socket", ["session", "new", name, "--config-file", check.profile,
        "--cwd", check.cwd, "--", sys.executable, Path(__file__).resolve(), "--socket-fixture"],
        check.root, foreground=False, desktop=desktop)
    x, y = marker(check, a, (36,125,198), "directory-asset")
    bgx, bgy = marker(check, a, (204,113,17), "transparent")
    assert x - 80 <= bgx <= x + 80 and y < bgy < y + 160
    click(check, a, (36,125,198), "socket-click",
          expected=((29,202,144), "socket-changed"))
    check.detach(a, force=True)
    b = check.open("socket-reattach", ["session", "attach", name, "--config-file", check.profile],
        check.root, foreground=False, desktop=desktop)
    marker(check, b, (36,125,198), "socket-recreated")
    check.record("socket directory mount and transparent background recreated")
    check.detach(b)
    check.cli("close", name)


def placement_scenario(check, desktop):
    name = "placement-" + secrets.token_hex(5)
    check.report["session"] = name
    check.profile.write_text("return { font_size = 12 }", encoding="utf-8")
    a = check.open("placement", ["session", "new", name, "--config-file", check.profile,
        "--cwd", check.cwd, "--", sys.executable, Path(__file__).resolve(), "--placement-fixture"],
        check.root, foreground=False, desktop=desktop)
    marker(check, a, (191, 82, 135), "viewport")
    for label, color, expected in [
        ("relative-child", (49, 118, 220), ((59, 169, 110), "child-replied")),
        ("through-child", (59, 169, 110), ((175, 97, 228), "parent-replied")),
        ("child-again", (59, 169, 110), ((206, 129, 60), "child-kept-dom")),
    ]:
        check.record("placement click queued next", label=label, pid=a.process.pid, started_utc=now_utc())
        click(check, a, color, label, expected=expected)
    first, parent, again = json.loads(wait_file(check.cwd / "hits.json"))
    verify_placement_hits(check.record, [first, parent, again])
    (check.cwd / "close-parent").touch()

    def absent():
        image = capture_client(a.hwnd)
        return not (bounds(image, (175, 97, 228)) or bounds(image, (206, 129, 60)))

    wait_until(absent, 10, "parent and child unmounted")
    check.record("overlay input, DOM continuity and cascade", hits=[first,parent,again])
    check.detach(a)
    check.cli("close", name)


def annotation_scenario(check, desktop, example):
    name = "annotation-" + secrets.token_hex(5)
    check.report["session"] = name
    check.profile.write_text("return { font_size = 12 }", encoding="utf-8")
    log = check.output.resolve() / "annotations.jsonl"
    if log.exists():
        log = log.with_name(f"{name}.jsonl")
    check.env["LAZTTY_ANNOTATION_LOG"] = str(log)
    check.report["annotation_log"] = log.name
    a = check.open("annotations", ["session", "new", name, "--config-file", check.profile,
        "--cwd", check.cwd, "--", example.resolve()], check.root, foreground=False, desktop=desktop)
    primary = (249, 208, 128)
    secondary = (55, 88, 93)
    ink = (255, 71, 93)
    click(check, a, primary, "card")
    marker(check, a, secondary, "viewer")
    click(check, a, primary, "enable-ink")

    def editing():
        box = bounds(capture_client(a.hwnd), primary)
        return box if box and box[2] - box[0] > 85 else None

    save = wait_until(editing, 15, "Save & done button")
    x, y = save[0] - 220, save[1] + 100
    with attached_keyboard(USER.GetWindowThreadProcessId(a.hwnd, None)):
        focus(a.hwnd)
        for msg, pressed in ((0x200, 0), (0x201, 1)):
            assert USER.PostMessageW(a.hwnd, msg, pressed, pack_point(x, y))
        for i in range(1, 31):
            time.sleep(.016)
            assert USER.PostMessageW(a.hwnd, 0x200, 1, pack_point(x + 5*i, y + 4*min(i, 30-i)))
        assert USER.PostMessageW(a.hwnd, 0x202, 0, pack_point(x+150, y))
    # Capture the committed line after the page has applied the save reply.
    # A frame captured immediately after posting button-up may still be drawing.
    click(check, a, primary, "save")
    wait_until(lambda: not editing(), 15, "save acknowledged and edit mode left")
    before = marker(check, a, ink, "stroke")
    check.detach(a, force=True)
    b = check.open("annotations-reattach", ["session", "attach", name, "--config-file", check.profile],
                   check.root, foreground=False, desktop=desktop)
    # The two WebViews can finish loading in either order.
    marker(check, b, secondary, "viewer-restored")
    after = marker(check, b, ink, "stroke-restored")
    assert all(abs(a-b) <= 1 for a,b in zip(before, after)), (before, after)
    check.record("saved stroke recovered after losing original GUI", before=before, after=after)
    click(check, b, secondary, "close-viewer")
    wait_until(lambda: not bounds(capture_client(b.hwnd), ink), 10, "annotation overlay removed")
    marker(check, b, primary, "card-restored")
    check.detach(b)
    check.cli("close", name)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, default=ROOT/"target/debug/laztty.exe")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--socket", action="store_true")
    mode.add_argument("--trace-bootstrap", action="store_true",
                      help="require and report first WebView startup milestones")
    mode.add_argument("--placement", action="store_true")
    mode.add_argument("--blur", action="store_true")
    mode.add_argument("--split-blur", action="store_true")
    mode.add_argument("--annotations", type=Path, help="path to the built annotations example")
    parser.add_argument("--out", type=Path, default=ROOT/"target/measurements/shared-webview")
    parser.add_argument("--managed-server", action="store_true",
                        help="run the server in the current Windows job")
    args = parser.parse_args()
    USER.SetProcessDPIAware()

    def attempt(path):
        with private_desktop() as (desktop, _), tempfile.TemporaryDirectory(
                prefix="laztty-shared-webview-") as root:
            check = isolated_check(args.binary, Path(root).resolve(), path)
            # Keep local and Orzma WebView2 profiles distinct under the fixture's
            # private LOCALAPPDATA. They use different custom scheme registrations.
            check.env.pop("WEBVIEW2_USER_DATA_FOLDER", None)
            log = check.output.resolve() / "session.log"
            log_filter = "laztty::session_window=debug,laztty::webview=debug"
            if args.trace_bootstrap:
                log_filter += ",laztty::session_server::surface=warn,laztty::webview_bootstrap=debug"
            check.env.update(LAZTTY_LOG_FILE=str(log), RUST_LOG=log_filter)
            if args.placement:
                enable_native_pointer_log(check.env, log, log_filter)
                check.report["native_pointer_log"] = log.name
            check.report["managed_server"] = args.managed_server
            primary = None
            try:
                start_managed_server(check, desktop, "webview")
                if args.annotations:
                    check.finish(lambda: annotation_scenario(check, desktop, args.annotations))
                elif args.placement:
                    check.finish(lambda: placement_scenario(check, desktop))
                elif args.blur or args.split_blur:
                    check.finish(lambda: blur_scenario(check, check.binary.resolve(), desktop, args.split_blur))
                elif args.socket:
                    check.finish(lambda: socket_scenario(check,desktop))
                else:
                    def run():
                        scenario(check, check.binary.resolve(), desktop)

                    if args.trace_bootstrap:
                        check.finish(lambda: verify_bootstrap(run, log, check.record))
                    else:
                        check.finish(run)
            except BaseException as error:
                primary = error
                raise
            finally:
                try:
                    cleanup_servers(check)
                    wait_until(lambda: not any(str(check.root) in " ".join(proc.info["cmdline"] or [])
                               for proc in psutil.process_iter(["cmdline"])), 45, "WebView2 shutdown")
                except ProbeTimeout as cleanup_error:
                    if primary is None:
                        raise
                    print(f"WebView2 shutdown cleanup failed: {cleanup_error}", flush=True)

    retry_timeout(args.out, attempt)


if __name__ == "__main__":
    main()
