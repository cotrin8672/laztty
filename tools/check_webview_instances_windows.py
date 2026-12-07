# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Check simultaneous WebViews, native stacking and owner cleanup on Windows."""

import argparse
import ctypes as ct
import json
import os
import socket
import sys
import time
import traceback
from pathlib import Path
from urllib.request import urlopen
from uuid import uuid4

from check_webview_private_windows import (
    PrivateWindow,
    input_desktop_name,
    thread_dpi,
)
from check_webview_surface_windows import (
    GRID,
    TERMINAL_BG,
    Console,
    Devtools,
    color_bounds,
    connect_control,
    cup,
    mark,
    write_json,
)
from PIL import Image, ImageDraw
from webview_test_artifacts import fingerprint_bundle, verify_loaded_bundle

SCRIPT = Path(__file__).resolve()
EVIDENCE = SCRIPT.parents[1] / "target" / "measurements" / "webview-instances-windows"
COLS, ROWS = 64, 20
RIGHT_GRID = (104, 164, 238)
PALETTE = {
    "alpha": (247, 7, 183),
    "beta": (248, 133, 23),
    "other": (65, 203, 97),
    "passive": (46, 109, 240),
    "right": (174, 115, 246),
}
# row, column, rows, columns in the owning pane
CELLS = {
    "alpha": (3, 2, 5, 18),
    "beta": (3, 10, 5, 18),
    "other": (11, 25, 4, 16),
    "passive": (4, 12, 3, 10),
    "right": (11, 1, 4, 14),
}
PAGE = """<!doctype html>
<meta charset="utf-8"><title>Laztty WebView instances</title>
<style>
html, body { margin: 0; width: 100%; height: 100%; overflow: hidden; }
input { position: absolute; top: 5px; left: 8px; width: 128px; height: 22px; }
</style>
<input id="field" autocomplete="off" aria-label="Test value">
<script>
const palette = PALETTE_JSON;
const field = document.querySelector('input');
window.documentId = crypto.randomUUID();
window.pointerLog = [];
const paint = key => {
  document.body.style.background = 'rgb(' + palette[key].join(',') + ')';
};
paint(INITIAL_KEY);
field.addEventListener('input', () => {
  if (palette[field.value]) paint(field.value);
});
document.addEventListener('pointerdown', event => window.pointerLog.push({
  point: [event.clientX, event.clientY], trusted: event.isTrusted, target: event.target.id
}));
</script>
"""


def prepare(case):
    for subdirectory in ("left", "right", "ui"):
        (case / subdirectory).mkdir(parents=True, exist_ok=True)
    for key, name in (("alpha", "shared"), ("other", "other"), ("passive", "passive"), ("right", "right")):
        html = PAGE.replace("PALETTE_JSON", json.dumps(PALETTE)).replace("INITIAL_KEY", json.dumps(key))
        (case / "ui" / f"{name}.html").write_text(html, encoding="utf-8")
    launch = json.dumps([sys.executable, str(SCRIPT), "--child", str(case)])
    config = f"""import {{ laztty }} from 'laztty'
laztty.opt.default_prog = {launch}
laztty.opt.font = laztty.font('Consolas')
laztty.opt.font_size = 12
laztty.opt.initial_cols = {COLS}
laztty.opt.initial_rows = {ROWS}
laztty.opt.show_status_line = false
laztty.opt.start_maximized = false
laztty.opt.window_background_opacity = 1
laztty.opt.colors = {{ background: '#17283f', foreground: '#efefef' }}
laztty.keymap.set('<F9>', laztty.action.SplitPane({{ direction: 'Right' }}))
"""
    (case / "laztty.ts").write_text(config, encoding="utf-8")


class Client:
    def __init__(self):
        self.wire = connect_control(os.environ["ORZMA_SOCK"])
        self.source = self.wire.makefile("rb")
        self.send({"op": "hello", "token": os.environ["ORZMA_TOKEN"]})

    def send(self, message):
        self.wire.sendall(json.dumps(message).encode("utf-8") + b"\n")

    def reply(self):
        while line := self.source.readline():
            reply = json.loads(line)
            if "ok" in reply:
                return reply
            # The host can push focus and compositor changes before a response.
            assert isinstance(reply.get("op"), str), reply
        raise AssertionError("Control socket closed before returning a reply")

    def close(self):
        self.source.close()
        self.wire.close()


def claim_pane(case):
    for pane in ("left", "right"):
        directory = case / pane
        try:
            (directory / "claimed").touch(exist_ok=False)
        except FileExistsError:
            continue
        return directory
    raise AssertionError("Unexpected third ConPTY child")


