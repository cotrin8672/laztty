import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from orzma_transport_probe import (
    ACK, ESC, MARKERS, QUERY, ST, color_at_marker, transport, wrap_apc,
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
