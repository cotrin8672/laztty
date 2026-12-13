# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise signed OSC 7577 and the pending decision on a private Windows desktop.

uv run --script tools/check_program_resume_windows.py --binary target/debug/laztty.exe
"""

import argparse
import base64
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import secrets
import sys
from tempfile import TemporaryDirectory
import time


def reported_argv():
    return [sys._base_executable, "-I", "-S", str(Path(__file__).resolve()),
            "--unexpected-launch", "", "日本語"]


def application():
    # Run the base interpreter directly so the reporting PID is the PTY root.
    import msvcrt

    if Path("reported").exists():
        Path("unexpected-launch").touch()
        return
    kernel = ctypes.windll.kernel32
    handle = wintypes.HANDLE(msvcrt.get_osfhandle(sys.stdout.fileno()))
    mode = wintypes.DWORD()
    if not kernel.GetConsoleMode(handle, ctypes.byref(mode)) or not kernel.SetConsoleMode(
        handle, mode.value | 0x01 | 0x04
    ):
        raise ctypes.WinError()
    token = os.environ.pop("OSC7577_TOKEN")
    assert len(token) == 32

    def emit(fields):
        body = f"pid={os.getpid()}:time={int(time.time())}:{fields}"
        mac = hashlib.sha256(f"{body}:{token}".encode()).hexdigest()
        print(f"\x1b]7577;{body}:mac={mac}\x07", flush=True)

    def encode(value):
        return base64.b64encode(value.encode()).decode("ascii")

    report = "argv=" + ",".join(map(encode, reported_argv())) + ":cwd=" + encode(os.getcwd())
    emit(report)
    Path("reported").write_text(str(os.getpid()))
    for signal, fields in (("clear", "clear=1"), ("again", report), ("hold", None)):
        deadline = time.monotonic() + 120
        while not Path(signal).exists():
            if time.monotonic() >= deadline:
                return
            time.sleep(.025)
        if fields:
            emit(fields)


# The child uses -I -S and needs neither the GUI dependencies nor the uv environment.
if __name__ == "__main__" and sys.argv[1:2] == ["--disabled-fixture"]:
    if "OSC7577_TOKEN" in os.environ:
        Path("fixture-error").write_text("unexpected program resume capability", encoding="utf-8")
        sys.exit(1)
    Path("disabled").write_text(str(os.getpid()), encoding="ascii")
    time.sleep(120)
    sys.exit()

if __name__ == "__main__" and sys.argv[1:2] == ["--fixture"]:
    try:
        application()
    except Exception:
        import traceback
        Path("fixture-error").write_text(traceback.format_exc(), encoding="utf-8")
        raise
    sys.exit()
if __name__ == "__main__" and sys.argv[1:2] == ["--unexpected-launch"]:
    Path("unexpected-launch").touch()
    sys.exit()

from check_kitty_keyboard_windows import private_desktop, attached_keyboard, focus
from check_session_protocol_windows import checked, open_token, token_info, win
from distribution_desktop.window import capture_client
from check_workspace_recovery_windows import (
    USER, cleanup_servers, isolated_check, pane, shells, stop_server, workspace,
)
from win32_harness import (
    ROOT, close, command, find_window, key, wait_file, wait_until, window_rect,
)


def saved(directory, present):
    def committed():
        try:
            current = json.loads((directory / "index.json").read_bytes())["current"]
            data = (directory / "generation-{number}-{suffix}.json".format(**current)).read_bytes()
        except (FileNotFoundError, PermissionError):
            return None
        assert hashlib.sha256(data).hexdigest() == current["sha256"]
        item, = json.loads(data)["layout"]["panes"]
        if (item["data"]["resume"] is not None) == present:
            return item
    return wait_until(committed, 12, f"committed resume presence={present}", interval=.05)


def pending_frame(client):
    frame = capture_client(client.hwnd)
    w, h = frame.size
    # Three bright lines centered on a dark idle pane. The owner-bound
    # confirmation dialog independently identifies the rendered state.
    center = frame.crop((w // 4, h // 3, 3 * w // 4, 2 * h // 3))
    bounds = center.convert("L").point(lambda x: 255 if x > 140 else 0).getbbox()
    if bounds and bounds[3] - bounds[1] > 30:
        return frame


def decide(client, discard):
    # SendMessage would block the harness in the modal MessageBoxW.
    x, y, right, bottom = window_rect(client.hwnd, client=True)
    dx, dy = (right - x) // 2, (bottom - y) // 2
    for msg, buttons in ((0x200, 0), (0x201, 1), (0x202, 0)):
        if not USER.PostMessageW(client.hwnd, msg, buttons, dx | (dy << 16)):
            raise ctypes.WinError()
    pid = client.process.pid
    dialog, owner = wait_until(lambda: find_window(pid, "#32770"), 6, "resume decision dialog")
    title = ctypes.create_unicode_buffer(128)
    USER.GetWindowTextW(dialog, title, len(title))
    if owner != pid or USER.GetWindow(dialog, 4) != client.hwnd or title.value != "laztty - Resume pending":
        raise RuntimeError("Unexpected confirmation window")
    assert USER.SendMessageW(dialog, 0x400, 0, 0) & 0xffff == 2  # DM_GETDEFID, IDCANCEL
    if discard:
        button = USER.GetDlgItem(dialog, 1)  # IDOK
        if not button or not USER.PostMessageW(button, 0xF5, 0, 0):  # BM_CLICK
            raise ctypes.WinError()
    else:
        key(dialog, 0x0D)  # Accept the safe default.
    wait_until(lambda: not USER.IsWindow(dialog), 6, "decision dialog to close")


def pending(check, client, server, directory, record, label):
    frame = wait_until(lambda: pending_frame(client), 10, label, interval=.1)
    frame.save(check.output / f"{label}.png")
    assert saved(directory, True)["data"]["resume"] == record
    assert not server.children(recursive=True), "A process started while resume was pending"
    assert not (check.cwd / "unexpected-launch").exists()


def elevated():
    """Use the same TokenElevation query as the server, without changing privileges."""
    token = wintypes.HANDLE()
    checked(open_token(win.GetCurrentProcess(), 0x0008, ctypes.byref(token)))
    try:
        value, length = wintypes.DWORD(), wintypes.DWORD()
        checked(token_info(token, 20, ctypes.byref(value), ctypes.sizeof(value), ctypes.byref(length)))
        assert length.value == ctypes.sizeof(value)
        return bool(value.value)
    finally:
        win.CloseHandle(token.value)


def seed_pending(check, directory):
    """Model a prior non-elevated run in the stopped fixture's private workspace."""
    index_file = directory / "index.json"
    index = json.loads(index_file.read_bytes())
    current = index["current"]
    generation = directory / "generation-{number}-{suffix}.json".format(**current)
    raw = generation.read_bytes()
    assert hashlib.sha256(raw).hexdigest() == current["sha256"]
    state = json.loads(raw)
    item, = state["layout"]["panes"]
    assert item["data"]["resume"] is None
    item["data"]["resume"] = {
        "record_id": secrets.token_hex(16), "argv": reported_argv(),
        "cwd": str(check.cwd), "cwd_source": "Reported", "owner_kind": "Root",
        "reported_at": time.time_ns() // 1_000_000, "exit_state": "Running",
        "verification_summary": {"image": sys._base_executable, "relationship": "Root"},
    }
    # Keep every other byte of the canonical workspace JSON and preserve the private ACLs.
    assert raw.count(b'"resume":null') == 1
    record = json.dumps(item["data"]["resume"], separators=(",", ":"), ensure_ascii=False)
    encoded = raw.replace(b'"resume":null', b'"resume":' + record.encode())
    generation.write_bytes(encoded)
    current["sha256"] = hashlib.sha256(encoded).hexdigest()
    index_file.write_text(json.dumps(index, separators=(",", ":")), encoding="utf-8")
    return item


