# /// script
# requires-python = ">=3.11"
# dependencies = ["psutil", "cbor2>=5.6,<6"]
# ///
"""Exercise the Windows session wire and CLI with a private server and real ConPTY children."""

from __future__ import annotations

import _winapi as win
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import ctypes as ct
from ctypes import wintypes as wt
import hashlib
import json
import math
import os
from pathlib import Path
import re
import secrets
import shutil
import struct
import subprocess
import sys
import threading
import time
from typing import Callable


from session_wire_probe import HEADER, RESYNC, VERSION, check_hello, encode_request, frame_lines, receive, window_view


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = Path(__file__).resolve()
TIMEOUT = 12.0
POLL_INTERVAL = 0.025
START_GRID = [80, 24]
CELL_PX = [8, 16]
SECURITY_IDENTIFICATION = 0x0001_0000
SECURITY_SQOS_PRESENT = 0x0010_0000
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
PIPE_DISCONNECTS = {win.ERROR_BROKEN_PIPE, win.ERROR_NO_DATA, 233}
SESSION_CHANGED_MESSAGE = 0x8008


def bind(dll, name, result, *args):
    proc = getattr(dll, name)
    proc.restype = result
    proc.argtypes = args
    return proc


KERNEL = ct.WinDLL("kernel32", use_last_error=True)
ADVAPI = ct.WinDLL("advapi32", use_last_error=True)
USER = ct.WinDLL("user32", use_last_error=True)

open_token = bind(ADVAPI, "OpenProcessToken", wt.BOOL, wt.HANDLE, wt.DWORD, ct.POINTER(wt.HANDLE))
token_info = bind(ADVAPI, "GetTokenInformation", wt.BOOL, wt.HANDLE, ct.c_int, ct.c_void_p,
                  wt.DWORD, ct.POINTER(wt.DWORD))
string_sid = bind(ADVAPI, "ConvertSidToStringSidW", wt.BOOL, ct.c_void_p, ct.POINTER(wt.LPWSTR))
local_free = bind(KERNEL, "LocalFree", ct.c_void_p, ct.c_void_p)
pipe_server_pid = bind(KERNEL, "GetNamedPipeServerProcessId", wt.BOOL, wt.HANDLE, ct.POINTER(wt.ULONG))
create_window = bind(USER, "CreateWindowExW", wt.HWND, wt.DWORD, wt.LPCWSTR, wt.LPCWSTR, wt.DWORD,
                     ct.c_int, ct.c_int, ct.c_int, ct.c_int, wt.HWND, wt.HMENU, wt.HINSTANCE, ct.c_void_p)
destroy_window = bind(USER, "DestroyWindow", wt.BOOL, wt.HWND)
peek_message = bind(USER, "PeekMessageW", wt.BOOL, ct.POINTER(wt.MSG), wt.HWND, wt.UINT, wt.UINT, wt.UINT)


class SidAndAttributes(ct.Structure):
    _fields_ = [("sid", ct.c_void_p), ("attributes", wt.DWORD)]


class TokenGroups(ct.Structure):
    _fields_ = [("count", wt.DWORD), ("group", SidAndAttributes)]


def checked(success):
    if not success:
        raise ct.WinError(ct.get_last_error())


def read_sid(token, kind, logon_group=False):
    length = wt.DWORD()
    token_info(token, kind, None, 0, ct.byref(length))
    buf = ct.create_string_buffer(length.value)
    checked(token_info(token, kind, buf, len(buf), ct.byref(length)))
    if logon_group:
        groups = TokenGroups.from_buffer(buf)
        assert groups.count == 1, groups.count
        sid = groups.group.sid
    else:
        sid = SidAndAttributes.from_buffer(buf).sid
    text = wt.LPWSTR()
    checked(string_sid(sid, ct.byref(text)))
    try:
        return text.value
    finally:
        local_free(ct.cast(text, ct.c_void_p))


def endpoint(build: str, *, ssh_share=False) -> str:
    token = wt.HANDLE()
    checked(open_token(win.GetCurrentProcess(), 0x0008, ct.byref(token)))  # TOKEN_QUERY
    try:
        identity = [read_sid(token, 1), read_sid(token, 28, logon_group=True), read_sid(token, 25)]
    finally:
        win.CloseHandle(token.value)
    if ssh_share:
        identity.pop(1)  # Shared sessions span logons of the same user.
    scope = hashlib.sha256("\0".join(identity).encode("utf-8")).hexdigest()
    prefix = "laztty-session-ssh" if ssh_share else "laztty-session"
    return rf"\\.\pipe\{prefix}-{build}-{scope}"


def complete_io(overlapped, error, deadline: float) -> int:
    if error == win.ERROR_IO_PENDING:
        remaining = max(0, math.ceil((deadline - time.monotonic()) * 1000))
        try:
            status = win.WaitForSingleObject(overlapped.event, remaining)
            if status != win.WAIT_OBJECT_0:
                raise TimeoutError(f"session pipe I/O did not finish (wait={status})")
        except BaseException:
            overlapped.cancel()
            raise
    count, error = overlapped.GetOverlappedResult(True)
    if error:
        raise ct.WinError(error)
    return count


