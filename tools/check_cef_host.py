"""Exercise the staged sandbox bootstrap and two independent off-screen pages."""
import argparse
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import time


def check_idle(profile, frames, send, size):
    """Synchronize with the real host, including the short internal-page lifetime."""
    log = Path(profile) / "gpu-idle.log"
    expected = []
    center = 4 * ((size["height"] // 2) * size["width"] + size["width"] // 2)

    def event(name):
        expected.append(name)
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            data = log.read_bytes() if log.exists() else b""
            lines = data.splitlines() if data.endswith(b"\n") else []
            if len(lines) >= len(expected):
                if lines[len(expected) - 1] != name.encode():
                    raise RuntimeError(f"Expected {expected}, got {lines}")
                return
            time.sleep(0.01)
        raise RuntimeError(f"Missing idle event {name}, got {lines}")

    def reopen(page):
        send(page, {"Open": {"size": size, "svg": False, "shared": False}},
             b'<body style="background:#123456">')
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            frame = frames.get(timeout=max(0, deadline - time.monotonic()))
            if frame is None:
                raise RuntimeError("Host exited during idle cleanup")
            source, reply, body = frame
            if 1 <= source < page and "Failed" not in reply:  # Queued before Close.
                continue
            if source != page or reply != {"Paint": size} or len(body) != 80000:
                raise RuntimeError(f"Unexpected idle reply {source}: {reply}")
            if body[center:center + 4] == bytes.fromhex("563412ff"):
                return
        raise RuntimeError(f"Missing reopened page {page}")

    event("internal page created")
    reopen(3)
    event("cancelled")
    send(3, "Close")
    event("internal page created")
    event("pressure acknowledged")
    reopen(4)
    send(4, "Close")


def check(exe, profile, shared):
    frames = queue.Queue()
    size = {"width": 200, "height": 100}
    process = subprocess.Popen(
        [exe], cwd=exe.parent, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        env={**os.environ, "LAZTTY_CEF_PROFILE": profile, "LAZTTY_CEF_IDLE_TRACE": "1"},
    )

    def read():
        while prefix := process.stdout.read(2):
            page, reply, length = json.loads(process.stdout.read(int.from_bytes(prefix, "little")))
            frames.put((page, reply, process.stdout.read(length)))
        frames.put(None)

    def send(page, command, data=b""):
        header = json.dumps([page, command, len(data)]).encode()
        process.stdin.write(len(header).to_bytes(2, "little") + header + data)
        process.stdin.flush()

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    try:
        send(1, {"Open": {"size": size, "svg": False, "shared": shared}}, b"""
            <body style="background:#112233"><script>
            if ([ 'RTCPeerConnection', 'webkitRTCPeerConnection', 'WebTransport' ]
                .every(name => typeof globalThis[name] === 'undefined'))
                document.body.style.background = '#445566'
            </script>""")
        send(2, {"Open": {"size": size, "svg": True, "shared": shared}}, b"""
            <svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
            <rect width="200" height="100" fill="#112233"/></svg>""")
        expected = {1: bytes.fromhex("665544ff"), 2: bytes.fromhex("332211ff")}
        textures = {}
        deadline = time.monotonic() + 20
        while expected:
            try:
                frame = frames.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty as error:
                raise RuntimeError(f"Missing expected pixels for pages {list(expected)}") from error
            if frame is None:
                raise RuntimeError("Browser closed before painting")
            page, reply, body = frame
            if shared and "Shared" in reply:
                dimensions, token = reply["Shared"]
                if body or dimensions != size or len(token) != 16:
                    raise RuntimeError("Invalid shared frame")
                if page not in textures:
                    if token in textures.values():
                        raise RuntimeError("Pages shared the same texture")
                    textures[page] = token
                    send(page, "Software")
                continue
            if shared and page not in textures:
                raise RuntimeError(f"Expected GPU paint before fallback, got {reply}")
            if reply != {"Paint": size} or len(body) != 80000:
                raise RuntimeError((page, reply, len(body)))
            center = 4 * (50 * size["width"] + 100)
            if expected.get(page) == body[center:center + 4]:
                del expected[page]
        send(1, "Close")
        send(2, "Close")
        check_idle(profile, frames, send, size)
    finally:
        process.stdin.close()
        try:
            status = process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            raise
        reader.join(timeout=2)
        process.stdout.close()
    if status:
        raise RuntimeError(f"CEF host exited with {status}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("--shared", action="store_true", help="Require two GPU pages and exercise CPU fallback")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        check(args.host.resolve(), directory, args.shared)