def start_managed_server(check, desktop, label):
    """Hosted runners forbid job breakaway. Keep the real server in the test job."""
    if not check.report["managed_server"]:
        return
    from check_session_protocol_windows import Wire, endpoint
    from check_session_server_windows import Client, DesktopProcess

    server = DesktopProcess(desktop, check.binary, ["__session-server"], check.root,
                            check.env, check.output / f"{label}-server.txt")
    check.launches.append(Client(server, 0))
    build = check.report["sha256"]
    wire = Wire(endpoint(build), {server.pid})
    try:
        wire.handshake(build)
    finally:
        wire.close()
    check.record("managed server ready on isolated pipe", pid=server.pid, label=label)


def initial_report(check, mode, desktop, name, admin):
    fixture = "--disabled-fixture" if admin else "--fixture"
    start_managed_server(check, desktop, f"new-{mode}")
    client = check.open(f"new-{mode}", [
        "session", "new", name, "--cwd", check.cwd, "--",
        sys._base_executable, "-I", "-S", str(Path(__file__).resolve()), fixture,
    ], check.root, foreground=False, desktop=desktop)
    directory, server = workspace(check, name)
    pid = int(wait_file(check.cwd / ("disabled" if admin else "reported")))
    child, = [p for p in server.children(recursive=True) if p.pid == pid]
    assert Path(child.exe()).samefile(sys._base_executable)
    first = saved(directory, not admin)
    if not admin:
        (check.cwd / "clear").touch()
        saved(directory, False)
    check.detach(client)
    assert child.is_running()
    if not admin:
        (check.cwd / "again").touch()
        item = saved(directory, True)
        record = item["data"]["resume"]
        assert item["id"] == first["id"]
        assert record["record_id"] != first["data"]["resume"]["record_id"]
        assert record["owner_kind"] == "Root" and record["argv"] == reported_argv()
        assert record["cwd_source"] == "Reported" and Path(record["cwd"]).samefile(check.cwd)
        assert Path(record["verification_summary"]["image"]).samefile(child.exe())
        check.record("signed report, clear and detached replacement committed", mode=mode, pid=pid)
    stop_server(check, server)
    wait_until(lambda: not child.is_running(), 10, "application to exit after server crash")
    if admin:
        item = seed_pending(check, directory)
        check.record("elevated child received no capability; seeded pending fixture", mode=mode, pid=pid)
    assert saved(directory, True)["data"]["resume"] == item["data"]["resume"]
    return directory, item