def child(case):
    pane = claim_pane(case)
    clients = {}
    try:
        console = Console()
        color = GRID if pane.name == "left" else RIGHT_GRID
        console.send("\x1b[?25l\x1b[2J" + mark(0, 0, color, 4))
        write_json(pane / "ready.json", {"pid": os.getpid(), "pane": pane.name})
        command = pane / "command.json"
        while True:
            deadline = time.monotonic() + 120
            while not command.exists():
                assert time.monotonic() < deadline, "Harness stopped issuing commands"
                time.sleep(0.02)
            operation = json.loads(command.read_text(encoding="utf-8"))
            command.unlink()
            action = operation["action"]
            name = operation.get("client")
            result = None
            if action == "connect":
                assert name not in clients
                clients[name] = Client()
            elif action == "disconnect":
                clients.pop(name).close()
            elif action == "socket":
                clients[name].send(operation["message"])
                if operation.get("reply"):
                    result = clients[name].reply()
            elif action == "apc":
                console.send(operation["output"])
            else:
                raise AssertionError(operation)
            write_json(pane / "reply.json", {"result": result})
    except Exception:
        (pane / "child-error.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise
    finally:
        for client in clients.values():
            client.close()


def targets(port):
    try:
        with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=0.5) as response:
            return {
                page["webSocketDebuggerUrl"]
                for page in json.load(response)
                if page.get("type") == "page" and page.get("url", "").endswith(".html")
            }
    except OSError:
        return set()


