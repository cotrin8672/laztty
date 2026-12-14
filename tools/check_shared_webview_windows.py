# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise a live form across two attached windows and a zero-window interval.

Run with uv run --script tools/check_shared_webview_windows.py. Add --socket
for the Orzma directory registration and transparent overlay, --blur to leave
a dragged WebView by switching tabs, --split-blur to split it instead, or --probe with
the test executable reported by cargo test -p laztty --bin laztty --no-run
to check preedit, commit, resizing and RGBA directly in the host. Both blur modes
also check Ctrl+V in a textarea and in the terminal after ReleaseWebViewFocus.
"""
import argparse
import ctypes
from ctypes import wintypes
import json
from pathlib import Path
import secrets
import subprocess
import sys
import time
from tempfile import TemporaryDirectory


def fixture(view):
    with open("reply", "wb") as output, open("stderr", "wb") as errors:
        proc = subprocess.Popen([view, "--rows", "12", "--cols", "50", "form.html"],
                                stdout=output, stderr=errors)
        Path("pid").write_text(str(proc.pid))
        if "--read-keys" in sys.argv:
            Path("terminal").write_text(input(), encoding="utf-8")
        Path("status").write_text(str(proc.wait()))
    time.sleep(90)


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
from check_session_server_windows import DesktopProcess, start_managed_server
from check_workspace_recovery_windows import USER, cleanup_servers, isolated_check, workspace
from distribution_desktop.window import capture_client, client_to_screen, pack_point, bounds
from win32_harness import ROOT, pane_keys_complete, wait_until, wait_file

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
let counter = 0, initial = null, page = crypto.randomUUID(), wheel = 0;
document.addEventListener("wheel", e => {
  if (e.deltaY > 0) { wheel++; document.body.style.background = "#394c80"; }
});
inc.onclick = () => {initial = page; inc.style.background = "#28a285";inc.innerText = ++counter};
edit.oninput = () => {edit.style.background = "#24bdcd"};
done.onclick = () => chrome.webview.postMessage({counter,initial,page,wheel,text:edit.value});
</script>"""


def marker(check, client, rgb, label):
    def read():
        if (check.cwd / "status").exists():
            raise RuntimeError((check.cwd / "stderr").read_text(errors="replace"))
        image = capture_client(client.hwnd)
        box = bounds(image, rgb)
        if box and box[2] - box[0] > 30:
            image.save(check.output / f"{label}.png")
            return (box[0] + box[2]) // 2, (box[1] + box[3]) // 2
    try:
        return wait_until(read, 18, label)
    except Exception:
        capture_client(client.hwnd).save(check.output / "failure.png")
        raise


def click(check, client, rgb, label):
    point = marker(check, client, rgb, label)
    with attached_keyboard(USER.GetWindowThreadProcessId(client.hwnd, None)):
        focus(client.hwnd)
        USER.SendMessageW(client.hwnd, 0x86, 1, 0)
        USER.SendMessageW(client.hwnd, 0x07, 0, 0)
        for kind in (0x200, 0x201, 0x200, 0x202):
            assert USER.PostMessageW(client.hwnd, kind, int(kind == 0x201), pack_point(*point))
        time.sleep(.2)


