"""Wire reader for the isolated, packaged session protocol probes (not a product client)."""

import io
import json
import struct

VERSION = 3
HEADER = struct.Struct("<I")
MAX_MESSAGE = 64 << 20
MAX_VIEW = MAX_MESSAGE + (256 << 20)
RESYNC = {"PollCells": {"after": None, "resync": True}}


def check_hello(reply, build, pid, *, host_desktop):
    hello = reply["Hello"]
    assert set(hello) == {"version", "build", "server_pid", "instance", "host_desktop"}, hello
    assert (hello["version"], hello["build"], hello["server_pid"]) == (VERSION, build, pid), hello
    assert hello["host_desktop"] is host_desktop and hello["instance"], hello
    return hello


def encode_request(request, binary):
    if binary:
        import cbor2
        body = cbor2.dumps(request)
    else:
        body = json.dumps(request, separators=(",", ":")).encode()
    assert 0 < len(body) <= MAX_MESSAGE
    return HEADER.pack(len(body)) + body


def exact(read, size):
    data = read(size)
    if len(data) != size:
        raise EOFError("incomplete session frame")
    return data


def length(read):
    return HEADER.unpack(exact(read, HEADER.size))[0]


def receive(read, binary):
    size = length(read)
    if size:
        assert size <= MAX_MESSAGE, size
        data = exact(read, size)
    else:
        assert binary, "chunked JSON Hello"
        data = bytearray()
        while size := length(read):
            assert size <= 64 << 10 and len(data) + size <= MAX_VIEW
            data.extend(exact(read, size))
    if not binary:
        return json.loads(data)
    import cbor2
    return cbor2.loads(data)


def window_view(read):
    """Read the next complete view; asset/control packets can interleave with its chunks."""
    import cbor2
    buf, seq = bytearray(), 0
    while True:
        header = length(read)
        lane, size = header >> 30, header & 0xffff
        assert lane in (0, 1, 2) and 0 < size <= (64 << 10) - 4
        part = exact(read, size)
        if lane != 0:
            continue  # This probe observes only views, not page pushes.
        assert (header >> 16) & 0x1fff == seq and len(buf) + size <= MAX_VIEW
        buf.extend(part)
        if not header & (1 << 29):
            return cbor2.loads(buf)
        seq = (seq + 1) & 0x1fff


def varint(reader):
    result = 0
    for shift in range(0, 64, 7):
        octet = exact(reader, 1)[0]
        assert shift < 63 or octet <= 1
        result |= (octet & 127) << shift
        if octet < 128:
            return result
    raise ValueError("invalid cell table varint")


def frame_lines(pane):
    """Read the glyphs from the actual packed binary cell table, including its preceding row."""
    frame = pane["frame"]
    cols, rows = frame["cols"], frame["rows"]
    expected = cols * (rows + int(frame["preceding_selection"] is not None))
    assert 0 < expected <= 1_000_000
    read = io.BytesIO(frame["cells"]).read
    varint(read)  # text_bytes (repeated glyphs included)
    count = varint(read)
    assert count <= expected
    glyphs = []
    for _ in range(count):
        size = varint(read)
        assert size <= 16 << 10
        glyphs.append(exact(read, size).decode() or " ")
        underline = exact(read, 8)[-1]  # fg + bg + flags + underline tag
        assert underline <= 10
        if underline > 5:
            exact(read, 3)
    cells = []
    runs = varint(read)
    assert runs <= expected
    for _ in range(runs):
        run = varint(read)
        index, repeat = run & ((1 << 20) - 1), (run >> 20) + 1
        assert repeat <= expected - len(cells)
        cells.extend([glyphs[index]] * repeat)
    assert len(cells) == expected and not read(1), "invalid cell runs or trailing bytes"
    return ["".join(cells[i:i + cols]).rstrip() for i in range(0, cols * rows, cols)]


def with_fixture_bridge(binary, cwd, env, errors, build, pid, run):
    """Talk to the real local bridge of a disposable SSH-share test server."""
    from concurrent.futures import ThreadPoolExecutor
    import subprocess

    with subprocess.Popen([binary, "__session-bridge"], cwd=cwd, env=env, stderr=errors,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          creationflags=subprocess.CREATE_NO_WINDOW) as bridge:
        def send(request, binary=True):
            bridge.stdin.write(encode_request(request, binary))
            bridge.stdin.flush()

        def exchange(request):
            send(request)
            return receive(bridge.stdout.read, True)

        def probe():
            send({"Hello": {"version": VERSION, "build": build}}, binary=False)
            check_hello(receive(bridge.stdout.read, False), build, pid, host_desktop=False)
            # The same build is not a grant of host-desktop access.
            denied = exchange("ListRecoverable")
            assert "local owner connection" in denied.get("Error", ""), denied
            return run(send, exchange, bridge.stdout.read)

        with ThreadPoolExecutor(max_workers=1) as worker:
            try:
                result = worker.submit(probe).result(timeout=15)
                bridge.stdin.close()
                assert bridge.wait(5) == 0, bridge.returncode
                return result
            finally:
                if bridge.poll() is None:
                    bridge.kill()  # Unblock the reader even on a timed-out probe.