class Wire:
    def __init__(self, pipe: str, allowed: set[int]):
        self.handle = None
        self.binary = self.window = False
        self.last = None
        deadline = time.monotonic() + TIMEOUT
        while True:
            try:
                self.handle = win.CreateFile(
                    pipe, win.GENERIC_READ | win.GENERIC_WRITE, 0, 0, win.OPEN_EXISTING,
                    win.FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, 0,
                )
                break
            except OSError as error:
                if error.winerror not in {2, win.ERROR_PIPE_BUSY} or time.monotonic() >= deadline:
                    raise
                time.sleep(POLL_INTERVAL)
        try:
            pid = wt.ULONG()
            checked(pipe_server_pid(self.handle, ct.byref(pid)))
            self.pid = pid.value
            if self.pid not in allowed:
                raise RuntimeError(f"refusing to use a pipe owned by unexpected PID {self.pid}")
        except BaseException:
            self.close()
            raise

    def close(self):
        if self.handle is not None:
            win.CloseHandle(self.handle)
            self.handle = None

    def read_exact(self, length: int, deadline: float) -> bytes:
        result = bytearray()
        while len(result) < length:
            overlapped, error = win.ReadFile(
                self.handle, min(length - len(result), 64 << 10), overlapped=True,
            )
            if complete_io(overlapped, error, deadline) == 0:
                raise EOFError("session pipe closed during frame")
            result.extend(overlapped.getbuffer())
        return bytes(result)

    def send(self, request, *, fragments=False, deadline=None):
        deadline = time.monotonic() + TIMEOUT if deadline is None else deadline
        message = encode_request(request, self.binary)
        parts = (message[:2], message[2:7], message[7:]) if fragments else (message,)
        for part in parts:
            off = 0
            while off < len(part):
                overlapped, error = win.WriteFile(self.handle, part[off:], overlapped=True)
                count = complete_io(overlapped, error, deadline)
                if count == 0:
                    raise EOFError("session pipe closed during write")
                off += count

    def receive(self, deadline):
        def read(size):
            return self.read_exact(size, deadline)
        return window_view(read) if self.window else receive(read, self.binary)

    def exchange(self, request, *, fragments=False, deadline=None):
        deadline = time.monotonic() + TIMEOUT if deadline is None else deadline
        self.send(request, fragments=fragments, deadline=deadline)
        return self.receive(deadline)

    def handshake(self, build: str):
        reply = self.exchange({"Hello": {"version": VERSION, "build": build}}, fragments=True)
        hello = check_hello(reply, build, self.pid, host_desktop=True)
        self.binary = True
        return hello

    def ok(self, request):
        reply = self.exchange(request)
        if isinstance(request, dict) and "Create" in request:
            # Never include launch.env or an echoed request in failure reports.
            assert reply == "Ok", f"session creation failed: {reply}"
            return
        assert reply == "Ok", (request, reply)
        if request == "StartWindow":
            self.window = True

    def command(self, command, *, layout=None, expected_error=None):
        if layout is None and self.last is not None:
            layout = self.last["layout_revision"]
        request = {"Command": {"layout": layout, "command": command}}
        self.send(request)
        if expected_error:
            reply = self.view_reply()
            assert expected_error in (reply.get("notice") or ""), reply

    def view_reply(self, deadline=None):
        if not self.window:
            self.ok("StartWindow")
        return self.exchange(RESYNC, deadline=deadline)

    def snapshot(self, deadline=None):
        reply = self.view_reply(deadline)
        assert not reply.get("notice"), reply
        self.last = reply["view"]["Snapshot"]
        return self.last


def require_error(reply, contains=None):
    error = reply.get("Error") if isinstance(reply, dict) else None
    assert error and (contains is None or contains in error), reply


def disconnects(call: Callable):
    try:
        result = call()
    except EOFError:
        return
    except OSError as error:
        if error.winerror in PIPE_DISCONNECTS:
            return
        raise
    raise AssertionError(f"pipe was still connected: {result!r}")