class Check:
    def __init__(self, window, case, report, port):
        self.window, self.case, self.report, self.port = window, case, report, port
        self.pages, self.endpoints, self.identities = {}, {}, {}
        self.identities_seen = set()
        self.instances, self.handles, self.initial_text = {}, {}, {}
        self.origins = {"left": 0}
        self.right_edge = window.client_size()[0]
        self.last_frame = None

    def read_pane(self, pane, name):
        failure = self.case / pane / "child-error.txt"
        assert not failure.is_file(), failure.read_text(encoding="utf-8")
        path = self.case / pane / name
        if path.exists():
            return json.loads(path.read_text(encoding="utf-8"))
        return None

    def send(self, pane, action, **params):
        operation = {"pane": pane, "action": action, **params}
        self.report["operations"].append(operation)
        directory = self.case / pane
        write_json(directory / "command.json", operation)
        reply = self.window.until(lambda: self.read_pane(pane, "reply.json"), f"{pane} {action}")
        (directory / "reply.json").unlink()
        operation["result"] = reply["result"]
        return reply["result"]

    def socket(self, pane, client, op, reply=False, **params):
        return self.send(pane, "socket", client=client, message={"op": op, **params}, reply=reply)

    def apc(self, pane, command, cursor=""):
        self.send(pane, "apc", output=cursor + f"\x1b_O{command}\x1b\\")

    def register(self, alias, entry, pane="left", client="main", interactive=True):
        result = self.socket(
            pane, client, "register", reply=True, kind="dir", root=str(self.case / "ui"),
            entry=f"{entry}.html", interactive=interactive,
        )
        assert result["ok"], result
        self.handles[alias] = result["handle"]
        self.instances[alias] = result["instance"]

    def mount(self, alias, *, apc=False, pane="left", client="main"):
        row, col, rows, cols = CELLS[alias]
        instance = self.instances[alias]
        if apc:
            self.apc(pane, f"mount;n={instance},r={rows},c={cols}", cup(row, col))
        else:
            self.socket(pane, client, "mount", instance=instance, row=row, col=col, rows=rows, cols=cols)

    def attach(self, alias):
        def endpoint():
            fresh = targets(self.port).difference(self.endpoints.values())
            assert len(fresh) <= 1, fresh
            return next(iter(fresh), None)

        uri = self.window.until(endpoint, f"new WebView2 target for {alias}", 20)
        self.endpoints[alias] = uri
        self.pages[alias] = Devtools(uri, self.port)
        state = self.window.until(
            lambda: (state := self.state(alias)).get("id") and state, f"ready DOM for {alias}",
        )
        assert state["id"] not in self.identities_seen and state["value"] == "", state
        self.identities_seen.add(state["id"])
        self.identities[alias] = state["id"]
        self.initial_text[alias] = ""

    def state(self, alias):
        expression = """({
          id:window.documentId, value:document.querySelector('input')?.value,
          dpr:devicePixelRatio, active:document.activeElement?.id,
          events:window.pointerLog
        })"""
        result = self.pages[alias].call("Runtime.evaluate", expression=expression, returnByValue=True)
        return result["result"]["value"]

    def dom(self, stage, *aliases):
        states = {alias: self.state(alias) for alias in aliases}
        self.report["dom"][stage] = {
            alias: {"id": state["id"], "value": state["value"]} for alias, state in states.items()
        }
        for alias, state in states.items():
            assert state["id"] == self.identities[alias] and state["value"] == self.initial_text[alias], (
                stage, alias, state,
            )

    def retire(self, stage, *aliases, permanent=False):
        removed = {self.endpoints[alias] for alias in aliases}
        retained = {self.endpoints[alias] for alias in self.pages if alias not in aliases}
        self.window.until(lambda: targets(self.port) == retained, f"only {aliases} disappear from DevTools")
        assert not removed.intersection(targets(self.port))
        self.report["retired"][stage] = {alias: self.identities[alias] for alias in aliases}
        if permanent:
            self.report["destroyed"].extend(aliases)
        for alias in aliases:
            self.endpoints.pop(alias)
            self.pages.pop(alias).wire.close()

    def rect(self, alias, *, clip=False):
        row, col, rows, cols = CELLS[alias]
        pane = "right" if alias == "right" else "left"
        origin = self.origins[pane]
        right = origin + (col + cols) * self.cw
        if clip and pane == "left":
            right = min(right, self.right_edge)
        return origin + col * self.cw, row * self.ch, right, (row + rows) * self.ch

    def frame(self, stage, *layers):
        expected = Image.new("RGB", self.window.client_size(), TERMINAL_BG)
        draw = ImageDraw.Draw(expected)
        for alias in layers:
            x0, y0, x1, y1 = self.rect(alias, clip=True)
            draw.rectangle((x0, y0, x1 - 1, y1 - 1), fill=PALETTE[alias])
        bounds = {alias: color_bounds(expected, color) for alias, color in PALETTE.items()}

        def accepted():
            self.last_frame = frame = self.window.capture()
            actual = {alias: color_bounds(frame, color) for alias, color in PALETTE.items()}
            self.report["frames"][stage] = {
                "client_px": frame.size, "layers": layers, "actual_px": actual,
                "expected_px": bounds, "screenshot": f"{stage}.png",
            }
            if actual == bounds and color_bounds(frame, TERMINAL_BG):
                return frame
            return None

        try:
            shot = self.window.until(accepted, f"{stage} composition", 15)
        except AssertionError:
            if self.last_frame:
                self.last_frame.save(self.case / f"{stage}.png")
            raise
        shot.save(self.case / f"{stage}.png")
        print(stage, self.report["frames"][stage]["actual_px"], flush=True)

    def click(self, stage, point, winner=None, field=False):
        before = {alias: len(self.state(alias)["events"]) for alias in self.pages}
        messages = self.window.click(point)
        case = self.report["clicks"][stage] = {"host_px": point, "host_messages": messages, "winner": winner}

        def visible_events():
            return any(len(self.state(alias)["events"]) > count for alias, count in before.items())

        if winner:
            try:
                self.window.until(visible_events, f"{stage} pointer", 5)
            except AssertionError:
                case["events"] = {alias: self.state(alias)["events"][count:] for alias, count in before.items()}
                raise
        time.sleep(0.15)
        after = {alias: self.state(alias) for alias in self.pages}
        events = {alias: state["events"][before[alias]:] for alias, state in after.items()}
        case["events"] = events
        hits = {alias: entries for alias, entries in events.items() if entries}
        if winner is None:
            assert not hits, (stage, hits)
            return
        assert set(hits) == {winner} and len(hits[winner]) == 1, (stage, hits)
        event = hits[winner][0]
        rect = self.rect(winner)
        dpr = after[winner]["dpr"]
        expected = [(point[0] - rect[0]) / dpr, (point[1] - rect[1]) / dpr]
        case["expected_dom_px"] = expected
        assert event["trusted"] and all(abs(a - b) <= 1 for a, b in zip(event["point"], expected)), (stage, event)
        if field:
            assert event["target"] == "field" and after[winner]["active"] == "field", (stage, event)

    def field_point(self, alias):
        x, y, _, _ = self.rect(alias)
        scale = self.state(alias)["dpr"]
        return x + round(24 * scale), y + round(13 * scale)

    def type_value(self, alias, value):
        self.pages[alias].call("Input.insertText", text=value)
        self.window.until(lambda: self.state(alias)["value"] == value, f"{alias} input value")
        self.initial_text[alias] = value

    def first_pane(self):
        self.report["panes"]["left"] = self.window.until(
            lambda: self.read_pane("left", "ready.json"), "left pane ConPTY child",
        )
        ruler = self.window.until(lambda: color_bounds(self.window.capture(), GRID), "left terminal ruler")
        self.cw, leftover = divmod(ruler[2], 4)
        self.ch = ruler[3]
        assert ruler[:2] == (0, 0) and not leftover and self.cw > 1 and self.ch > 1, ruler
        assert self.window.client_size() == (self.cw * COLS, self.ch * ROWS)
        self.report["cell_px"] = self.cw, self.ch
        self.send("left", "connect", client="main")
        self.register("alpha", "shared")
        self.frame("registered-hidden")
        self.mount("alpha", apc=True)
        self.attach("alpha")
        self.frame("one-instance", "alpha")
        self.window.focus_terminal()
        alpha_point = self.field_point("alpha")
        self.click("alpha-input", alpha_point, "alpha", field=True)
        self.type_value("alpha", "alpha")

        result = self.socket("left", "main", "new_instance", reply=True, handle=self.handles["alpha"])
        assert result["ok"] and result["instance"] != self.instances["alpha"], result
        self.instances["beta"] = result["instance"]
        self.mount("beta")
        self.attach("beta")
        overlap = self.field_point("beta")
        self.click("beta-on-top", overlap, "beta", field=True)
        self.type_value("beta", "beta")
        self.frame("two-instances", "alpha", "beta")
        self.dom("shared-handle-independent", "alpha", "beta")
        self.mount("alpha")
        self.frame("alpha-raised", "beta", "alpha")
        self.click("raised-alpha-wins", overlap, "alpha", field=True)
        self.dom("raise-keeps-both-docs", "alpha", "beta")
        self.apc("left", f"unmount;n={self.instances['alpha']}")
        self.frame("named-unmount", "beta")
        self.retire("named-unmount", "alpha")
        self.dom("named-unmount-keeps-beta", "beta")
        self.click("unmounted-alpha-ignores-click", alpha_point)
        self.click("beta-receives-click-after-alpha-unmount", overlap, "beta", field=True)
        self.mount("alpha", apc=True)
        self.attach("alpha")
        self.dom("named-remount-fresh", "alpha")
        self.click("alpha-after-named-remount", self.field_point("alpha"), "alpha", field=True)
        self.type_value("alpha", "alpha")

        self.register("other", "other")
        self.mount("other")
        self.attach("other")
        self.click("other-handle-input", self.field_point("other"), "other", field=True)
        self.type_value("other", "other")
        self.send("left", "connect", client="guest")
        self.register("passive", "passive", client="guest", interactive=False)
        self.mount("passive", client="guest")
        self.attach("passive")
        self.frame("passive-overlay", "beta", "alpha", "other", "passive")
        x, y, _, _ = self.rect("passive")
        self.click("passive-passes-pointer", (x + self.cw, y + 2 * self.ch), "alpha")
        self.socket("left", "guest", "unmount", instance=self.instances["alpha"])
        denied = self.socket("left", "guest", "new_instance", reply=True, handle=self.handles["alpha"])
        assert denied == {"ok": False, "error": "not_owner"}, denied
        self.frame("foreign-socket-cannot-unmount", "beta", "alpha", "other", "passive")

    def split_window(self):
        # Put keyboard input back on the terminal before issuing the real split hotkey.
        self.window.click((self.cw, self.ch * (ROWS - 1)))
        self.window.focus_terminal()
        self.window.key(0x78)
        self.report["panes"]["right"] = self.window.until(
            lambda: self.read_pane("right", "ready.json"), "right pane ConPTY child after F9",
        )
        assert self.report["panes"]["right"]["pid"] != self.report["panes"]["left"]["pid"]
        ruler = self.window.until(lambda: color_bounds(self.window.capture(), RIGHT_GRID), "right terminal ruler")
        assert ruler[0] > 0 and ruler[1] == 0 and ruler[2] - ruler[0] == 4 * self.cw and ruler[3] == self.ch, ruler
        self.origins["right"] = ruler[0]
        self.right_edge = ruler[0] - self.cw
        self.report["right_origin_px"] = ruler[0]
        self.report["left_clip_right_px"] = self.right_edge

    def split(self):
        self.split_window()
        self.send("right", "connect", client="main")
        self.register("right", "right", pane="right")
        self.mount("right", pane="right", apc=True)
        self.attach("right")
        self.frame("both-panes", "beta", "alpha", "other", "passive", "right")
        self.click("right-receives-click", self.field_point("right"), "right", field=True)
        self.type_value("right", "right")
        self.click("divider-clips-left-pointer", (self.right_edge + 1, self.rect("other")[1] + 12))
        self.dom("split-keeps-inactive-pane-dom", "alpha", "beta", "other", "passive", "right")

    def cleanup(self):
        self.dom("before-unmount-all", "alpha", "beta", "other", "passive", "right")
        self.apc("left", "unmount")
        self.frame("pane-local-apc-unmount-all", "right")
        self.retire("pane-local-apc-unmount-all", "alpha", "beta", "other", "passive")
        self.dom("unmount-all-keeps-right-dom", "right")
        self.click("other-pane-still-interactive", self.field_point("right"), "right", field=True)
        self.mount("beta")
        self.attach("beta")
        self.dom("bulk-remount-beta-fresh", "beta")
        self.click("bulk-remount-beta-input", self.field_point("beta"), "beta", field=True)
        self.type_value("beta", "beta")
        self.mount("alpha")
        self.attach("alpha")
        self.mount("other")
        self.attach("other")
        self.mount("passive", client="guest")
        self.attach("passive")
        self.frame("multiple-remount", "beta", "alpha", "other", "passive", "right")
        self.dom("bulk-remount-keeps-right-and-refreshes-left", "alpha", "beta", "other", "passive", "right")
        self.socket("left", "main", "unregister", handle=self.handles["alpha"])
        self.frame("unregister-shared-handle", "other", "passive", "right")
        self.retire("unregister-shared-handle", "alpha", "beta", permanent=True)
        self.dom("unregister-keeps-other-handles", "other", "passive", "right")
        self.send("left", "disconnect", client="guest")
        self.frame("disconnect-guest", "other", "right")
        self.retire("disconnect-guest", "passive", permanent=True)
        self.dom("disconnect-keeps-other-clients", "other", "right")
        self.click("other-handle-still-interactive", self.field_point("other"), "other", field=True)
        self.socket("left", "main", "unregister", handle=self.handles["other"])
        self.frame("unregister-left", "right")
        self.retire("unregister-left", "other", permanent=True)
        self.dom("unregister-left-keeps-right", "right")
        self.click("right-still-interactive", self.field_point("right"), "right", field=True)
        self.send("right", "disconnect", client="main")
        self.frame("all-removed")
        self.retire("disconnect-right", "right", permanent=True)


