# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Exercise the published orzma Rust and JavaScript SDKs inside Windows laztty."""

from argparse import ArgumentParser
from contextlib import contextmanager, suppress
from ctypes import byref, c_ubyte
from ctypes import wintypes as wt
from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import shutil
import socket
import subprocess
import sys
from threading import Event, Thread
from time import sleep
from urllib.request import urlopen
from uuid import uuid4

from check_webview_private_windows import (
    PrivateWindow,
    api,
    attach_thread,
    client_to_screen,
    current_thread,
    input_desktop_name,
    map_key,
    owner,
    packed,
    peek,
    post,
    thread_dpi,
    u,
)
from check_webview_surface_windows import Devtools, color_bounds, write_json
from webview_test_artifacts import fingerprint_bundle, verify_loaded_bundle

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests" / "fixtures" / "orzma-sdk"
LOCAL = (25, 123, 90)
INLINE = (32, 117, 144)
FIRST = (2, 2, 8, 28)
MOVED = (3, 5, 9, 30)
ADDITIONAL = (2, 36, 8, 28)
INDEPENDENT = (14, 2, 8, 28)
BYTES = [0, 1, 254, 255]
BINARY = {"__u8": "AAH+/w=="}
JSON = {"text": "日本語", "values": [0, False, None, {"nested": [1, 2]}]}
PRELOAD = [
    "globalThis.sdkPreload = [typeof window.orzma === 'object', 'first'];",
    "globalThis.sdkPreload.push('second');",
]
COMPATIBILITY_CASES = ("same-document", "directory-assets", "document-ready", "clipboard-keys", "hidden-tab")
SVG = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="48" height="16">'
    '<rect width="48" height="16" fill="#f28b35"/></svg>'
)


def page(title, markup=""):
    return f"""<!doctype html>
<html lang="en">
<meta charset="utf-8">
<title>{title}</title>
<style>html {{ background: rgb{LOCAL}; }} input {{ color: #fff; background: #17283f; }}</style>
<input aria-label="Instance value">
{markup}
<script type="module" src="./page.js"></script>
"""


def prepare(case, binary):
    ui = case / "ui"
    http = case / "http"
    ui.mkdir(parents=True)
    http.mkdir()
    vendor = FIXTURE / "node_modules" / "@orzma" / "web"
    sdk = vendor / "dist" / "index.js"
    assert json.loads((vendor / "package.json").read_text(encoding="utf-8"))["version"] == "0.6.1"
    for directory in (ui, http):
        shutil.copyfile(sdk, directory / "orzma-web.js")
        for name in ("page.js", "keyboard-frame.html", "keyboard-input.html"):
            shutil.copyfile(FIXTURE / name, directory / name)
        (directory / "payload.bin").write_bytes(bytes(BYTES))
        write_json(directory / "payload.json", JSON)
        (directory / "image.svg").write_text(SVG, encoding="utf-8")
        (directory / "keyboard.html").write_text(page("keyboard-frames"), encoding="utf-8")
    (ui / "form.html").write_text(page("local-dir"), encoding="utf-8")
    (ui / "hidden.html").write_text(page("hidden-tab", """
<script type="module">
import { orzma } from './orzma-web.js';
orzma.emit('from-page', {document: performance.timeOrigin, viewport: [innerWidth, innerHeight, devicePixelRatio]});
</script>
"""), encoding="utf-8")
    (ui / "other.html").write_text(page("independent"), encoding="utf-8")
    (ui / "frame.html").write_text("<!doctype html><title>Fixture frame</title>", encoding="utf-8")
    (http / "one.html").write_text(page("loopback-one"), encoding="utf-8")
    (http / "two.html").write_text(page("loopback-two"), encoding="utf-8")
    (http / "stalled.html").write_text(
        page("stalled-resource", '<img id="stalled" src="/stalled.svg" alt="">'), encoding="utf-8"
    )
    (http / "stalled.svg").write_text(SVG, encoding="utf-8")
    command = json.dumps([
        sys.executable, str(Path(__file__).resolve()), "--child", str(binary), "--child-case", str(case)
    ])
    config = f"""import {{ laztty }} from 'laztty'
laztty.opt.default_prog = {command}
laztty.opt.font = laztty.font('Consolas')
laztty.opt.font_size = 12
laztty.opt.initial_cols = 74
laztty.opt.initial_rows = 26
laztty.opt.show_status_line = false
laztty.opt.start_maximized = false
laztty.opt.window_background_opacity = 1
laztty.opt.colors = {{ background: '#17283f', foreground: '#efefef' }}
laztty.opt.leader = {{ key: 'F8', mods: 'NONE', timeout_milliseconds: 1000 }}
laztty.keymap.set('<F4>', laztty.action.ActivateTabRelative(-1))
laztty.keymap.set('<F5>', laztty.action.SpawnTab())
laztty.keymap.set('<F6>', laztty.action.SplitPane({{ direction: 'Right' }}))
laztty.keymap.set('<F7>', laztty.action.SendString('!'))
laztty.keymap.set('<leader>u', laztty.action.ReleaseWebViewFocus())
laztty.keymap.set('g', laztty.action.SendString('%'))
laztty.keymap.set('<F10>', laztty.action.ActivateKeyTable({{ name: 'fixture', one_shot: true }}))
laztty.keymap.set('z', laztty.action.SendString('@'), {{ table: 'fixture' }})
laztty.keymap.set('<C-c>', laztty.action.CopyOrInterrupt())
laztty.keymap.set('<C-v>', laztty.action.PasteFrom('Clipboard'))
laztty.keymap.set('<leader><C-c>', laztty.action.SendString('!'))
laztty.keymap.set('<C-v>', laztty.action.SendString('@'), {{ table: 'fixture' }})
"""
    (case / "laztty.ts").write_text(config, encoding="utf-8")


class HttpHandler(SimpleHTTPRequestHandler):
    def __init__(self, *args, pending_image, **kwargs):
        self.pending_image = pending_image
        super().__init__(*args, **kwargs)

    def log_message(self, format, *args):
        pass

    def do_GET(self):
        if self.path == "/iframe-no-content":
            self.send_response(204)
            self.end_headers()
            write_json(Path(self.directory).parent / "iframe-no-content.json", {"status": 204})
            return
        if self.path == "/stalled.svg" and self.pending_image is not None:
            requested, released = self.pending_image
            requested.set()
            if not released.wait(30):
                self.send_error(504)
                return
            with suppress(ConnectionError):
                super().do_GET()
            return
        super().do_GET()