def sha256(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def isolated_distribution(binary: Path, folder: Path):
    # The SHA-256 of the exe participates in discovery. Give the private unsigned
    # test copy a fresh PE overlay so it cannot share a production server.
    with binary.open("rb") as file:
        assert file.read(2) == b"MZ", "expected a Windows program"
        file.seek(0x3C)
        pe_offset, = HEADER.unpack(file.read(HEADER.size))
        file.seek(pe_offset)
        assert file.read(4) == b"PE\0\0", "expected a valid PE header"
        optional = pe_offset + 24
        file.seek(optional)
        magic, = struct.unpack("<H", file.read(2))
        assert magic in (0x10B, 0x20B), "unsupported PE optional header"
        file.seek(optional + (96 if magic == 0x10B else 112) + 4 * 8)
        assert file.read(8) == b"\0" * 8, "use an unsigned test distribution"
    for name in ("conpty.dll", "OpenConsole.exe"):
        shutil.copy2(binary.with_name(name), folder / name)
    private = folder / "laztty.exe"
    shutil.copy2(binary, private)
    with private.open("ab") as file:
        file.write(b"\0laztty-session-wire-test\0" + secrets.token_bytes(32))
    assert sha256(private) != sha256(binary), "private server requires a distinct executable hash"
    return private


def fixture_argv(label: str, folder: Path):
    return [sys._base_executable, "-u", str(SCRIPT), "--fixture", label, str(folder)]


def text_sizing_probe():
    """Report the replies received by the real console client."""
    get_handle = bind(KERNEL, "GetStdHandle", wt.HANDLE, wt.DWORD)
    get_mode = bind(KERNEL, "GetConsoleMode", wt.BOOL, wt.HANDLE, ct.POINTER(wt.DWORD))
    set_mode = bind(KERNEL, "SetConsoleMode", wt.BOOL, wt.HANDLE, wt.DWORD)
    read = bind(KERNEL, "ReadConsoleW", wt.BOOL, wt.HANDLE, ct.c_void_p,
                wt.DWORD, ct.POINTER(wt.DWORD), ct.c_void_p)
    write = bind(KERNEL, "WriteConsoleW", wt.BOOL, wt.HANDLE, wt.LPCWSTR,
                 wt.DWORD, ct.POINTER(wt.DWORD), ct.c_void_p)
    stdin, stdout = get_handle(-10), get_handle(-11)
    input_mode, output_mode = wt.DWORD(), wt.DWORD()
    checked(get_mode(stdin, ct.byref(input_mode)))
    checked(get_mode(stdout, ct.byref(output_mode)))
    count = wt.DWORD()

    def send(text):
        checked(write(stdout, text, len(text), ct.byref(count), None))
        assert count.value == len(text)

    checked(set_mode(stdin, 0x200))  # ENABLE_VIRTUAL_TERMINAL_INPUT
    try:
        checked(set_mode(stdout, output_mode.value | 5))  # processed VT output
        replies = []
        buffer = ct.create_unicode_buffer(2)
        for request in (
            "\x1b[2J\x1b[H\x1b[6n",
            "\x1b]66;w=2; \x07\x1b[6n",
            "\x1b]66;s=2; \x1b\\\x1b[6n",
            "\x1b[4;1H\x1b]66;w=2:c=1; \x07\x1b[6n",
        ):
            send(request)
            reply = ""
            for _ in range(32):
                checked(read(stdin, buffer, 1, ct.byref(count), None))
                assert count.value == 1
                reply += buffer[0]
                if reply.endswith("R"):
                    break
            assert re.fullmatch(r"\x1b\[\d+;\d+R", reply), reply
            replies.append(reply[2:-1])
        send("\x1b[6;1H\x1b]66;s=2:w=2;XY\x07"
             "\x1b[9;1HWOSC66 " + " ".join(replies) + " !")
    finally:
        checked(set_mode(stdout, output_mode))
        checked(set_mode(stdin, input_mode))


def fixture(label: str, folder: Path):
    def exit_gate():
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            if (folder / f"exit-{label}").exists():
                print(f"WEXIT {label}", flush=True)
                os._exit(0)
            time.sleep(POLL_INTERVAL)
        os._exit(124)

    threading.Thread(target=exit_gate, daemon=True).start()
    pid = os.getpid()
    tag = base64.b64encode(label.encode()).decode()
    if label == "A":
        # Windows os.environ normalizes keys to uppercase. Only emit flags.
        present = "OSC7577_TOKEN" in os.environ
        control = os.environ.get("OSC7577_TOKEN_EXTRA") == "control"
        print(f"WENV token={int(present)} control={int(control)} !")
    print(f"\x1b]1337;SetUserVar=fixture={tag}\x07"
          "\x1b]133;A\x07> \x1b]133;B\x07fixture\r\n"
          "\x1b]133;C\x07semantic-output\r\n"
          "\x1b]133;D;7\x07\x1b]133;A\x07> \x1b]133;B\x07", flush=True)
    print("\x1b]9;4;1;42\x07", end="")
    print(f"WREADY {label} {pid} !", flush=True)
    for line in sys.stdin:
        parts = line.strip().split()
        if parts == ["cli-context"]:
            result = subprocess.run([os.environ["LAZTTY_EXE"], "session", "panes"],
                                    capture_output=True, encoding="utf-8", timeout=TIMEOUT)
            proof = folder / f"context-{label}.json"
            temporary = proof.with_suffix(".tmp")
            temporary.write_text(json.dumps({"scope": os.environ["LAZTTY_SESSION_SCOPE"],
                                             "pane": os.environ["LAZTTY_PANE_ID"],
                                             "session": os.environ["LAZTTY_SESSION"],
                                             "id": os.environ["LAZTTY_SESSION_ID"],
                                             "exit": result.returncode, "stdout": result.stdout,
                                             "stderr": result.stderr}), encoding="utf-8")
            temporary.rename(proof)
            continue
        if parts == ["text-sizing"]:
            text_sizing_probe()
            continue
        if parts == ["resume-frames"]:
            # The marker cannot be produced by input echo. An OSC body or
            # terminator leaking to cells breaks this contiguous line.
            print("\r\nW7577<\x1b]7577;?\x07"
                  "\x1b]7577;pid=1:time=1:argv=d2lyZS1vbmx5:mac=" + "0" * 64 + "\x1b\\"
                  "\x1b]7577;" + "x" * 8193 + "\x07>READY !", flush=True)
            continue
        if parts == ["repeat-shell-events"]:
            sequence = "\x1b]1337;SetUserVar=repeat=c2FtZQ==\x07"
            noise = "\x1b]1337;SetUserVar=noise=c2FtZQ==\x07"
            command = "\x1b]133;A\x07\x1b]133;C\x07\x1b]133;D;7\x07"
            cancelled = "\x1b]133;A\x07\x1b]133;D;0\x07"
            print(noise * 300 + (sequence + command) * 2 + cancelled + "WOSC READY !", flush=True)
            continue
        if parts == ["history"]:
            history = "".join(f"WLOG {label} {index:03d}\n" for index in range(96))
            print(f"\x1b]9;4;0\x07{history}WVIEWPORT {label} {pid} !", flush=True)
            continue
        if len(parts) == 2 and parts[0] == "clipboard":
            text = f"{label} {parts[1]} 日本語"
            payload = base64.b64encode(text.encode()).decode()
            print(f"\x1b]52;c;{payload}\x07WCLIPBOARD {label} {parts[1]} !", flush=True)
            continue
        if len(parts) != 4 or parts[0] != "measure":
            continue
        _, mark, cols, rows = parts
        expected = (int(cols), int(rows))
        deadline = time.monotonic() + 7
        while True:
            size = os.get_terminal_size(sys.stdout.fileno())
            if size == expected or time.monotonic() >= deadline:
                break
            time.sleep(POLL_INTERVAL)
        print(f"WMEASURE {label} {pid} {mark} {size.columns} {size.lines} !", flush=True)


def wait_until(fetch, valid, label):
    deadline = time.monotonic() + TIMEOUT
    while True:
        value = fetch(deadline)
        if valid(value):
            return value
        if time.monotonic() >= deadline:
            raise TimeoutError(label)
        time.sleep(POLL_INTERVAL)


def snapshot_until(wire, predicate, label):
    try:
        return wait_until(wire.snapshot, predicate, label)
    except TimeoutError as error:
        raise TimeoutError(f"{label}: {snapshot_summary(wire.last)}") from error


def contains_line(snapshot, pane, text):
    return any(item["id"] == pane and text in frame_lines(item) for item in snapshot["panes"])


def window_snapshot(wire, copies, deadline=None):
    deadline = time.monotonic() + TIMEOUT if deadline is None else deadline
    wire.send(RESYNC, deadline=deadline)
    while True:
        reply = wire.receive(deadline)
        assert not reply.get("notice"), reply
        if copy := reply.get("clipboard"):
            copies.append(copy)
        if view := reply.get("view"):
            assert isinstance(view, dict) and "Snapshot" in view, reply
            wire.last = view["Snapshot"]
            return wire.last


def snapshot_summary(snapshot):
    if snapshot is None:
        return None
    return {
        **{key: value for key, value in snapshot.items() if key != "panes"},
        "panes": [
            {"id": pane["id"], "rect": pane["rect"], "lines": [ln for ln in frame_lines(pane) if ln]}
            for pane in snapshot["panes"]
        ],
    }


def find_ready(snapshot, label):
    for pane in snapshot["panes"]:
        for line in frame_lines(pane):
            if line.startswith(f"WREADY {label} ") and line.endswith(" !"):
                return pane, line
    return None


def ready(wire, label):
    snapshot = snapshot_until(wire, lambda snap: find_ready(snap, label), f"ready {label}")
    pane, line = find_ready(snapshot, label)
    return pane["id"], int(line.split()[2])


def write_line(wire, pane, text):
    wire.command({"Input": {"pane": pane, "input": {"Text": text}}})
    modifiers = {"shift": False, "alt": False, "ctrl": False}
    wire.command({"Input": {"pane": pane, "input": {"Key": ["Enter", modifiers]}}})


def measure(wire, pane, label, pid, mark):
    snapshot = wire.snapshot()
    placement = next(entry for entry in snapshot["panes"] if entry["id"] == pane)
    _, _, cols, rows = placement["rect"]
    write_line(wire, pane, f"measure {mark} {cols} {rows}")
    marker = f"WMEASURE {label} {pid} {mark} {cols} {rows} !"
    snapshot_until(wire, lambda view: contains_line(view, pane, marker), marker)
    return [cols, rows]


def launch(folder, label):
    argv = fixture_argv(label, folder)
    required = {"SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "PATH", "PATHEXT", "TEMP", "TMP", "USERPROFILE"}
    env = [[key, value] for key, value in os.environ.items() if key.upper() in required]
    if label == "A":
        env.extend([["Osc7577_ToKeN", "Aa" + secrets.token_hex(15)], ["OSC7577_TOKEN_EXTRA", "control"]])
    return {"argv": argv, "default_command": argv, "cwd": str(folder), "env": env,
            "grid": START_GRID, "cell_px": CELL_PX, "color": "Auto"}


def sessions(wire, deadline=None):
    return wire.exchange("List", deadline=deadline)["Sessions"]


def wait_exit(handle):
    assert win.WaitForSingleObject(handle, int(TIMEOUT * 1000)) == win.WAIT_OBJECT_0, "PTY child did not exit"
    return win.GetExitCodeProcess(handle)


def remember_child(stack, pid):
    handle = win.OpenProcess(win.SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    stack.callback(win.CloseHandle, handle)
    return handle


def require_grid(wire, grid):
    return snapshot_until(wire, lambda view: view["grid"] == grid, f"grid {grid}")


def require_focus(wire, pane):
    assert wire.snapshot()["active"] == pane, snapshot_summary(wire.last)


def resize(wire, grid):
    wire.command({"Resize": {"grid": grid, "cell_px": CELL_PX}})


def start_control(binary, working, name):
    return subprocess.Popen(
        [binary, "session", "control", name, "--stdio"], cwd=working,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8",
    )


def check_control_cli(binary, working, submit, admin, stack):
    name = "mux-cli"
    caller_cwd = working / "cli invocation"
    caller_cwd.mkdir()

    def cli(*args):
        return subprocess.run(
            [binary, "session", *args], cwd=caller_cwd, stdin=subprocess.DEVNULL,
            capture_output=True, encoding="utf-8", timeout=TIMEOUT,
        )

    def cli_json(*args):
        result = cli(*args)
        assert result.returncode == 0, (args, result.returncode, result.stdout, result.stderr)
        return json.loads(result.stdout)

    for help_args in ((), ("--help",), ("new", "--help"), ("attach", "--help"), ("list", "--help")):
        helped = cli(*help_args)
        assert helped.returncode == 0 and helped.stdout and not helped.stderr, (help_args, helped)
    attach_help = cli("attach", "--help").stdout
    assert "--via-ssh" in attach_help and "--ssh-share" in attach_help and "--cwd" not in attach_help, attach_help
    for invalid_args in (
        ("unknown",),
        ("attach", name, "--via-ssh", "desktop", "--ssh-share"),
        ("attach", name, "--ssh", "desktop", "--ssh-share"),
        ("attach", name, "--cwd", "."),
        ("attach", name, "--", "cmd.exe"),
        ("list", "--via-ssh=-invalid"),
        ("list", "--via-ssh", "a", "--via-ssh", "b"),
        ("new", name, "--ssh", "user@host"),
    ):
        invalid = cli(*invalid_args)
        assert invalid.returncode == 2 and not invalid.stdout and invalid.stderr, (invalid_args, invalid)

    first = submit({"Create": {"name": name, "launch": launch(working, "CLI")}})
    second = submit({"Attach": {"name": name}})
    # A message-only window lets the regular distribution test check the wakeup
    # without a foreground window or a wall-clock latency assertion.
    hwnd_message = wt.HWND(-3)
    hwnd = create_window(0, "Static", None, 0, 0, 0, 0, 0, hwnd_message, None, None, None)
    checked(hwnd)
    stack.callback(destroy_window, hwnd)
    require_error(first.exchange({"WatchView": {"hwnd": 0}}), "update window")
    first.ok({"WatchView": {"hwnd": hwnd}})

    def update_posted():
        message = wt.MSG()
        return peek_message(ct.byref(message), hwnd, SESSION_CHANGED_MESSAGE, SESSION_CHANGED_MESSAGE, 1)

    require_error(first.exchange({"WatchShellEvents": {"user_vars": ["bad;name"]}}), "invalid user variable name")
    for attachment in (first, second):
        attachment.ok({"WatchShellEvents": {"user_vars": ["repeat"], "command_finished": True}})
    a, cli_pid = ready(first, "CLI")
    assert name in cli_json("list")
    initial, = cli_json("panes", name)
    assert initial["pane_id"] == a and initial["rect"] == [0, 0, *START_GRID], initial
    assert Path(initial["cwd"]).samefile(working), initial
    assert Path(initial["program"]).samefile(sys._base_executable), initial

    write_line(first, a, "cli-context")
    proof_path = working / "context-CLI.json"
    proof = wait_until(lambda _: json.loads(proof_path.read_text(encoding="utf-8")) if proof_path.exists() else None,
                       lambda value: value is not None, "current-pane CLI")
    assert proof["scope"] == "logon" and proof["pane"] == str(a) and proof["session"] == name, proof
    assert proof["exit"] == 0 and json.loads(proof["stdout"]) == [initial], proof
    assert cli_json("panes", name, "--session-id", proof["id"]) == [initial]
    assert cli("panes", name, "--session-id", "stale").returncode == 1
    # No view is focused yet; a non-action reports false, not a guessed target.
    assert cli_json("focus", name, "--pane-id", str(a), "--right") == {"result": "focused", "moved": False}

    split_cwd = caller_cwd / "pane 日本語"
    split_cwd.mkdir()
    split = cli_json("split", name, "--pane-id", str(a), "--right", "--cwd", split_cwd.name,
                     "--", *fixture_argv("CLI-split", working))
    b, _ = ready(first, "CLI-split")
    assert split == {"result": "created", "tab_id": initial["tab_id"], "pane_id": b} and a != b, split
    tab = cli_json("new-tab", name, "--", *fixture_argv("CLI-tab", working))
    assert tab["result"] == "created" and tab["tab_id"] != initial["tab_id"], tab
    for attached in (first, second):
        require_focus(attached, a)
        assert attached.last["tab"] == 0 and attached.last["tabs"] == 2, snapshot_summary(attached.last)

    assert cli_json("resize", name, "--pane-id", str(a), "--right", "--cells", "1") == {
        "result": "resized", "resized": True,
    }
    assert cli_json("resize", name, "--pane-id", str(a), "--left", "--cells", "1") == {
        "result": "resized", "resized": True,
    }

    missing = (1 << 64) - 1
    rejected = cli("split", name, "--pane-id", str(missing), "--left")
    assert rejected.returncode == 1 and not rejected.stdout, rejected
    assert f"pane {missing}" in rejected.stderr, rejected

    panes = cli_json("panes", name)
    by_id = {pane["pane_id"]: pane for pane in panes}
    assert len(panes) == 3 and by_id.keys() == {a, b, tab["pane_id"]}, panes
    assert Path(by_id[b]["cwd"]).samefile(split_cwd), by_id[b]
    assert by_id[b]["rect"][0] > by_id[a]["rect"][0], panes
    assert by_id[tab["pane_id"]]["tab_id"] == tab["tab_id"], panes

    stale = subprocess.run(
        [binary, "session", "control", name, "--stdio", "--session-id", "stale"],
        cwd=working, input='{"op":"panes"}\n', capture_output=True, encoding="utf-8", timeout=TIMEOUT,
    )
    assert stale.returncode == 0 and "has been replaced" in json.loads(stale.stdout)["error"], stale
    first.command({"Input": {"pane": a, "input": {"Focus": True}}})

    # Unregistered names cannot crowd out repeated notifications for a registered name.
    first.command({"Input": {"pane": a, "input": {"Text": "repeat-shell-events"}}})
    modifiers = {"shift": False, "alt": False, "ctrl": False}
    first.command({"Input": {"pane": a, "input": {"Key": ["Enter", modifiers]}}})
    events = []

    def collected(snapshot):
        events.extend(snapshot.get("shell_events", []))
        return len(events) >= 4 and any("WOSC READY !" in line for item in snapshot["panes"]
                                          if item["id"] == a for line in frame_lines(item))

    snapshot_until(first, collected, "ordered command and user variable notifications")
    assert events == [
        {"pane_id": a, "kind": "user_var_set", "name": "repeat", "value": "same"},
        {"pane_id": a, "kind": "command_finished", "exit_code": 7},
    ] * 2, events
    assert not first.snapshot().get("shell_events"), "poll must not replay consumed events"
    assert not second.snapshot().get("shell_events"), "OSC must target the focused attachment"
    denied_source = {"PaneCommand": {"pane_id": a, "command": {"FocusDirection": "Right"}}}
    second.send(denied_source)
    require_focus(second, a)

    # Control must target the intended pane even when another tab is selected.
    assert cli_json("send-text", name, "--pane-id", str(a), "--text", "history\r") == {"result": "sent"}
    snapshot_until(first, lambda snap: contains_line(snap, a, f"WVIEWPORT CLI {cli_pid} !"), "CLI input delivery")
    content = cli_json("get-text", name, "--pane-id", str(a), "--lines", "128")
    assert content["result"] == "text" and "WVIEWPORT CLI" in content["text"], content
    assert "WLOG CLI 000" in content["text"], content
    assert cli_json("get-text", name, "--pane-id", str(b))["result"] == "text"
    assert cli_json("clear-scrollback", name, "--pane-id", str(a)) == {"result": "cleared"}
    cleared = cli_json("get-text", name, "--pane-id", str(a), "--lines", "128")
    # The old marker is outside the live screen after 96 lines.
    assert "WLOG CLI 000" not in cleared["text"], cleared
    assert cli_json("activate-tab", name, "--pane-id", str(a), "--tab-id", str(tab["tab_id"])) == {
        "result": "activated", "moved": True,
    }
    require_focus(first, tab["pane_id"])
    require_focus(second, a)
    assert cli_json("activate-tab", name, "--pane-id", str(tab["pane_id"]), "--offset=-1") == {
        "result": "activated", "moved": True,
    }
    require_focus(first, a)

    with ThreadPoolExecutor(max_workers=1) as reader, start_control(binary, working, name) as bridge:
        def exchange(operation):
            bridge.stdin.write(json.dumps(operation) + "\n")
            bridge.stdin.flush()
            try:
                line = reader.submit(bridge.stdout.readline).result(TIMEOUT)
            except TimeoutError as error:
                raise TimeoutError(f"stdio reply for {operation!r}") from error
            assert line.endswith("\n"), (operation, line, bridge.poll())
            return json.loads(line)

        try:
            assert exchange({"op": "panes"}) == {"result": "panes", "panes": panes}
            error = exchange({"op": "focus", "pane_id": missing, "direction": "Right"})
            assert f"pane {missing}" in error.get("error", ""), error
            move_right = {"op": "focus", "pane_id": a, "direction": "Right"}
            move_left = {"op": "focus", "pane_id": b, "direction": "Left"}
            while update_posted():  # Discard setup notifications before testing focus delivery.
                pass
            second.command({"Input": {"pane": a, "input": {"Focus": True}}})
            second.snapshot()  # The input channel has no per-command acknowledgement.
            assert exchange(move_right) == {"result": "focused", "moved": False}
            assert not update_posted(), "a refusal should not trigger a GUI wake"
            second.command({"Input": {"pane": a, "input": {"Focus": False}}})
            second.snapshot()  # The input channel has no per-command acknowledgement.
            assert exchange(move_right) == {
                "result": "focused", "moved": True,
            }
            assert update_posted(), "focus should wake the attached GUI before the caller receives its response"
            assert exchange(move_left) == {"result": "focused", "moved": True}
            assert not update_posted(), "changes before the next poll share one wake"
            require_focus(first, a)
            assert exchange(move_right) == {"result": "focused", "moved": True}
            assert update_posted(), "poll arms the next wake"
            require_focus(first, b)
            require_focus(second, a)
            assert exchange({"op": "focus", "pane_id": b, "direction": "Right"}) == {
                "result": "focused", "moved": False,
            }
            assert exchange(move_left) == {
                "result": "focused", "moved": True,
            }
            require_focus(first, a)
            first.send(denied_source)
            require_focus(first, b)
            assert exchange({"op": "resize", "pane_id": a, "direction": "Right", "cells": 3}) == {
                "result": "resized", "resized": True,
            }
            require_focus(first, b)
            require_focus(second, a)
            before = by_id[b]["rect"][0]
            after = next(pane["rect"][0] for pane in first.last["panes"] if pane["id"] == b)
            assert after == before + 3, (before, after)

            # Exercise the added operations through the same live JSONL
            # client too. The existing single-shot checks above remain.
            assert exchange({"op": "activate-tab", "pane_id": b, "tab_id": initial["tab_id"]}) == {
                "result": "activated", "moved": False,
            }
            require_focus(first, b)
            require_focus(second, a)
            assert exchange({"op": "activate-tab-relative", "pane_id": b, "offset": 1}) == {
                "result": "activated", "moved": True,
            }
            require_focus(first, tab["pane_id"])
            require_focus(second, a)
            assert exchange({"op": "activate-tab-relative", "pane_id": tab["pane_id"], "offset": -1}) == {
                "result": "activated", "moved": True,
            }
            require_focus(first, b)
            assert exchange({"op": "send-text", "pane_id": a, "text": "history\r"}) == {"result": "sent"}
            text = wait_until(lambda _: exchange({"op": "get-text", "pane_id": a, "lines": 128}),
                              lambda reply: "WLOG CLI 000" in reply.get("text", ""), "JSONL terminal text")
            assert text["result"] == "text", text
            assert exchange({"op": "clear-scrollback", "pane_id": a}) == {"result": "cleared"}
            assert "WLOG CLI 000" not in exchange({"op": "get-text", "pane_id": a, "lines": 128})["text"]

            first.close()
            second.close()
            detached = exchange({"op": "new-tab", "cwd": caller_cwd.name,
                                 "argv": fixture_argv("CLI-detached", working)})
            assert detached["result"] == "created" and detached["tab_id"] not in {
                initial["tab_id"], tab["tab_id"],
            }, detached
            detached_panes = {pane["pane_id"]: pane for pane in exchange({"op": "panes"})["panes"]}
            assert detached_panes.keys() == {a, b, tab["pane_id"], detached["pane_id"]}, detached_panes
            assert Path(detached_panes[detached["pane_id"]]["cwd"]).samefile(caller_cwd)
            assert exchange({"op": "close-pane", "pane_id": b}) == {
                "result": "closed", "session_ended": False,
            }
            assert b not in {item["pane_id"] for item in exchange({"op": "panes"})["panes"]}
            assert exchange({"op": "close-tab", "pane_id": tab["pane_id"]}) == {
                "result": "closed", "session_ended": False,
            }
            bridge.stdin.close()
            assert bridge.wait(TIMEOUT) == 0, bridge.stderr.read()
            assert not bridge.stdout.read(), "extra reply on EOF"
        finally:
            if bridge.poll() is None:
                bridge.kill()
            bridge.wait(TIMEOUT)

    # Finish the detached layout through the single-shot commands, including the last pane.
    assert cli_json("close-tab", name, "--pane-id", str(detached["pane_id"]), "--yes") == {
        "result": "closed", "session_ended": False,
    }
    assert cli_json("close-pane", name, "--pane-id", str(a), "--yes") == {
        "result": "closed", "session_ended": True,
    }
    assert name not in cli_json("list")
    return {"split": split, "new_tab": tab, "detached_tab": detached,
            "divider": [before, after], "stdio_pid": bridge.pid}


def run_checks(binary: Path, working: Path, report: dict):
    from webview_test_artifacts import fingerprint_bundle, verify_loaded_bundle

    private = isolated_distribution(binary, working)
    bundle = fingerprint_bundle(private.parent)
    build = bundle["laztty.exe"]["sha256"]
    pipe = endpoint(build)
    report.update(
        source_sha256=sha256(binary),
        isolated_sha256=build,
        isolated_bundle=bundle,
        events=[],
    )
    all_wires = []
    procs = []
    logs = {}

    def start():
        log = working / f"server-{secrets.token_hex(4)}.log"
        with log.open("wb") as file:
            process = subprocess.Popen(
                [private, "__session-server"], cwd=working, stdin=subprocess.DEVNULL,
                stdout=file, stderr=subprocess.STDOUT, close_fds=True,
                creationflags=subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP,
            )
        procs.append(process)
        logs[process.pid] = str(log)
        return process

    def open_wire(allowed=None, *, negotiate=True):
        pids = {process.pid for process in procs if process.poll() is None} if allowed is None else allowed
        wire = Wire(pipe, pids)
        all_wires.append(wire)
        if negotiate:
            wire.hello = wire.handshake(build)
        return wire

    def submit(request):
        wire = open_wire()
        wire.ok(request)
        return wire

    def record(event, **details):
        report["events"].append({"event": event, **details})

    try:
        with ExitStack() as stack:
            with ThreadPoolExecutor(max_workers=2) as pool:
                contenders = list(pool.map(lambda _: start(), range(2)))
                primary = pool.submit(submit, {"Create": {"name": "main", "launch": launch(working, "A")}})
                natural = pool.submit(submit, {"Create": {"name": "natural", "launch": launch(working, "N")}})
                first, retiring = primary.result(), natural.result()
            admin = open_wire()
            assert first.hello == retiring.hello == admin.hello
            assert sessions(admin) == ["main", "natural"]
            server = next(process for process in contenders if process.pid == admin.pid)
            other = next(process for process in contenders if process.pid != admin.pid)
            assert other.wait(TIMEOUT) == 0, "concurrent server did not yield to the winning endpoint"
            record("concurrent server starts and create clients", **admin.hello)

            for version, wrong_build in [(VERSION - 1, build), (VERSION + 1, build), (VERSION, "0" * 64)]:
                refused = open_wire({server.pid}, negotiate=False)
                require_error(refused.exchange({"Hello": {"version": version, "build": wrong_build}}),
                              "incompatible")
                disconnects(lambda: refused.exchange("List"))
                refused.close()
            unregistered = open_wire({server.pid}, negotiate=False)
            require_error(unregistered.exchange("List"), "handshake required")
            disconnects(lambda: unregistered.exchange("List"))
            unregistered.close()
            assert sessions(admin) == ["main", "natural"]
            record("wire version and build rejected independently; Hello required")

            a, a_pid = ready(first, "A")
            a_process = remember_child(stack, a_pid)
            assert contains_line(first.last, a, "WENV token=0 control=1 !"), "unexpected ConPTY environment"
            record("local ConPTY child excludes the wire resume token and keeps a similarly named variable")
            report["loaded_bundle"] = verify_loaded_bundle(server.pid, bundle)
            _, n_pid = ready(retiring, "N")
            n_process = remember_child(stack, n_pid)
            with ThreadPoolExecutor(max_workers=2) as pool:
                attachments = list(pool.map(lambda _: submit({"Attach": {"name": "main"}}), range(2)))
            second, third = attachments
            assert second.hello == third.hello == admin.hello
            require_focus(second, a)
            require_focus(third, a)
            for client in (first, second, third):
                snap = client.snapshot()
                pane = next(p for p in snap["panes"] if p["id"] == a)
                frame = pane["frame"]
                lines = frame_lines(pane)
                assert dict(frame.get("user_vars", [])) == {"fixture": "A"}, snapshot_summary(snap)
                progress = {"state": "Normal", "percent": 42}
                assert frame.get("progress") == progress, frame.get("progress")
                assert snap["labels"][snap["tab"]].get("progress") == progress
                client.send({"Command": {"layout": snap["layout_revision"],
                    "command": {"CopyOutput": {
                        "pane": a, "col": 2, "row": lines.index("semantic-output"),
                        "scroll_offset": frame["scroll_offset"],
                        "screen_revision": pane["screen_revision"],
                    }}}})
                reply = client.view_reply()
                assert not reply.get("notice") and reply.get("copied") == "semantic-output", reply
            record("ConPTY progress, output copy and user variables retained on attach")

            write_line(first, a, "text-sizing")
            sizing_marker = "WOSC66 1;1 1;3 1;5 4;2 !"
            sized = snapshot_until(first, lambda snap: contains_line(snap, a, sizing_marker),
                                   "the ConPTY child received all four OSC 66 cursor reports")
            def sized_pane(snapshot):
                return next(p for p in snapshot["panes"] if p["id"] == a)["frame"].get("sized_text", [])
            xy = next(block for block in sized_pane(sized) if block["text"] == "XY")
            assert xy["origin"] == [0, 5] and xy["size"] == [4, 2], xy
            assert xy["clips"] == [{"offset": [0, 0], "size": [4, 1]},
                                   {"offset": [0, 1], "size": [4, 1]}], xy
            for client in (second, third):
                attached = snapshot_until(client, lambda snap: contains_line(snap, a, sizing_marker),
                                          "attached client received the sized-text frame")
                assert sized_pane(attached) == sized_pane(sized)
            record("OSC 66 width, scale and partial sizing through bundled ConPTY and attach")

            write_line(first, a, "resume-frames")
            for client in (first, second, third):
                snap = snapshot_until(client, lambda s: contains_line(s, a, "W7577<>READY !"),
                                      "OSC 7577 followed by visible text")
                for item in snap["panes"]:
                    text = "".join(frame_lines(item))
                    assert "d2lyZS1vbmx5" not in text and ":mac=" not in text, "OSC 7577 in cells"
                serialized = json.dumps(
                    snap,
                    default=lambda v: v.decode("latin1") if isinstance(v, (bytes, bytearray)) else str(v),
                )
                assert "d2lyZS1vbmx5" not in serialized, "OSC 7577 in snapshot metadata"
            record("OSC 7577 BEL, ST and overlong output stay out of three attached views")

            write_line(first, a, "history")
            bottom_marker = f"WVIEWPORT A {a_pid} !"
            bottom = snapshot_until(first, lambda snap: bottom_marker in frame_lines(snap["panes"][0]),
                                    "history output completed")
            assert bottom["panes"][0]["frame"].get("progress") is None
            assert bottom["labels"][bottom["tab"]].get("progress") is None
            first.send({"Scroll": {
                "layout": bottom["layout_revision"],
                "scroll": {"pane": a, "rows": 8.0, "shift": True, "serial": 1},
            }})
            history = first.snapshot()
            assert history["scroll_ack"] == {"serial": 1, "moved": True}, history["scroll_ack"]
            assert history["panes"][0]["frame"]["scroll_offset"] > 0
            assert bottom_marker not in frame_lines(history["panes"][0])
            live = second.snapshot()["panes"][0]
            assert live["frame"]["scroll_offset"] == 0
            assert bottom_marker in frame_lines(live)
            record("a second attachment stays at the bottom while the first reads history")
            stale = first.last["layout_revision"]
            split_cwd = working / "pane-b"
            split_cwd.mkdir()
            first.command({"Open": {"split": "Right", "argv": fixture_argv("B", working), "cwd": str(split_cwd)}})
            b, b_pid = ready(first, "B")
            b_process = remember_child(stack, b_pid)
            assert a != b
            require_focus(first, b)
            require_focus(second, a)
            third.command({"FocusDirection": "Right"}, layout=stale, expected_error="layout has changed")
            require_focus(third, a)
            assert len(third.last["panes"]) == 2
            assert third.last["layout_revision"] != stale
            third.command({"FocusDirection": "Right"})
            require_focus(third, b)
            require_focus(second, a)
            for client, cwd in [(third, split_cwd), (second, working), (first, split_cwd)]:
                snap = client.snapshot()
                assert Path(snap["labels"][snap["tab"]]["directory"]).samefile(cwd), snapshot_summary(snap)
            record("concurrent attach, independent focus and tab labels, and stale layout rejected",
                   panes=[a, b], children=[a_pid, b_pid, n_pid])

            third.send({"WindowFocus": {"focused": True, "epoch": 1}})
            copies = []
            window_snapshot(third, copies)
            assert copies == []
            write_line(first, b, "clipboard focused")
            wait_until(lambda deadline: window_snapshot(third, copies, deadline),
                       lambda snap: copies and contains_line(snap, b, "WCLIPBOARD B focused !"),
                       "OSC 52 copy on the focused attachment")
            window_snapshot(third, copies)
            assert copies == [{"epoch": 1, "text": "B focused 日本語"}], copies
            third.send({"WindowFocus": {"focused": False, "epoch": 2}})
            window_snapshot(third, copies)
            third.close()
            write_line(first, b, "clipboard detached")
            snapshot_until(first, lambda snap: contains_line(snap, b, "WCLIPBOARD B detached !"),
                           "OSC 52 output while the GUI is detached")
            reopened = submit({"Attach": {"name": "main"}})
            reopened.ok("StartWindow")
            reopened.send({"WindowFocus": {"focused": True, "epoch": 1}})
            replay = []
            reattached = window_snapshot(reopened, replay)
            assert contains_line(reattached, b, "WCLIPBOARD B detached !")
            assert replay == [], replay
            reopened.close()
            record("OSC 52 delivered once to a focused view; detached writes were not replayed")

            resize(second, [96, 30])
            assert second.snapshot()["grid"] == START_GRID
            assert first.snapshot()["grid"] == START_GRID
            resize(first, [84, 26])
            require_grid(second, [84, 26])
            second.command("TakeSize")
            require_grid(first, [96, 30])
            resize(first, [88, 28])
            assert first.snapshot()["grid"] == [96, 30]
            assert second.snapshot()["grid"] == [96, 30]
            sizes = [measure(second, a, "A", a_pid, "1"), measure(first, b, "B", b_pid, "2")]
            second.close()
            require_grid(first, [88, 28])
            assert measure(first, b, "B", b_pid, "3")[1] == 28
            record("size ownership and PTY dimensions", split_sizes=sizes, reassigned_grid=[88, 28])

            first.close()
            retiring.close()
            for label in ("B", "N"):
                (working / f"exit-{label}").touch()
            assert wait_exit(b_process) == 0
            assert wait_exit(n_process) == 0
            wait_until(lambda deadline: sessions(admin, deadline), lambda names: names == ["main"],
                       "detached final exit disappears from session list")
            again = submit({"Attach": {"name": "main"}})
            snapshot = snapshot_until(again, lambda view: [pane["id"] for pane in view["panes"]] == [a],
                                      "detached split exit collapses the tree")
            assert snapshot["active"] == a
            assert measure(again, a, "A", a_pid, "4") == [88, 28]
            record("detached child exits reconcile pane tree and session list", survivor_pid=a_pid)

            admin.ok({"Close": {"name": "main"}})
            assert again.view_reply()["view"] == "Ended"
            assert sessions(admin) == []
            wait_exit(a_process)
            record("explicit close ends the attached view and its child")
            again.close()

            record("session CLI and persistent stdio control", **check_control_cli(private, working, submit, admin, stack))
            assert sessions(admin) == []

            drop_client = submit({"Create": {"name": "drop", "launch": launch(working, "D")}})
            _, drop_pid = ready(drop_client, "D")
            drop_process = remember_child(stack, drop_pid)
            assert server.pid == drop_client.pid and admin.hello["build"] == build
            with ThreadPoolExecutor(max_workers=1) as reader, start_control(private, working, "drop") as bridge:
                request = '{"op":"panes"}\n'
                try:
                    bridge.stdin.write(request)
                    bridge.stdin.flush()
                    line = reader.submit(bridge.stdout.readline).result(TIMEOUT)
                    assert json.loads(line)["result"] == "panes", line
                    server.kill()
                    server.wait(TIMEOUT)
                    stdout, stderr = bridge.communicate(input=request, timeout=TIMEOUT)
                    assert bridge.returncode and not stdout and "session" in stderr, (stdout, stderr)
                finally:
                    if bridge.poll() is None:
                        bridge.kill()
                    bridge.wait(TIMEOUT)
            disconnects(lambda: drop_client.exchange(RESYNC))
            restarted = start()
            after = open_wire({restarted.pid})
            assert after.hello["instance"] != admin.hello["instance"], (after.hello, admin.hello)
            assert sessions(after) == []
            require_error(after.exchange({"Attach": {"name": "drop"}}), "unavailable")
            child_already_exited = win.WaitForSingleObject(drop_process, 0) == win.WAIT_OBJECT_0
            (working / "exit-D").touch()
            wait_exit(drop_process)
            record("isolated server drop disconnects and a fresh instance has no old sessions",
                   child_exited_before_cleanup=child_already_exited, **after.hello)
    finally:
        for label in ("A", "B", "D", "N", "CLI", "CLI-split", "CLI-tab", "CLI-detached"):
            (working / f"exit-{label}").touch()
        for wire in all_wires:
            wire.close()
        for process in procs:
            if process.poll() is None:
                process.kill()
            process.wait(TIMEOUT)
        report["server_processes"] = [
            {"pid": process.pid, "exit_code": process.returncode, "log": logs[process.pid]} for process in procs
        ]
        report["last_snapshots"] = [
            snapshot_summary(wire.last) for wire in all_wires if wire.last is not None
        ]


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--binary", type=Path, help="unsigned bundled laztty.exe")
    args.add_argument("--out", type=Path, default=ROOT / "target/measurements/session-protocol")
    args.add_argument("--fixture", nargs=2, help=argparse.SUPPRESS)
    options = args.parse_args()
    if options.fixture:
        label, folder = options.fixture
        fixture(label, Path(folder))
        return
    if not options.binary:
        args.error("--binary is required")
    output = options.out.resolve()
    output.mkdir(parents=True, exist_ok=True)
    working = output / f"isolated-{secrets.token_hex(6)}"
    working.mkdir()
    # The image hash isolates the pipe, but the persisted name "main" is
    # shared between builds. Give this run's server and CLIs their own store.
    local = working / "LOCALAPPDATA"
    local.mkdir()
    os.environ["LOCALAPPDATA"] = str(local)
    report = {"binary": str(options.binary.resolve()), "working": str(working)}
    try:
        run_checks(options.binary.resolve(), working, report)
    except BaseException as error:
        report["failure"] = str(error)
        raise
    finally:
        result = output / "report.json"
        result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(result)


if __name__ == "__main__":
    main()
