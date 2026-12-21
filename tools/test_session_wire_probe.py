import io
import unittest

import cbor2
import session_wire_probe as wire


def reader(data):
    return io.BytesIO(data).read


def chunk(data, flags=0):
    return wire.HEADER.pack(flags | len(data)) + data


class WireProbeTests(unittest.TestCase):
    def test_hello_is_json_and_server_role_is_not_a_feature_offer(self):
        hello = dict(version=3, build="fixture", server_pid=7, instance="A", host_desktop=False)
        packet = wire.encode_request({"Hello": hello}, False)
        self.assertEqual(packet[4:5], b"{")
        reply = wire.receive(reader(packet), False)
        self.assertEqual(wire.check_hello(reply, "fixture", 7, host_desktop=False), hello)
        for field, wrong in [("version", 2), ("build", "other"), ("server_pid", 8), ("host_desktop", True)]:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                wire.check_hello({"Hello": {**hello, field: wrong}}, "fixture", 7, host_desktop=False)

    def test_resync_is_a_cbor_command(self):
        packet = wire.encode_request(wire.RESYNC, True)
        self.assertEqual(packet[4:5], b"\xa1")
        self.assertEqual(wire.receive(reader(packet), True), {"PollCells": {"after": None, "resync": True}})

    def test_chunked_synchronous_view_uses_zero_length_sentinels(self):
        body = cbor2.dumps({"Snapshot": {"panes": [1, 2]}})
        data = chunk(b"") + chunk(body[:4]) + chunk(body[4:]) + chunk(b"")
        self.assertEqual(wire.receive(reader(data), True), cbor2.loads(body))
        with self.assertRaises(EOFError):
            wire.receive(reader(data[:-1]), True)

    def test_window_view_can_straddle_two_other_lanes(self):
        body = cbor2.dumps({"link": {"point": {"col": 3}}})
        parts = chunk(body[:2], 1 << 29) + chunk(b"asset", 2 << 30) + chunk(b"ctrl", 1 << 30)
        self.assertEqual(wire.window_view(reader(parts + chunk(body[2:], 1 << 16))), cbor2.loads(body))
        with self.assertRaises(AssertionError):
            wire.window_view(reader(parts + chunk(body[2:])))  # repeated sequence 0

    def test_real_packed_format_decodes_text_color_repeats_and_preceding_row(self):
        # dictionary = ["界" (colored underline), " "]; run(0,1), run(1,2), run(0,1).
        table = (b"\x06\x02\x03" + "界".encode() + bytes(7) + b"\x06\xff\x00\x7f"
                 + b"\x00" + bytes(8) + b"\x03\x00\x81\x80\x40\x00")
        frame = dict(cols=2, rows=1, preceding_selection=[], cells=table)
        self.assertEqual(wire.frame_lines({"frame": frame}), ["界"])
        frame["cells"] += b"!"
        with self.assertRaises(AssertionError):
            wire.frame_lines({"frame": frame})