def scenario(check, view, desktop):
    name = "surface-" + secrets.token_hex(5)
    check.profile.write_text("return { font_size = 12 }", encoding="utf-8")
    (check.cwd / "form.html").write_text(PAGE, encoding="utf-8")
    def launch(label, *args):
        return check.open(label, ["session", *args], check.root, foreground=False, desktop=desktop)
    a = launch("first", "new", name, "--config-file", check.profile, "--cwd", check.cwd, "--", sys._base_executable,
               "-I", "-S", Path(__file__).resolve(), "--fixture", view)
    _, server = workspace(check, name)
    caller = psutil.Process(int(wait_file(check.cwd / "pid")))
    check.record("caller", pid=caller.pid)
    click(check, a, (174, 68, 37), "initial")
    marker(check, a, (40, 162, 133), "first-sees-click")
    b = launch("second", "attach", name, "--config-file", check.profile)
    x, y = marker(check, b, (40, 162, 133), "second-sees-click")
    screen = wintypes.POINT(x, y)
    assert client_to_screen(b.hwnd, ctypes.byref(screen))
    assert USER.PostMessageW(b.hwnd, 0x200, 0, pack_point(x,y))
    assert USER.PostMessageW(b.hwnd, 0x20A, 0xFF880000, pack_point(screen.x,screen.y))
    marker(check, a, (57,76,128), "first-sees-wheel")
    click(check, b, (118, 179, 26), "text-control")
    with attached_keyboard(USER.GetWindowThreadProcessId(b.hwnd, None)):
        focus(b.hwnd)
        tap(b.hwnd, ord("7"))
    marker(check, a, (36, 189, 205), "first-sees-edit")
    host, = [p for p in server.children() if p.cmdline()[1:] == ["__surface-host"]]
    check.record("host", pid=host.pid)
    check.detach(a, force=True)
    check.detach(b, force=True)
    assert caller.is_running() and host.is_running()
    c = launch("third", "attach", name, "--config-file", check.profile)
    marker(check, c, (40, 162, 133), "reattached-counter")
    marker(check, c, (36, 189, 205), "reattached-text")
    click(check, c, (186, 86, 207), "submit")
    assert wait_file(check.cwd / "status") == "0"
    result = json.loads((check.cwd / "reply").read_bytes())
    assert result["counter"] == 1 and result["text"] == "7", result
    assert result["wheel"] == 1 and result["page"] == result["initial"] and result["page"], result
    check.record("submitted once", **result)
    check.detach(c)
    check.cli("close", name)


