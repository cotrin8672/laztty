import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from orzma_transport_probe import (
    ACK, ESC, MARKERS, MODES, QUERY, REGISTER, ST,
    color_at_marker, hosted_transport_failures, stream_observation, transport, wrap_apc,
)


class OrzmaTransportProbeTests(unittest.TestCase):
    def test_passthrough_doubles_escape_only_inside_outer_dcs(self):
        self.assertEqual(wrap_apc(QUERY), ESC + b"Ptmux;" + QUERY.replace(ESC, ESC * 2) + ST)
        self.assertNotEqual(ACK, QUERY)

    def test_reports_raw_indices_and_clears_them_when_replaced(self):
        marker = MARKERS.encode()
        original = b"\x1b[38;5;42;58:5:7m"
        self.assertEqual(color_at_marker(original + marker), (42, 7))
        self.assertEqual(color_at_marker(original + b"\x1b[38;2;1;2;3m" + marker), (None, 7))
        self.assertEqual(color_at_marker(original + b"\x1b[0m" + marker), (None, None))
        self.assertEqual(color_at_marker(original), (None, None))

    def test_ssh_keeps_pipe_and_pty_distinct_and_requires_loopback(self):
        with TemporaryDirectory() as directory:
            tmp = Path(directory)
            ssh_config = tmp / "ssh.cfg"
            pipe, _ = transport("ssh-pipe", "tmux", ssh_config, tmp)
            pty, _ = transport("ssh", "tmux", ssh_config, tmp)
            self.assertIn("-T", pipe)
            self.assertIn("--pipe", pipe[-1])
            self.assertIn("-tt", pty)
            self.assertNotIn("--pipe", pty[-1])
            self.assertIn("HostName=127.0.0.1", pipe)
            self.assertIn("StrictHostKeyChecking=yes", pty)
            with self.assertRaises(ValueError):
                transport("ssh", "tmux", None, tmp)

    def test_tmux_uses_the_same_wrapped_controls_in_both_option_settings(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            off, off_cleanup = transport("tmux", "tmux", None, root)
            self.assertTrue((root / "tmux.conf").read_text().endswith("allow-passthrough off\n"))
            on, on_cleanup = transport("tmux-passthrough", "tmux", None, root)
            self.assertTrue((root / "tmux.conf").read_text().endswith("allow-passthrough on\n"))
            self.assertEqual(off, on)
            self.assertEqual(off_cleanup, on_cleanup)
            self.assertIn("--wrapped", off[-1])

    def test_reports_escaped_wrappers_separately_from_unwrapped_apc_and_colors(self):
        rest = b"\x1b[38;5;42;58:5:7m" + MARKERS.encode() + b"ORZMA_PROBE_RESULT:no"
        observed = stream_observation(wrap_apc(QUERY) + wrap_apc(REGISTER) + rest)
        self.assertTrue(observed["completed"])
        self.assertTrue(observed["query_dcs_leaked"])
        self.assertTrue(observed["registration_dcs_leaked"])
        self.assertFalse(observed["query_out"])
        self.assertFalse(observed["registration_out"])
        self.assertFalse(observed["reply_back"])
        self.assertEqual((observed["foreground_index"], observed["underline_index"]), (42, 7))

    def test_checks_every_mode_without_assuming_tmux_passthrough(self):
        styled = b"\x1b[38;5;42;58:5:7m" + MARKERS.encode()
        direct = stream_observation(QUERY + REGISTER + styled + b"ORZMA_PROBE_RESULT:yes")
        unknown_tmux = stream_observation(b"ORZMA_PROBE_RESULT:no")
        records = [dict(direct if "tmux" not in mode else unknown_tmux, mode=mode) for mode in MODES]
        self.assertEqual(hosted_transport_failures(records), [])
        self.assertIn("exactly once", hosted_transport_failures(records[:-1])[0])
        records[2]["underline_index"] = None
        self.assertEqual(hosted_transport_failures(records), ["ssh: marker palette indices changed"])
        records[2]["underline_index"] = 7
        records[3].update(completed=False, error="mux_socket_denied")
        self.assertEqual(hosted_transport_failures(records),
                         ["tmux: fixture failed to complete (mux_socket_denied)"])