@contextmanager
def serve(directory, *, pending_image=None):
    handler = partial(HttpHandler, directory=directory, pending_image=pending_image)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as http:
        thread = Thread(target=http.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{http.server_port}"
        finally:
            if pending_image is not None:
                pending_image[1].set()
            http.shutdown()
            thread.join()


class Check:
    def __init__(self, window, case, port, report, named_forward_key=False):
        self.window = window
        self.case = case
        self.port = port
        self.report = report
        self.clients = {}
        self.forward_key = ("f9", 0x78, "F9", 9) if named_forward_key else ("x", ord("X"), "x", "x")

    def read(self, name):
        error = self.case / "child-error.txt"
        assert not error.exists(), error.read_text(encoding="utf-8")
        path = self.case / name
        return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None

    def send(self, action, *, rejected=None, **params):
        reply = self.case / "reply.json"
        assert not reply.exists()
        write_json(self.case / "command.json", {"action": action, **params})
        response = self.window.until(lambda: self.read(reply.name), action)
        reply.unlink()
        assert response["action"] == action, response
        if rejected:
            assert not response["ok"] and rejected in response["error"], response
            self.report.setdefault("registration_errors", []).append(response["error"])
            return
        assert response["ok"], response
        return response["data"]

    def mount(self, instance, rect):
        row, col, rows, cols = rect
        return self.send("mount", instance=instance, row=row, col=col, rows=rows, cols=cols)

    def targets(self):
        try:
            with urlopen(f"http://127.0.0.1:{self.port}/json/list", timeout=0.5) as response:
                pages = json.load(response)
        except OSError:
            return {}
        return {target["id"]: target for target in pages if target.get("type") == "page"}

    def page(self, suffix=None, excluded=()):
        def matching():
            return next(
                (
                    target
                    for key, target in self.targets().items()
                    if key not in excluded and (not suffix or target["url"].endswith(suffix))
                ),
                None,
            )

        target = self.window.until(matching, suffix or "new WebView target")
        identifier = target["id"]
        if identifier not in self.clients:
            self.clients[identifier] = Devtools(target["webSocketDebuggerUrl"], self.port)
        return identifier

    def evaluate(self, page_id, expression, *, await_promise=False):
        result = self.clients[page_id].call(
            "Runtime.evaluate",
            expression=expression,
            awaitPromise=await_promise,
            returnByValue=True,
        )
        assert "exceptionDetails" not in result, result
        return result["result"].get("value")

    def state(self, page_id, *, title=None):
        def ready():
            state = self.evaluate(page_id, "window.sdkFixture?.state()")
            return state if state and (not title or state["title"] == title) else None

        return self.window.until(ready, title or "SDK page state")

    def wait_composited(self, instance):
        return self.window.until(
            lambda: (state if (state := self.send("status")[instance])["compositing"] else None),
            f"{instance} compositing callback",
        )

    def visible(self, color=LOCAL):
        return color_bounds(self.window.capture(), color)

    def detached(self, page_id):
        self.window.until(lambda: page_id not in self.targets(), "instance deallocation")
        self.clients.pop(page_id).wire.close()

    def unmount(self, instance, page_id, *, destroy):
        if destroy:
            self.send("unmount", instance=instance)
            self.detached(page_id)
            return
        marker = (191, 103, 57)
        self.evaluate(page_id, f"document.documentElement.style.backgroundColor = 'rgb{marker}'")
        self.window.until(lambda: self.visible(marker), "instance before unmount")
        self.send("unmount", instance=instance)
        self.window.until(lambda: self.visible(marker) is None, "instance removed from the grid")

    def snapshot(self, name):
        self.window.capture().save(self.case / f"{name}.png")

    def directory(self, preload=False):
        options = {"preload": PRELOAD, "forward_keys": [self.forward_key[0]]} if preload else {}
        self.report["first"] = self.send("register", name="first", entry="form.html", **options)
        self.mount("first", FIRST)
        first = self.page("/form.html")
        self.wait_composited("first")
        original = self.state(first, title="local-dir")
        self.evaluate(first, "document.querySelector('input').value = '日本語'")
        original_rect = self.window.until(self.visible, "dir placement")
        self.mount("first", MOVED)

        def moved():
            rect = self.visible()
            if rect and rect[0] > original_rect[0] and rect[1] > original_rect[1]:
                return rect

        moved_rect = self.window.until(moved, "dir remount")
        current = self.state(first)
        assert current["document"] == original["document"] and current["text"] == "日本語", current
        self.report["dir"] = {"before": original_rect, "after": moved_rect, "state": current}
        self.snapshot("dir-remount")
        return first

    def multiple(self, first, *, fresh_dom):
        extra_ids = self.send("new_instance", handle="first", name="extra")
        other_ids = self.send("register", name="other", entry="other.html")
        first_ids = self.report["first"]
        assert first_ids["handle"] == extra_ids["handle"] != other_ids["handle"]
        assert len({value["instance"] for value in (first_ids, extra_ids, other_ids)}) == 3
        self.mount("extra", ADDITIONAL)
        extra = self.page("/form.html", excluded=(first,))
        self.wait_composited("extra")
        self.mount("other", INDEPENDENT)
        other = self.page("/other.html")
        self.wait_composited("other")
        first_state, extra_state, other_state = [self.state(current) for current in (first, extra, other)]
        assert first_state["text"] == "日本語" and extra_state["text"] == other_state["text"] == ""
        assert first_state["document"] != extra_state["document"]
        self.evaluate(first, "document.documentElement.style.backgroundColor = 'rgb(182, 61, 87)'")
        color = (182, 61, 87)
        rect = self.window.until(lambda: self.visible(color), "first view's native rectangle")
        witness = self.send("try_foreign_mount", id=first_ids["instance"])
        assert witness["witness"] not in (first_ids["handle"], other_ids["handle"])
        self.evaluate(first, "document.documentElement.style.backgroundColor = 'rgb(240, 106, 24)'")
        assert self.window.until(
            lambda: self.visible((240, 106, 24)), "first view after foreign mount"
        ) == rect
        self.unmount("first", first, destroy=fresh_dom)
        assert self.state(extra) == extra_state and self.state(other) == other_state
        self.mount("first", MOVED)
        first = self.page("/form.html", excluded=(extra,))
        self.wait_composited("first")
        remounted = self.state(first)
        if fresh_dom:
            assert remounted["document"] != first_state["document"] and remounted["text"] == ""
        self.report["instances"] = {
            "additional": extra_ids,
            "independent": other_ids,
            "remounted": remounted,
            "fresh_dom": remounted["document"] != first_state["document"],
        }
        self.snapshot("multiple-instances")
        return first, extra, other

    def bridge(self, first, extra, other):
        frame = self.evaluate(first, "window.sdkFixture.frameScope()", await_promise=True)
        assert frame == {"bridge": False, "preload": None, "title": "Fixture frame"}, frame
        self.evaluate(
            first, f"void(window.fixtureReply = window.sdkFixture.rpc('echo', {json.dumps(JSON)}))"
        )
        self.evaluate(extra, "void(window.fixtureReply = window.sdkFixture.rpcBytes())")
        rpc_json = self.evaluate(first, "window.fixtureReply", await_promise=True)
        assert rpc_json == {"ok": True, "value": JSON}
        rpc_bytes = self.evaluate(extra, "window.fixtureReply", await_promise=True)
        assert rpc_bytes == {"ok": True, "value": {"bytes": BYTES}}
        rejected = self.evaluate(first, "window.sdkFixture.rpc('reject', null)", await_promise=True)
        assert rejected == {"ok": False, "error": "fixture rejected the request"}
        unknown = self.evaluate(first, "window.sdkFixture.rpc('unknown', null)", await_promise=True)
        assert unknown == {"ok": False, "error": "unknown_method"}, unknown
        inbound = []

        def received(count):
            inbound.extend(self.send("read_events", handle="first"))
            return len(inbound) >= count

        self.evaluate(first, f"window.sdkFixture.emit({json.dumps(JSON)})")
        self.window.until(lambda: received(1), "inbound JSON")
        self.evaluate(extra, "window.sdkFixture.emitBytes()")
        self.window.until(lambda: received(2), "inbound Uint8Array")
        assert inbound == [JSON, BINARY], inbound
        self.send("emit", handle="first", event="from-app", payload=JSON)
        self.send("emit", handle="first", event="from-app", payload=BINARY)
        for identifier in (first, extra):
            self.window.until(
                lambda: self.state(identifier)["events"] == [JSON, {"bytes": BYTES}],
                "host event delivered to each instance",
            )
        assert self.state(other)["events"] == []
        self.evaluate(extra, "window.sdkFixture.unsubscribe()")
        self.send("emit", handle="first", event="from-app", payload={"followup": True})
        self.window.until(lambda: len(self.state(first)["events"]) == 3, "follow-up event")
        assert self.state(extra)["events"] == [JSON, {"bytes": BYTES}]
        self.report["bridge"] = {
            "json": rpc_json, "bytes": rpc_bytes, "rejected": rejected, "inbound": inbound, "frame": frame
        }

    def types(self, origin, bridge):
        self.send("register", name="bad-entry", entry="../form.html", rejected="unsafe_entry")
        self.send("register", name="bad-url", url="file:///unused.html", rejected="unsupported_scheme")
        old = self.targets()
        inline = (
            '<!doctype html><title>inline</title><p id="inline">inline content</p>'
            f"<style>html {{ background: rgb{INLINE}; }}</style>"
        )
        self.send("register", name="inline", html=inline, preload=PRELOAD)
        self.mount("inline", INDEPENDENT)
        inline_id = self.page(excluded=old)
        assert self.window.until(
            lambda: self.evaluate(inline_id, "document.querySelector('#inline')?.textContent"),
            "inline HTML",
        ) == "inline content"
        preload = self.evaluate(inline_id, "window.sdkPreload")
        assert preload[1:] == ["first", "second"] and (not bridge or preload[0]), preload
        self.unmount("inline", inline_id, destroy=bridge)

        self.send("register", name="plain", url=origin + "/one.html", preload=PRELOAD)
        self.mount("plain", INDEPENDENT)
        plain = self.page("/one.html")
        state = self.state(plain, title="loopback-one")
        assert not state["bridge"] and state["preload"] == [False, "first", "second"], state
        self.send("navigate", instance="plain", navigation={"to": origin + "/two.html"})
        two = self.state(plain, title="loopback-two")
        assert two["document"] != state["document"] and not two["bridge"]
        self.send("navigate", instance="plain", navigation="back")
        self.state(plain, title="loopback-one")
        self.send("navigate", instance="plain", navigation="forward")
        before_reload = self.state(plain, title="loopback-two")
        self.send("navigate", instance="plain", navigation="reload")
        self.window.until(
            lambda: self.state(plain)["document"] != before_reload["document"], "URL reload"
        )
        self.unmount("plain", plain, destroy=bridge)
        self.report["types"] = {"inline": True, "url_navigation": True}
        if not bridge:
            return
        self.send("register", name="remote", url=origin + "/one.html", bridge=True, preload=PRELOAD)
        self.mount("remote", INDEPENDENT)
        remote = self.page("/one.html")
        self.wait_composited("remote")
        state = self.state(remote, title="loopback-one")
        assert state["bridge"] and state["preload"] == [True, "first", "second"], state
        assert self.evaluate(
            remote, f"window.sdkFixture.rpc('echo', {json.dumps(JSON)})", await_promise=True
        ) == {"ok": True, "value": JSON}
        self.send("navigate", instance="remote", navigation={"to": origin + "/two.html"})
        self.state(remote, title="loopback-two")
        urls = []

        def url_reported():
            urls.extend(self.send("read_urls", handle="remote"))
            return origin + "/two.html" in urls

        self.window.until(url_reported, "upstream urlChanged call")
        self.report["types"]["url_bridge"] = state
        self.report["types"]["url_changes"] = urls
        self.unmount("remote", remote, destroy=True)

    def same_document(self, origin):
        url = origin + "/one.html"
        fragment = url + "#audit"
        self.send("register", name="address", url=url, bridge=True)
        self.mount("address", FIRST)
        view = self.page("/one.html")
        self.wait_composited("address")
        document = self.state(view, title="loopback-one")["document"]
        result = self.report["same_document"] = {"document": document, "addresses": [], "events": []}

        expected = []
        for action, address, step in (
            (None, url, "initial"),
            ({"to": fragment}, fragment, "to-fragment"),
            ("back", url, "back"),
            ("forward", fragment, "forward"),
        ):
            if action is not None:
                self.send("navigate", instance="address", navigation=action)
            self.window.until(lambda: self.evaluate(view, "location.href") == address, step)
            addresses = []

            def reported():
                addresses.extend(self.send("read_urls", handle="address"))
                return address in addresses

            self.window.until(reported, f"{step} urlChanged")
            assert self.state(view)["document"] == document
            result["addresses"].append(address)
            self.send("emit", handle="address", event="from-app", payload=step)
            expected.append(step)
            self.window.until(lambda: self.state(view)["events"] == expected, f"{step} same-document emit")
            result["events"].append(step)
        self.unmount("address", view, destroy=True)

    def directory_assets(self):
        entry = self.case / "ui" / "future.html"
        preload = [
            "const fixtureValue = 40; let fixtureOrder = ['first'];",
            "fixtureOrder.push(typeof window.orzma === 'object', fixtureValue + 2);"
            "globalThis.sdkPreload = fixtureOrder;",
        ]
        assert not entry.exists()
        self.send("register", name="future", entry=entry.name, preload=preload)
        entry.write_text(page("future-entry", """
<script>globalThis.preloadAtParse = window.sdkPreload ?? null;</script>
<img id="asset" src="./image.svg" alt="Fixture SVG">
"""), encoding="utf-8")
        self.mount("future", FIRST)
        view = self.page("/future.html")
        self.wait_composited("future")
        state = self.state(view, title="future-entry")
        preload_at_parse = self.evaluate(view, "globalThis.preloadAtParse")
        result = self.report["directory_assets"] = {"preload_at_parse": preload_at_parse}
        assert preload_at_parse == state["preload"] == ["first", True, 42], result
        width = self.window.until(
            lambda: self.evaluate(view, "document.querySelector('#asset').naturalWidth"), "SVG decode"
        )
        assert width == 48
        result["image"] = self.window.until(lambda: self.visible((242, 139, 53)), "SVG pixels")
        responses = self.evaluate(view, """
Promise.all(['GET', 'HEAD'].map(async (method) => {
  const response = await fetch('./image.svg', {method});
  return {
    status: response.status,
    mime: response.headers.get('Content-Type'),
    length: Number(response.headers.get('Content-Length')),
    body: await response.text(),
  };
}))
""", await_promise=True)
        result["responses"] = responses
        size = len(SVG.encode("utf-8"))
        assert responses == [
            {"status": 200, "mime": "image/svg+xml", "length": size, "body": SVG},
            {"status": 200, "mime": "image/svg+xml", "length": size, "body": ""},
        ], responses
        self.snapshot("directory-assets")
        self.unmount("future", view, destroy=True)

        self.send("register", name="svg", entry="image.svg")
        self.mount("svg", FIRST)
        view = self.page("/image.svg")
        self.wait_composited("svg")
        assert self.evaluate(view, "document.documentElement.localName") == "svg"
        result["svg_entry"] = self.window.until(lambda: self.visible((242, 139, 53)), "SVG entry pixels")
        self.unmount("svg", view, destroy=True)

    def click_input(self, view):
        left, top, right, bottom = self.window.until(self.visible, "native input placement")
        x, y, scale = self.evaluate(view, """
(() => {
  const box = document.querySelector('input').getBoundingClientRect();
  return [box.x + box.width / 2, box.y + box.height / 2, devicePixelRatio];
})()
""")
        point = (left + round(x * scale), top + round(y * scale))
        assert left <= point[0] < right and top <= point[1] < bottom
        self.window.click(point)
        return point

    def raw_wheel(self, point, delta, *, horizontal=False):
        screen = wt.POINT(*point)
        assert client_to_screen(self.window.hwnd, byref(screen))
        self.window.message(0x0200, 0, packed(point[0] - 1, point[1]))
        self.window.message(0x0200, 0, packed(*point))
        self.window.message(
            0x020E if horizontal else 0x020A, (delta & 0xFFFF) << 16, packed(screen.x, screen.y)
        )

    def document_ready(self, origin, pending_image):
        requested, released = pending_image
        registered = self.send("register", name="stalled", url=origin + "/stalled.html", bridge=True)
        instance = registered["instance"]
        self.mount("stalled", FIRST)
        view = self.page("/stalled.html")
        assert requested.wait(8), "WebView2 never requested the gated image"
        loaded = self.state(view, title="stalled-resource")
        result = self.report["document_ready"] = {
            "document": loaded["document"],
            "ready_state_before_release": self.evaluate(view, "document.readyState"),
            "pending_image_before_release": not self.evaluate(view, "document.querySelector('#stalled').complete"),
        }
        assert loaded["bridge"] and result["ready_state_before_release"] == "interactive"
        assert result["pending_image_before_release"]
        self.wait_composited("stalled")
        self.send("emit", handle="stalled", event="from-app", payload="before-load")
        self.window.until(lambda: self.state(view)["events"] == ["before-load"], "bridge event before page load")

        gained = {"instance": instance, "focused": True}
        lost = {"instance": instance, "focused": False}
        self.send("focus", instance="stalled")
        assert self.focus_changed(instance, True, handle="stalled") == [gained]
        self.send("focus", instance="stalled")
        self.click_input(view)
        with self.holding_web_key(ord("A")):
            typed = self.window.until(
                lambda: (state if (state := self.state(view))["text"] == "a" else None), "input before page load"
            )
        assert typed["keys"] == ["a"] and typed["trusted"] == [True]
        assert self.send("read_keys") == []
        result["before_load"] = typed
        self.snapshot("document-ready")

        left, top, right, bottom = self.window.until(self.visible, "wheel area")
        wheel_point = ((left + right) // 2, (top + bottom) // 2)
        self.evaluate(view, """
document.body.style.minWidth = '1200px';
document.body.style.minHeight = '1200px';
window.fixtureWheels = [];
document.addEventListener('wheel', (event) => {
  window.fixtureWheels.push({x: event.deltaX, y: event.deltaY, trusted: event.isTrusted});
  event.preventDefault();
}, {passive: false});
new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
""", await_promise=True)
        self.raw_wheel(wheel_point, -60)
        self.window.until(lambda: self.evaluate(view, "window.fixtureWheels.length") == 1, "vertical half-notch")
        self.raw_wheel(wheel_point, 60, horizontal=True)
        self.window.until(lambda: self.evaluate(view, "window.fixtureWheels.length") == 2, "horizontal half-notch")
        wheels = self.evaluate(view, "window.fixtureWheels")
        vertical, horizontal = wheels
        assert vertical["x"] == 0 and vertical["y"] > 0 and vertical["trusted"], wheels
        assert horizontal["x"] > 0 and horizontal["y"] == 0 and horizontal["trusted"], wheels
        self.send("blur")
        assert self.focus_changed(instance, False, handle="stalled") == [lost]
        self.send("blur")
        self.raw_wheel(wheel_point, -120)
        terminal_wheel = []

        def terminal_scrolled():
            terminal_wheel.extend(self.send("read_keys"))
            return len(terminal_wheel) >= 3

        self.window.until(terminal_scrolled, "terminal receives wheel after blur")
        assert [entry["key"] for entry in terminal_wheel] == ["Down"] * 3, terminal_wheel
        result["terminal_wheel_after_blur"] = terminal_wheel
        assert not self.evaluate(view, "document.querySelector('#stalled').complete")
        assert not released.is_set()
        released.set()
        self.window.until(lambda: self.evaluate(view, "document.readyState") == "complete", "image response")
        result["image_width"] = self.evaluate(view, "document.querySelector('#stalled').naturalWidth")
        assert result["image_width"] == 48
        assert self.state(view)["document"] == loaded["document"]
        assert self.evaluate(view, "window.fixtureWheels") == wheels
        assert self.send("read_focus", handle="stalled") == []
        result["wheels"] = wheels
        result["focus"] = [gained, lost]
        self.unmount("stalled", view, destroy=True)

    def post_terminal(self, *messages):
        def enqueue():
            for code, wp, lp in messages:
                assert post(self.window.hwnd, code, wp, lp)

        self.window.on_private_desktop(enqueue)

    def post_terminal_key(self, vk):
        scan = map_key(vk, 0) << 16
        assert scan
        self.post_terminal((0x0100, vk, scan | 1), (0x0101, vk, scan | 0xC0000001))

    def type_in_sibling(self, char):
        output = "sibling-input.json"
        (self.case / output).unlink(missing_ok=True)
        self.post_terminal((0x0102, ord(char), 1), (0x0102, 0x0D, 1))
        sibling = self.window.until(lambda: self.read(output), "terminal input in the sibling")
        assert sibling == {"text": char}, sibling
        return sibling

    def hidden_tab(self):
        registered = self.send("register", name="hidden", entry="hidden.html")
        assert self.send("status")["hidden"]["compositing"] is None
        self.window.focus_terminal()
        self.post_terminal_key(0x74)  # F5 opens a new tab.
        self.window.until(lambda: self.read("sibling.json"), "second tab shell")
        self.type_in_sibling("s")
        self.mount("hidden", FIRST)
        self.send("focus", instance="hidden")
        result = self.report["hidden_tab"] = {"second_tab_input": self.type_in_sibling("t"), "focus": []}
        assert self.send("read_focus", handle="hidden") == []
        result["while_hidden"] = self.wait_composited("hidden")
        assert result["while_hidden"]["instance"] == registered["instance"]
        startup = self.window.until(lambda: self.send("read_events", handle="hidden"), "startup emit while hidden")
        assert len(startup) == 1 and isinstance(startup[0]["document"], (int, float)), startup
        assert len(startup[0]["viewport"]) == 3 and all(value > 0 for value in startup[0]["viewport"]), startup
        result["startup_while_hidden"] = startup[0]
        assert self.visible() is None
        result["devtools_pages_while_hidden"] = len(self.targets())
        self.snapshot("hidden-tab")

        self.post_terminal_key(0x73)  # F4 activates the previous tab.
        view = self.page("/hidden.html")
        state = self.state(view, title="hidden-tab")
        assert state["text"] == "" and state["document"] == startup[0]["document"]
        result["viewport_after_activation"] = self.evaluate(view, "[innerWidth, innerHeight, devicePixelRatio]")
        assert result["viewport_after_activation"] == startup[0]["viewport"], result
        self.click_input(view)
        with self.holding_web_key(ord("A")):
            result["after_activation"] = self.window.until(
                lambda: (state if (state := self.state(view))["text"] == "a" else None), "native input after tab switch"
            )
        self.snapshot("displayed-tab")
        assert self.send("read_events", handle="hidden") == []
        self.unmount("hidden", view, destroy=True)

    def clipboard_keys(self):
        self.send("register", name="clipboard", entry="form.html")
        self.mount("clipboard", FIRST)
        view = self.page("/form.html")
        self.wait_composited("clipboard")
        self.state(view, title="local-dir")
        self.evaluate(view, """
window.fixtureClipboardKeys = [];
window.addEventListener('keydown', (event) => {
  if (event.ctrlKey && ['c', 'v'].includes(event.key)) {
    window.fixtureClipboardKeys.push({key: event.key, trusted: event.isTrusted});
    event.preventDefault();
  }
});
""")
        self.click_input(view)
        result = self.report["clipboard_keys"] = {"page": [], "terminal": {}}
        for count, key in enumerate("cv", 1):
            def page_events():
                events = self.evaluate(view, "window.fixtureClipboardKeys")
                return events if len(events) == count else None

            result["page"] = self.ctrl_web_key(ord(key.upper()), page_events, f"page Ctrl+{key.upper()}")
        assert result["page"] == [{"key": "c", "trusted": True}, {"key": "v", "trusted": True}]
        assert self.send("read_keys") == []

        for prefix, key, marker, name in ((0x77, "C", "!", "leader"), (0x79, "V", "@", "keytable")):
            self.web_key(prefix)
            keys = []

            def terminal_marker():
                keys.extend(self.send("read_keys"))
                return keys if any(entry["key"] == f"Char({marker!r})" for entry in keys) else None

            delivered = self.ctrl_web_key(ord(key), terminal_marker, f"{name} Ctrl+{key}")
            assert [entry["key"] for entry in delivered] == [f"Char({marker!r})"]
            result["terminal"][name] = marker
        assert self.evaluate(view, "window.fixtureClipboardKeys") == result["page"]
        self.unmount("clipboard", view, destroy=True)

    def focus_changed(self, identifier, focused, *, handle="first"):
        seen = []

        def matching():
            seen.extend(self.send("read_focus", handle=handle))
            return {"instance": identifier, "focused": focused} in seen

        self.window.until(matching, "focus_changed notification")
        return seen

    def focused_web_child(self):
        is_child = api(u, "IsChild", wt.BOOL, wt.HWND, wt.HWND)

        def focused_child():
            focused = self.window.focus()
            return focused if focused and is_child(self.window.hwnd, focused) else None

        return self.window.until(focused_child, "native WebView keyboard focus")

    def ctrl_web_key(self, vk, observed, description):
        target = self.focused_web_child()
        get_state = api(u, "GetKeyboardState", wt.BOOL, wt.LPBYTE)
        set_state = api(u, "SetKeyboardState", wt.BOOL, wt.LPBYTE)
        scan = map_key(vk, 0) << 16
        assert scan

        def press():
            msg = wt.MSG()
            peek(byref(msg), None, 0, 0, 0)
            caller = current_thread()
            target_thread = owner(target, None)
            assert target_thread and attach_thread(caller, target_thread, True)
            try:
                original = (c_ubyte * 256)()
                assert get_state(original)
                modified = (c_ubyte * 256)(*original)
                modified[0x11] |= 0x80  # VK_CONTROL
                modified[0xA2] |= 0x80  # VK_LCONTROL
                try:
                    assert set_state(modified)
                    assert post(target, 0x0100, vk, scan | 1)
                    try:
                        return self.window.until(observed, description, timeout=2)
                    finally:
                        post(target, 0x0101, vk, scan | 0xC0000001)
                finally:
                    assert set_state(original)
            finally:
                attach_thread(caller, target_thread, False)

        return self.window.on_private_desktop(press)

    @contextmanager
    def holding_web_key(self, vk):
        target = self.focused_web_child()
        is_child = api(u, "IsChild", wt.BOOL, wt.HWND, wt.HWND)
        scan = map_key(vk, 0) << 16
        assert scan

        def send(what, lparam):
            def post_key():
                assert is_child(self.window.hwnd, target)
                assert post(target, what, vk, lparam)

            self.window.on_private_desktop(post_key)

        send(0x0100, scan | 1)
        try:
            yield
        finally:
            send(0x0101, scan | 0xC0000001)

    def web_key(self, vk):
        with self.holding_web_key(vk):
            pass

    def terminal_key(self, expected):
        keys = []
        code = f"F({expected})" if isinstance(expected, int) else f"Char({expected!r})"

        def received():
            keys.extend(self.send("read_keys"))
            return any(key["key"] == code for key in keys)

        self.window.until(received, f"key {expected!r} reaching the SDK app")
        return keys

    def controls(self, first, extra):
        _, vk, page_key, pty_key = self.forward_key
        self.window.focus_terminal()
        self.send("focus", instance="extra")
        extra_id = self.report["instances"]["additional"]["instance"]
        got_focus = self.focus_changed(extra_id, True)
        self.web_key(vk)
        keys = self.terminal_key(pty_key)
        assert page_key not in self.state(extra)["keys"]
        self.send("forward_keys", handle="first", keys=[])
        self.send("focus", instance="first")
        self.focus_changed(self.report["first"]["instance"], True)
        self.send("focus", instance="extra")
        self.focus_changed(extra_id, True)
        self.web_key(vk)
        self.window.until(lambda: self.state(extra)["keys"] == [page_key], "key reaching the page")
        assert self.state(extra)["trusted"] == [True]
        assert self.send("read_keys") == []
        assert page_key not in self.state(first)["keys"]
        self.send("blur")
        lost_focus = self.focus_changed(extra_id, False)
        self.report["focus"] = {"gained": got_focus, "forwarded": keys, "lost": lost_focus}

        first_keys = self.state(first)["keys"]
        extra_keys = self.state(extra)["keys"]
        self.send("focus_pair", first="first", second="extra")
        transitions = self.focus_changed(extra_id, True)
        with self.holding_web_key(ord("D")):
            self.window.until(lambda: self.state(extra)["keys"] == extra_keys + ["d"], "input after rapid A → B focus")
        assert self.state(first)["keys"] == first_keys
        assert self.state(extra)["trusted"] == [True] * (len(extra_keys) + 1)
        assert self.send("read_keys") == []
        self.send("blur")
        transitions.extend(self.focus_changed(extra_id, False))
        assert self.state(extra)["keys"] == extra_keys + ["d"]
        self.report["focus"]["rapid_transition"] = {
            "transitions": transitions,
            "first_keys_before": first_keys,
            "first_keys_after": self.state(first)["keys"],
            "second_keys_before": extra_keys,
            "second_keys_after": self.state(extra)["keys"],
        }

    def split_controls(self, first):
        report = self.report["split_controls"] = {}
        self.window.focus_terminal()
        self.post_terminal_key(0x75)  # F6 opens a sibling pane.
        self.window.until(lambda: self.read("sibling.json"), "visible sibling pane")
        report["sibling_input"] = self.type_in_sibling("s")

        self.send("forward_keys", handle="first", keys=["f7"])
        self.send("focus", instance="first")
        instance = self.report["first"]["instance"]
        report["focus"] = self.focus_changed(instance, True)
        self.web_key(ord("V"))
        self.window.until(lambda: "v" in self.state(first)["keys"], "text in the original pane WebView")
        assert self.state(first)["trusted"] == [True]
        assert self.send("read_keys") == []
        self.web_key(0x76)  # F7 is both a global shortcut and a forward key.
        shortcut = self.terminal_key("!")
        assert all(key["key"] != "F(7)" for key in shortcut)
        assert "F7" not in self.state(first)["keys"]
        report["shortcut"] = shortcut

        self.web_key(ord("G"))
        report["printable_shortcut"] = self.terminal_key("%")
        assert "g" not in self.state(first)["keys"]
        self.web_key(ord("Z"))
        self.window.until(lambda: "z" in self.state(first)["keys"], "ordinary key with no active key table")
        self.web_key(0x79)  # F10 activates the one-shot key table.
        self.web_key(ord("Z"))
        report["key_table"] = self.terminal_key("@")
        assert self.state(first)["keys"].count("z") == 1

        self.web_key(0x77)  # F8 is the fixture's unmodified leader.
        self.web_key(ord("U"))
        report["release"] = self.focus_changed(instance, False)
        self.window.until(lambda: self.window.focus() == self.window.hwnd, "returned terminal focus")
        self.window.message(0x0102, ord("y"), 1)
        report["keys"] = self.terminal_key("y")
        assert "u" not in self.state(first)["keys"]

    def frame_keyboard(self, name, registration, leaf_url=None):
        report = self.report.setdefault("iframe_keys", {})[name] = {}
        old = self.targets()
        registered = self.send("register", name=name, preload=PRELOAD, forward_keys=["x"], **registration)
        self.mount(name, FIRST)
        view = self.page("/keyboard.html", excluded=old)
        self.wait_composited(name)
        assert self.state(view, title="keyboard-frames")["bridge"]
        self.evaluate(view, f"window.sdkFixture.keyboardFrame({json.dumps(leaf_url)})")

        def state():
            return self.evaluate(view, "window.sdkFixture.keyboardState?.()")

        initial = self.window.until(state, f"{name} nested iframe")
        assert initial["outer"] == {"origin": initial["topOrigin"], "bridge": False, "preload": None}
        assert initial["bridge"] is False and initial["preload"] is None
        assert initial["url"].endswith("/keyboard-input.html")
        if leaf_url:
            assert initial["url"] == leaf_url and initial["origin"] != initial["topOrigin"]
        else:
            assert initial["origin"] == initial["topOrigin"]
        report["origins"] = {
            "top": initial["topOrigin"],
            "outer": initial["outer"]["origin"],
            "leaf": initial["origin"],
        }
        report["bridge"] = {"top": True, "outer": initial["outer"]["bridge"], "leaf": initial["bridge"]}

        def click_leaf(frame):
            self.window.focus_terminal()
            rect = self.window.until(self.visible, f"{name} native bounds")
            x, y = frame["click"]
            point = rect[0] + round(x * frame["dpr"]), rect[1] + round(y * frame["dpr"])
            assert rect[0] < point[0] < rect[2] and rect[1] < point[1] < rect[3]
            self.window.click(point)
            self.window.until(
                lambda: (leaf := state())["active"] and leaf["clicks"] == [True],
                f"{name} trusted click in nested input",
            )
            return point

        report["click"] = list(click_leaf(initial))
        with self.holding_web_key(ord("A")):
            self.window.until(lambda: state()["text"] == "a", f"{name} ordinary text in nested field")
        self.snapshot(f"iframe-{name}-focused")
        pty = self.send("read_keys")
        focus = self.send("read_focus", handle=name)
        report["ordinary"] = {"text": state()["text"], "pty": list(pty)}

        def observe(predicate, description):
            def matching():
                pty.extend(self.send("read_keys"))
                focus.extend(self.send("read_focus", handle=name))
                leaf = state()
                return leaf if predicate(leaf) else None

            return self.window.until(matching, f"{name} {description}")

        def pty_received(key):
            return any(event["key"] == f"Char({key!r})" for event in pty)

        with self.holding_web_key(ord("X")):
            forwarded = observe(lambda leaf: pty_received("x") or leaf["text"] != "a", "forwarded x")
        report["forwarded"] = {"text": forwarded["text"], "pty": list(pty)}
        self.web_key(0x77)  # F8 leader. The registration lists x only.
        with self.holding_web_key(ord("U")):
            observe(
                lambda leaf: self.window.focus() == self.window.hwnd or leaf["text"].endswith("u"),
                "leader release or u in the child",
            )
        released = self.window.focus() == self.window.hwnd
        report["terminal_focus_after_leader"] = released
        if released:
            self.window.message(0x0102, ord("y"), 1)
            final = observe(lambda _leaf: pty_received("y"), "next native input")
        else:
            with self.holding_web_key(ord("Y")):
                final = observe(lambda leaf: leaf["text"].endswith("y"), "next native input")
        if released:
            expected_focus = {"instance": registered["instance"], "focused": False}
            final = observe(lambda _leaf: expected_focus in focus, "focus loss notification")
        self.snapshot(f"iframe-{name}-after-keys")
        report["final"] = {"child": final, "pty": list(pty), "focus": list(focus)}
        report["passed"] = (
            released
            and report["ordinary"] == {"text": "a", "pty": []}
            and final["text"] == "a"
            and final["keys"] == [{"key": "a", "trusted": True}]
            and final["inputs"] == [{"text": "a", "trusted": True}]
            and [event["key"] for event in pty] == ["Char('x')", "Char('y')"]
            and {"instance": registered["instance"], "focused": True} in focus
        )
        if report["passed"]:
            url = self.evaluate(view, "window.sdkFixture.renavigateKeyboardLeaf()")
            navigated = self.window.until(
                lambda: leaf if (leaf := state()) and leaf["url"] == url else None,
                f"{name} navigation of the nested iframe",
            )
            assert navigated["origin"] == initial["origin"] and navigated["bridge"] is False
            assert navigated["preload"] is None and navigated["text"] == ""
            click_leaf(navigated)
            previous = len(pty)
            with self.holding_web_key(ord("X")):
                observe(lambda leaf: len(pty) > previous or leaf["text"] == "x", "x after frame navigation")
            with self.holding_web_key(ord("B")):
                after_navigation = observe(lambda leaf: leaf["text"].endswith("b"), "b after frame navigation")
            self.snapshot(f"iframe-{name}-renavigated")
            report["renavigation"] = {"child": after_navigation, "pty": pty[previous:]}
            report["passed"] = (
                after_navigation["text"] == "b"
                and after_navigation["keys"] == [{"key": "b", "trusted": True}]
                and after_navigation["inputs"] == [{"text": "b", "trusted": True}]
                and [event["key"] for event in pty[previous:]] == ["Char('x')"]
            )
            if leaf_url and report["passed"]:
                destination = leaf_url.removesuffix("/keyboard-input.html") + "/iframe-no-content"
                self.evaluate(view, f"window.sdkFixture.renavigateKeyboardLeaf({json.dumps(destination)})")
                assert self.window.until(lambda: self.read("iframe-no-content.json"), "HTTP 204 reply") == {
                    "status": 204
                }

                def retained():
                    self.evaluate(view, "window.sdkFixture.sampleKeyboardLeaf()")
                    leaf = state()
                    return leaf if leaf and leaf["url"] == url else None

                retained_frame = self.window.until(retained, "old iframe document after HTTP 204")
                assert retained_frame["active"] and retained_frame["text"] == "b"
                previous = len(pty)
                with self.holding_web_key(ord("X")):
                    observe(lambda leaf: len(pty) > previous or leaf["text"] != "b", "x after HTTP 204")
                with self.holding_web_key(ord("C")):
                    after_no_content = observe(lambda leaf: leaf["text"].endswith("c"), "c after HTTP 204")
                self.snapshot(f"iframe-{name}-http-204")
                report["http_204"] = {"child": after_no_content, "pty": pty[previous:]}
                report["passed"] = (
                    after_no_content["text"] == "bc"
                    and after_no_content["keys"] == [
                        {"key": "b", "trusted": True}, {"key": "c", "trusted": True}
                    ]
                    and after_no_content["inputs"] == [
                        {"text": "b", "trusted": True}, {"text": "bc", "trusted": True}
                    ]
                    and [event["key"] for event in pty[previous:]] == ["Char('x')"]
                )
        self.unmount(name, view, destroy=True)
        return report["passed"]

    def nested_keyboards(self, origin, child_origin):
        same = self.frame_keyboard("same-origin", {"entry": "keyboard.html"})
        cross = self.frame_keyboard(
            "cross-origin",
            {"url": origin + "/keyboard.html", "bridge": True},
            leaf_url=child_origin + "/keyboard-input.html",
        )
        assert same and cross, f"nested iframe routing failed (same-origin={same}, cross-origin={cross})"

    def close(self):
        for client in self.clients.values():
            client.wire.close()


def verify(binary, fixture, case, variant, named_forward_key):
    prepare(case, fixture)
    bundle = fingerprint_bundle(binary.parent)
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    active = input_desktop_name()
    pending_image = (Event(), Event())
    with serve(case / "http", pending_image=pending_image) as origin, serve(case / "http") as child_origin:
        window = PrivateWindow(binary, case, port, active)
        report = {"passed": False, "bundle": bundle, "variant": variant, "named_forward_key": named_forward_key}
        check = Check(window, case, port, report, named_forward_key)
        try:
            report["ready"] = window.until(lambda: check.read("ready.json"), "SDK connect")
            assert report["ready"] == {"sdk": "ratatui_orzma", "version": "0.6.1"}
            report["mapped"] = verify_loaded_bundle(window.process.pid, bundle)
            report["fixture_sha256"] = hashlib.sha256(fixture.read_bytes()).hexdigest()
            report["page_sdk"] = {
                "version": "0.6.1",
                "sha256": hashlib.sha256((case / "ui" / "orzma-web.js").read_bytes()).hexdigest(),
            }
            controls = variant in ("controls", "full")
            full = variant == "full"
            content = controls or variant == "content"
            compatibility = variant == "compatibility" or variant in COMPATIBILITY_CASES
            if not compatibility and variant != "iframe":
                first = check.directory(preload=content)
                if variant in ("multi", "controls", "full"):
                    first, extra, other = check.multiple(first, fresh_dom=full)
                if content:
                    preload = check.state(first)["preload"]
                    assert preload[1:] == ["first", "second"], preload
                    report["assets"] = check.evaluate(first, "window.sdkFixture.assets()", await_promise=True)
                    assert report["assets"] == {"binary": BYTES, "json": JSON}
                    if full:
                        assert preload[0], preload
                        check.bridge(first, extra, other)
                    if controls:
                        check.unmount("other", other, destroy=full)
                    check.types(origin, bridge=full or variant == "content")
                if controls:
                    check.controls(first, extra)
                    check.unmount("extra", extra, destroy=full)
                    check.split_controls(first)
                check.unmount("first", first, destroy=full or variant == "content")
            if full or variant == "iframe":
                check.nested_keyboards(origin, child_origin)
            if compatibility:
                cases = {
                    "same-document": lambda: check.same_document(origin),
                    "directory-assets": check.directory_assets,
                    "document-ready": lambda: check.document_ready(origin, pending_image),
                    "clipboard-keys": check.clipboard_keys,
                    "hidden-tab": check.hidden_tab,
                }
                for name in COMPATIBILITY_CASES if variant == "compatibility" else (variant,):
                    cases[name]()
            check.send("quit")
            report["exit"] = window.until(lambda: check.read("exit.json"), "SDK client exit")
            assert report["exit"] == {"code": 0}
            window.until(lambda: not check.targets(), "owner disconnect cleanup")
            assert input_desktop_name() == active
            report["passed"] = True
        except Exception as error:
            report["error"] = str(error)
            raise
        finally:
            if not report["passed"] and window.owned_window() == window.hwnd:
                try:
                    check.snapshot("failed")
                except (AssertionError, OSError) as error:
                    report["capture_error"] = str(error)
            try:
                check.close()
            finally:
                window.close()
                write_json(case / "result.json", report)
                print(case / "result.json", flush=True)


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path, nargs="?")
    parser.add_argument("--fixture", type=Path, default=ROOT / "target/orzma-sdk-fixture/debug/orzma-sdk-fixture.exe")
    parser.add_argument(
        "--case",
        choices=("smoke", "multi", "content", "controls", "iframe", "full", "compatibility", *COMPATIBILITY_CASES),
        default="full",
    )
    parser.add_argument("--named-forward-key", action="store_true", help="use F9 for the forward-key check")
    parser.add_argument("--child", type=Path, help="internal fixture launch")
    parser.add_argument("--child-case", type=Path, help="internal fixture case directory")
    args = parser.parse_args()
    if args.child:
        case = args.child_case
        try:
            (case / "primary-pane").mkdir()
        except FileExistsError:
            print("Sibling pane", flush=True)
            write_json(case / "sibling.json", {"ready": True})
            for line in sys.stdin:
                write_json(case / "sibling-input.json", {"text": line.rstrip("\r\n")})
            return
        result = subprocess.run([args.child, case], check=False)
        write_json(case / "exit.json", {"code": result.returncode})
        input()
        return
    if not args.bin_dir:
        parser.error("specify the production Windows binary directory")
    if sys.platform != "win32" or not __debug__:
        parser.error("run on Windows without Python optimization")
    thread_dpi(wt.HANDLE(-4))
    binary = (args.bin_dir / "laztty.exe").resolve(strict=True)
    fixture = args.fixture.resolve(strict=True)
    case = ROOT / "target" / "measurements" / "orzma-sdk" / uuid4().hex
    verify(binary, fixture, case, args.case, args.named_forward_key)


if __name__ == "__main__":
    main()