def blur_scenario(check, view, desktop, split):
    from distribution_desktop.window import GuiThreadInfo, gui_info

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
edit.onkeydown = e => {
  e.preventDefault();
  if (e.ctrlKey && e.key.toLowerCase() === "v") {
    events.push(["Ctrl+V", document.hasFocus()]);
    document.body.style.background = "#1974ad";
    edit.style.background = "#2676bc";
  }
};
drag.onpointerdown = e => {
  drag.setPointerCapture(e.pointerId);
  events.push(["down", e.buttons, document.hasFocus()]);
};
drag.onpointermove = e => {
  if (e.buttons === 1 && events.length === 1) {
    events.push(["drag", e.buttons, document.hasFocus()]);
    drag.style.background = "#28a285";
  }
};
drag.onpointerup = e => {
  events.push(["up", e.buttons, document.hasFocus()]);
  drag.style.background = "#24bdcd";
};
window.onblur = () => {
  events.push(["blur", document.hasFocus()]);
  document.body.style.background = "#394c80";
};
done.onclick = () => chrome.webview.postMessage({events});
</script>""", encoding="utf-8")
    client = check.open("drag", ["session", "new", name, "--config-file", check.profile,
        "--cwd", check.cwd, "--", sys._base_executable,
        "-I", "-S", Path(__file__).resolve(), "--fixture", view, "--read-keys"],
        check.root, foreground=False, desktop=desktop)
    x, y = marker(check, client, (174, 68, 37), "before-drag")
    _, server = workspace(check, name)
    host, = [p for p in server.children() if p.cmdline()[1:] == ["__surface-host"]]

    def host_focus(label):
        state = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        queues = [dict(thread=t.id, active=state.active, focus=state.focus) for t in host.threads()
                  if gui_info(t.id, ctypes.byref(state)) and (state.active or state.focus)]
        check.record(label, host=host.pid, queues=queues)
        assert queues and any(q["focus"] for q in queues) == (label == "dragging"), queues

    hwnd = client.hwnd
    with attached_keyboard(USER.GetWindowThreadProcessId(hwnd, None)):
        focus(hwnd)
        USER.SendMessageW(hwnd, 0x86, 1, 0)
        USER.SendMessageW(hwnd, 0x07, 0, 0)
        assert USER.PostMessageW(hwnd, 0x200, 0, pack_point(x, y))
        assert USER.PostMessageW(hwnd, 0x201, 1, pack_point(x, y))
        assert USER.PostMessageW(hwnd, 0x200, 1, pack_point(x + 16, y))
        marker(check, client, (40, 162, 133), "dragging")
        host_focus("dragging")
        if split:
            # The form remains visible in the inactive pane. The submit click
            # below must also refocus it after the drag has been released.
            tap(hwnd, 0x71)
        else:
            tap(hwnd, 0x73)  # F4: open a terminal tab without releasing the drag.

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
    click(check, client, (118, 179, 26), "edit")
    terminal = check.cwd / "terminal"
    with attached_keyboard(USER.GetWindowThreadProcessId(hwnd, None)):
        focus(hwnd)
        with hold_modifier(hwnd, VK_CONTROL, VK_LCONTROL):
            tap(hwnd, ord("V"))
            wait_until(lambda: terminal.exists() or bounds(capture_client(hwnd), (38, 118, 188)),
                       10, "Ctrl+V in the focused textarea")
            assert not terminal.exists(), f"Ctrl+V leaked to the terminal: {wait_file(terminal)!r}"
        tap(hwnd, 0x75)  # F6: return input to the terminal with the form still visible.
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
        ["down", 1, True], ["drag", 1, True], ["up", 0, True], ["blur", False],
        ["Ctrl+V", True], ["blur", False],
    ], result
    check.detach(client)
    check.cli("close", name)


def socket_scenario(check, desktop):
    name = "socket-" + secrets.token_hex(5)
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
    click(check, a, (36,125,198), "socket-click")
    marker(check, a, (29,202,144), "socket-changed")
    check.detach(a, force=True)
    b = check.open("socket-reattach", ["session", "attach", name, "--config-file", check.profile],
        check.root, foreground=False, desktop=desktop)
    marker(check, b, (29,202,144), "socket-retained")
    check.record("socket directory mount and transparent background retained")
    check.detach(b)
    check.cli("close", name)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, default=ROOT/"target/debug/laztty.exe")
    parser.add_argument("--view", type=Path, default=ROOT/"target/debug/laztty-view.exe")
    parser.add_argument("--probe", type=Path, help="laztty unit test executable for the isolated Host probe")
    parser.add_argument("--managed-server", action="store_true")
    parser.add_argument("--socket", action="store_true")
    blur = parser.add_mutually_exclusive_group()
    blur.add_argument("--blur", action="store_true")
    blur.add_argument("--split-blur", action="store_true")
    parser.add_argument("--out", type=Path, default=ROOT/"target/measurements/shared-webview")
    args = parser.parse_args()
    USER.SetProcessDPIAware()
    with private_desktop() as (desktop, _), TemporaryDirectory(prefix="laztty-webview-") as tmp:
        check = isolated_check(args.binary, Path(tmp).resolve(), args.out)
        # Keep local and Orzma WebView2 profiles distinct under the fixture's
        # private LOCALAPPDATA. They use different custom scheme registrations.
        check.env.pop("WEBVIEW2_USER_DATA_FOLDER", None)
        try:
            if args.managed_server:
                check.report["managed_server"] = True
                start_managed_server(check, desktop, "webview")
            if args.probe:
                proc = DesktopProcess(desktop,args.probe.resolve(),
                    ["--ignored","--exact","surface_host::tests::live_document","--nocapture"],
                    check.root,check.env,check.output / "probe.log")
                try:
                    assert proc.wait(35) == 0, (check.output / "probe.log").read_text(errors="replace")
                    assert "1 passed" in (check.output / "probe.log").read_text(errors="replace")
                finally:
                    proc.terminate()
            elif args.blur or args.split_blur:
                check.finish(lambda: blur_scenario(check, args.view.resolve(), desktop, args.split_blur))
            elif args.socket:
                check.finish(lambda: socket_scenario(check,desktop))
            else:
                check.finish(lambda: scenario(check, args.view.resolve(), desktop))
        finally:
            cleanup_servers(check)
            wait_until(lambda: not any(str(check.root) in " ".join(proc.info["cmdline"] or [])
                       for proc in psutil.process_iter(["cmdline"])), 12, "WebView2 shutdown")


if __name__ == "__main__":
    main()
