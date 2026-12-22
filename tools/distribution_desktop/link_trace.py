"""Observe only link and palette evidence from an isolated CI fixture."""

from session_wire_probe import VERSION, check_hello

import json
import os
from queue import Queue
import struct
import subprocess
import sys
from threading import Thread
import time

HEADER = struct.Struct("<I")
LIMIT = 64 << 20


def packet(source, *, window=False):
    header = source.read(HEADER.size)
    if not header:
        return None
    assert len(header) == HEADER.size
    raw, = HEADER.unpack(header)
    size = raw & 0xffff if window else raw
    assert 0 < size <= LIMIT, size
    data = source.read(size)
    assert len(data) == size
    return header, data, raw


def forward(destination, item):
    destination.write(item[0])
    destination.write(item[1])
    destination.flush()


def reload_evidence(msg):
    request = msg.get("Command") if isinstance(msg, dict) else None
    command = request.get("command") if isinstance(request, dict) else None
    if isinstance(command, dict) and "Reload" in command:
        settings = command["Reload"]
        return {"changed": settings["palette_changed"], "background": settings["style"]["background"]}


def pane_backgrounds(view):
    if isinstance(view, dict) and "Snapshot" in view:
        return {pane["id"]: pane["frame"]["default_bg"] for pane in view["Snapshot"]["panes"]}


def relay(binary, output, fixture_url):
    import cbor2

    assert os.environ.get("GITHUB_ACTIONS") == "true"
    assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
    assert binary.name == "laztty.exe" and output.is_dir()
    prelude = Queue()

    def record(stream, **event):
        with (output / f"{stream}.jsonl").open("a", encoding="utf-8") as log:
            log.write(json.dumps({"monotonic_ns": time.monotonic_ns(), "utc_ns": time.time_ns(), **event}) + "\n")

    # Only the actual staged laztty bridge connects to the authenticated pipe.
    # Forward the fixture's bytes unchanged; do not persist raw terminal data.
    with subprocess.Popen([binary, "__session-bridge"], cwd=binary.parent,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as bridge:
        def to_host():
            hello, window = True, False
            try:
                with bridge.stdin, os.fdopen(os.dup(sys.stdin.fileno()), "rb") as source:
                    while item := packet(source):
                        msg = json.loads(item[1]) if hello else cbor2.loads(item[1])
                        hello = False
                        if not window:
                            name = next(iter(msg)) if isinstance(msg, dict) else msg
                            prelude.put((name, msg["Hello"] if name == "Hello" else None))
                            window = name == "StartWindow"
                        if isinstance(msg, dict) and "LinkAt" in msg:
                            record("request", point=msg["LinkAt"])
                        forward(bridge.stdin, item)
                        if (reload := reload_evidence(msg)) is not None:
                            record("request", reload=reload)
            except BrokenPipeError:
                pass
            except Exception as error:
                record("request", error=type(error).__name__)

        Thread(target=to_host, daemon=True).start()
        while True:
            request, hello = prelude.get(timeout=15)
            item = packet(bridge.stdout)
            if item is None:
                return bridge.wait()
            msg = json.loads(item[1]) if request == "Hello" else cbor2.loads(item[1])
            forward(sys.stdout.buffer, item)
            if request == "Hello":
                assert hello["version"] == VERSION and hello["build"]
                pid = msg["Hello"]["server_pid"]
                assert pid > 0
                check_hello(msg, hello["build"], pid, host_desktop=False)
            if request == "StartWindow":
                assert msg == "Ok"
                record("response", connected=True)
                break

        view = bytearray()
        last_backgrounds = None
        while item := packet(bridge.stdout, window=True):
            forward(sys.stdout.buffer, item)
            _, body, lane_header = item
            if lane_header >> 30:  # Only window views carry a LinkAt response.
                continue
            view.extend(body)
            assert len(view) <= LIMIT
            if lane_header & (1 << 29):
                continue
            reply = cbor2.loads(bytes(view))
            view.clear()
            backgrounds = pane_backgrounds(reply["view"])
            if backgrounds is not None and backgrounds != last_backgrounds:
                record("response", backgrounds=backgrounds)
                last_backgrounds = backgrounds
            if feedback := reply.get("link"):
                link = feedback.get("link")
                expected = bool(link and link[0] == fixture_url)
                record("response", point=feedback["point"], fixture_url=expected,
                       extent=link[1] if expected else None)
        return bridge.wait()


def evidence(output):
    result = {}
    for stream in ("request", "response"):
        path = output / f"{stream}.jsonl"
        data = path.read_text(encoding="utf-8") if path.exists() else ""
        # The native hover probe can read while the test bridge appends.
        result[stream] = [json.loads(line) for line in data.splitlines(keepends=True)
                          if line.endswith(chr(10))]
    return result
