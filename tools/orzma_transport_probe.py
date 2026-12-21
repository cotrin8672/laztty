#!/usr/bin/env python3
"""Measure the standard Orzma stream across a private POSIX PTY.

This is an outer transport observer, not laztty or a WebView security test.
The only written input is the positive reply to the fixed test query and a
completion keystroke in the private, explicitly started test session.
"""

import argparse
import errno
import json
import os
from pathlib import Path
import re
import select
import shlex
import signal
import struct
import subprocess
import sys
import tempfile
import time

if os.name == "posix":
    import fcntl
    import pty
    import termios
    import tty

ESC = b"\x1b"
ST = ESC + b"\\"
QUERY = ESC + b"_Oa=q,i=734613,e=T,U=1" + ST
ACK = ESC + b"_Oi=734613,e=T,U=1;OK" + ST
REGISTER = ESC + b"_Oa=T,i=42,p=7,r=1,c=2,U=1,q=2;PHA+T0s8L3A+" + ST
BASE = chr(0x10EEEF)
MARKERS = BASE + chr(0x305) + chr(0x305) + BASE
DONE = {b"ORZMA_PROBE_RESULT:yes", b"ORZMA_PROBE_RESULT:no"}
SGR = re.compile(rb"\x1b\[([0123456789;:]*)m")
MODES = (
    "local", "ssh-pipe", "ssh", "tmux", "tmux-passthrough", "ssh-tmux", "ssh-tmux-passthrough",
)
DIRECT_MODES = {"local", "ssh-pipe", "ssh"}


def wrap_apc(data):
    return ESC + b"Ptmux;" + data.replace(ESC, ESC + ESC) + ST


def read_reply(fd, seconds):
    deadline = time.monotonic() + seconds
    received = bytearray()
    while len(received) < 4096:
        delay = deadline - time.monotonic()
        if delay <= 0 or not select.select([fd], [], [], delay)[0]:
            return False
        incoming = os.read(fd, 512)
        if not incoming:
            return False
        received.extend(incoming)
        if ACK in received:
            return True
    return False


def child(wrapped, pipe):
    fd = sys.stdin.fileno()
    previous = None if pipe else termios.tcgetattr(fd)
    try:
        if previous is not None:
            tty.setraw(fd)
        apc = wrap_apc if wrapped else bytes
        os.write(sys.stdout.fileno(), apc(QUERY))
        seen = read_reply(fd, 3)
        os.write(sys.stdout.fileno(), apc(REGISTER))
        styled = b"\x1b[38;5;42;58;5;7m" + MARKERS.encode() + b"\x1b[0m"
        result = b"ORZMA_PROBE_RESULT:" + (b"yes" if seen else b"no")
        os.write(sys.stdout.fileno(), b"\r\n" + styled + b"\r\n" + result + b"\r\n")
        if select.select([fd], [], [], 5)[0]:
            os.read(fd, 128)
    finally:
        if previous is not None:
            termios.tcsetattr(fd, termios.TCSADRAIN, previous)


def color_at_marker(payload):
    first = payload.find(MARKERS.encode())
    if first < 0:
        return None, None
    colors = {38: None, 58: None}
    for change in SGR.finditer(payload, 0, first):
        apply_sgr(colors, change.group(1))
    return colors[38], colors[58]


def apply_sgr(colors, body):
    fields = body.split(b";") if body else [b"0"]
    i = 0
    while i < len(fields):
        field = fields[i]
        if b":" in field:
            parts = field.split(b":")
            field, values = parts[0], parts[1:]
        elif field in (b"38", b"48", b"58"):
            size = {b"5": 2, b"2": 4}.get(fields[i + 1] if i + 1 < len(fields) else b"")
            values = fields[i + 1:i + 1 + size] if size else []
            i += size or 0
        else:
            values = []
        if field == b"0":
            colors.update({38: None, 58: None})
        elif field in (b"39", b"59"):
            colors[int(field) - 1] = None
        elif field in (b"38", b"58") and len(values) == 2 and values[0] == b"5":
            colors[int(field)] = int(values[1]) if values[1].isdigit() else None
        elif field in (b"38", b"58"):
            # An RGB replacement does not preserve the palette index.
            colors[int(field)] = None
        elif field.isdigit() and 30 <= int(field) <= 37:
            colors[38] = int(field) - 30
        elif field.isdigit() and 90 <= int(field) <= 97:
            colors[38] = int(field) - 82
        i += 1