def scenario(check, mode, desktop, admin):
    name = f"resume-{mode}-{secrets.token_hex(6)}"
    shell = (Path(os.environ["SystemRoot"]) / "System32/cmd.exe").resolve()
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.lua"
    profile.parent.mkdir(exist_ok=True)

    def configure(policy):
        profile.write_text(f"""return {{
  default_prog = {{ {json.dumps(str(shell), ensure_ascii=False)}, "/d", "/q" }},
  program_resume = {{ mode = "{policy}" }},
}}
""", encoding="utf-8")

    configure("ask")
    directory, item = initial_report(check, mode, desktop, name, admin)
    record = item["data"]["resume"]

    def recover(policy, label):
        configure(policy)
        start_managed_server(check, desktop, label)
        restored = check.open(label, ["session", "recover", name], check.root,
                              foreground=False, desktop=desktop)
        with attached_keyboard(USER.GetWindowThreadProcessId(restored.hwnd, None)):
            focus(restored.hwnd)
        USER.SendMessageW(restored.hwnd, 0x86, 1, 0)  # WM_NCACTIVATE
        USER.SendMessageW(restored.hwnd, 0x07, 0, 0)  # WM_SETFOCUS
        recovered, owner = workspace(check, name)
        assert recovered == directory
        return restored, owner

    def verify_shell(client, owner, label):
        saved(directory, False)
        process, = shells(owner, shell, 1)
        assert process.cmdline()[1:] == ["/d", "/q"]
        assert pane(check, client, label) == item["id"]
        if admin:
            command(client.hwnd, f"if not defined OSC7577_TOKEN >{label}-policy.txt echo disabled")
            assert wait_file(check.cwd / f"{label}-policy.txt") == "disabled"
        assert not (check.cwd / "unexpected-launch").exists()
        return process

    restored, server = recover(mode, f"recover-{mode}")
    if mode == "ask":
        pending(check, restored, server, directory, record, "pending")
        key(restored.hwnd, ord("X"))
        key(restored.hwnd, 0x0D)
        assert not find_window(restored.process.pid, "#32770")
        pending(check, restored, server, directory, record, "after-input")
        decide(restored, discard=False)
        pending(check, restored, server, directory, record, "after-cancel")
        check.record("pending request survived input and default cancellation")
    else:
        previous = verify_shell(restored, server, "shell-off")
        check.record("off removed the request and opened the default shell", pid=previous.pid)

    # Kill before detaching so a graceful GUI shutdown cannot flush a late update.
    stop_server(check, server)
    close(restored.process, restored.hwnd)
    if mode == "off":
        wait_until(lambda: not previous.is_running(), 10, "off shell to exit after server crash")
    saved(directory, mode == "ask")
    restored, server = recover("ask", f"second-recovery-after-{mode}")
    if mode == "ask":
        pending(check, restored, server, directory, record, "after-second-crash")
        decide(restored, discard=True)
    process = verify_shell(restored, server, f"second-shell-after-{mode}")
    check.record("second ask recovery verified and default shell responsive", mode=mode, pid=process.pid)
    check.detach(restored)
    check.cli("close", name)
    wait_until(lambda: not process.is_running(), 10, "shell to exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/program-resume")
    parser.add_argument("--managed-server", action="store_true",
                        help="start each server inside a runner that forbids job breakaway")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    USER.SetProcessDPIAware()
    admin = elevated()
    # Never switch the input desktop. All HWNDs and focus changes stay on this one.
    with private_desktop() as (desktop, _):
        for mode in ("ask", "off"):
            with TemporaryDirectory(prefix="laztty-resume-") as tmp:
                check = isolated_check(args.binary, Path(tmp).resolve(), args.out / mode)
                check.report["managed_server"] = args.managed_server
                try:
                    check.finish(lambda: scenario(check, mode, desktop, admin))
                except Exception:
                    error = check.cwd / "fixture-error"
                    if error.exists():
                        print(error.read_text(encoding="utf-8"), flush=True)
                    print("child reported", (check.cwd / "reported").exists(), flush=True)
                    raise
                finally:
                    cleanup_servers(check)


if __name__ == "__main__":
    main()