def run(case, bundle, report, desktop):
    prepare(case)
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    binary = Path(bundle["laztty.exe"]["path"])
    window = PrivateWindow(binary, case, port, desktop)
    check = Check(window, case, report, port)
    report["private_desktop"] = window.desktop_name
    try:
        check.first_pane()
        report["loaded_modules"] = verify_loaded_bundle(window.process.pid, bundle)
        check.split()
        check.cleanup()
    except Exception:
        if check.last_frame:
            check.last_frame.save(case / "last-frame.png")
        raise
    finally:
        for page in check.pages.values():
            page.wire.close()
        report["terminal_exit"] = window.close()
    assert report["terminal_exit"] == 0, report["terminal_exit"]


def main():
    if not __debug__:
        raise SystemExit("Run the WebView GUI check without PYTHONOPTIMIZE or -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path, nargs="?")
    parser.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.child:
        child(args.child)
        return
    if not args.bin_dir:
        parser.error("specify the production Windows binary directory")

    bundle = fingerprint_bundle(args.bin_dir.resolve(strict=True))
    case = EVIDENCE / f"run-{uuid4().hex}"
    assert thread_dpi(ct.c_void_p(-4)), ct.WinError(ct.get_last_error())
    desktop = input_desktop_name()
    report = {
        "passed": False, "binaries": bundle, "input_desktop_before": desktop,
        "windows_build": sys.getwindowsversion().build,
        "frames": {}, "clicks": {}, "dom": {}, "panes": {}, "retired": {}, "destroyed": [], "operations": [],
        "palette": PALETTE,
    }
    try:
        run(case, bundle, report, desktop)
        report["passed"] = True
    except Exception:
        report["error"] = traceback.format_exc()
        raise
    finally:
        report["input_desktop_after"] = input_desktop_name()
        report["passed"] = report["passed"] and report["input_desktop_after"] == desktop
        path = case / "result.json"
        path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(path, flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