def observe(argv):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    tty.setraw(slave)

    def controlling_tty():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    env = {**os.environ, "TERM": "xterm-256color", "LC_ALL": "C.UTF-8"}
    env.pop("TMUX", None)
    proc = subprocess.Popen(
        argv, stdin=slave, stdout=slave, stderr=slave, env=env,
        preexec_fn=controlling_tty,
    )
    os.close(slave)
    output = bytearray()
    sent = False
    deadline = time.monotonic() + 12
    try:
        while len(output) < 65536:
            delay = deadline - time.monotonic()
            if delay <= 0 or not select.select([master], [], [], delay)[0]:
                break
            try:
                fragment = os.read(master, 8192)
            except OSError as exc:
                if exc.errno != errno.EIO:
                    raise
                break
            if not fragment:
                break
            output.extend(fragment)
            if QUERY in output and not sent:
                os.write(master, ACK)
                sent = True
            if any(result in output for result in DONE):
                os.write(master, b"q")
                break
    finally:
        os.close(master)
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        proc.wait(timeout=3)
    return stream_observation(output)


def stream_observation(output):
    foreground, underline = color_at_marker(output)
    completed = any(result in output for result in DONE)
    if completed:
        error = None
    elif b"Operation not permitted" in output and b"error connecting" in output:
        error = "mux_socket_denied"
    elif b"Attempt to write login records by non-root user" in output:
        error = "remote_pty_unavailable"
    else:
        error = "fixture_not_completed"
    return {
        "query_out": QUERY in output,
        "reply_back": b"ORZMA_PROBE_RESULT:yes" in output,
        "registration_out": REGISTER in output,
        "query_dcs_leaked": wrap_apc(QUERY) in output,
        "registration_dcs_leaked": wrap_apc(REGISTER) in output,
        "marker_and_combining": MARKERS.encode() in output,
        "foreground_index": foreground,
        "underline_index": underline,
        "completed": completed,
        "error": error,
    }


def hosted_transport_failures(observations):
    """Check that the fixture ran; distinguish policy observations from failures."""
    if sorted(record["mode"] for record in observations) != sorted(MODES):
        return ["The hosted report must include each transport mode exactly once."]

    failures = []
    for record in observations:
        mode = record["mode"]
        if record["completed"] is not True or record["error"] is not None:
            failures.append(f"{mode}: fixture failed to complete ({record['error']})")
            continue
        # Establish the tmux matrix from a real completed hosted run first.
        # Until then report each behavior, including any escaped wrapper or lost color.
        if mode not in DIRECT_MODES:
            continue
        if not all(record[key] is True for key in
                   ("query_out", "reply_back", "registration_out", "marker_and_combining")):
            failures.append(f"{mode}: APC round trip or the Unicode marker bytes were lost")
        if record["query_dcs_leaked"] or record["registration_dcs_leaked"]:
            failures.append(f"{mode}: unexpected tmux DCS wrapper")
        if (record["foreground_index"], record["underline_index"]) != (42, 7):
            failures.append(f"{mode}: marker palette indices changed")
    return failures


def transport(mode, tmux, ssh_config, tmp):
    wrapped = "tmux" in mode
    allow_passthrough = mode.endswith("tmux-passthrough")
    script = str(Path(__file__).resolve())
    command = [sys.executable, script, "--child"]
    if wrapped:
        command.append("--wrapped")
    if mode == "ssh-pipe":
        command.append("--pipe")
    launch = None
    if wrapped:
        socket = str(tmp / "mux")
        tmux_session = [tmux, "-S", socket]
        config = tmp / "tmux.conf"
        setting = "on" if allow_passthrough else "off"
        config.write_text(
            f"set -g status off\nset -g allow-passthrough {setting}\n",
            encoding="utf-8",
        )
        command = tmux_session + ["-f", str(config), "new-session", shlex.join(command)]
        launch = tmux_session + ["kill-server"]
    if mode.startswith("ssh"):
        if ssh_config is None:
            raise ValueError("SSH modes require an explicit loopback client configuration")
        command = [
            "ssh", "-F", str(ssh_config), "-T" if mode == "ssh-pipe" else "-tt",
            "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
            "-o", "HostName=127.0.0.1", "-o", "ProxyCommand=none",
            "-o", "ProxyJump=none", "orzma-probe",
            shlex.join(command),
        ]
    return command, launch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=MODES, default="local")
    parser.add_argument("--tmux", default="tmux", help="Path to the tmux executable")
    parser.add_argument("--ssh-config", type=Path, help="Explicit private fixture for orzma-probe")
    parser.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--wrapped", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--pipe", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if os.name != "posix":
        parser.error("the transport observer requires a POSIX PTY")
    if args.child:
        child(args.wrapped, args.pipe)
        return
    with tempfile.TemporaryDirectory(prefix="orzma-probe-") as tmp:
        command, cleanup = transport(args.mode, args.tmux, args.ssh_config, Path(tmp))
        try:
            results = observe(command)
        finally:
            if cleanup is not None:
                subprocess.run(cleanup, capture_output=True, check=False, timeout=3)
        print(json.dumps({"mode": args.mode, **results}, sort_keys=True))


if __name__ == "__main__":
    main()
