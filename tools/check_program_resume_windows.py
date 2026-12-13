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
import shutil
import signal
import sys
from tempfile import TemporaryDirectory
import time


PYTHON = Path(sys._base_executable).resolve()
DEFAULT_CASES = ("ask", "off", "allowlist", "allowlist-mismatch", "allowlist-crash",
                 "job-pwsh", "job-nu", "job-nu-path")


def reported_argv():
    return [PYTHON.name, "-I", "-S", str(Path(__file__).resolve()), "--resumed",
            "", "日本語", 'quoted"value', "with space\\", "73589446-7d94-4ec6-9d01-7963cf9b5413"]


def resumed():
    # Keep one receipt per launch even if a duplicate process exits immediately.
    root = Path(os.environ["RESUME_TEST_DIRECTORY"])
    interrupts = 0

    def interrupted(signum, frame):
        nonlocal interrupts
        interrupts += 1
        (root / f"interrupt-{interrupts}").write_text(str(os.getpid()))

    signal.signal(signal.SIGINT, interrupted)
    path = root / f"resumed-{os.getpid()}.json"
    receipt = dict(pid=os.getpid(), cwd=os.getcwd(), exe=sys.executable,
                   argv=sys.orig_argv, pane=int(os.environ["LAZTTY_PANE_ID"]))
    path.with_suffix(".part").write_text(json.dumps(receipt), encoding="utf-8")
    path.with_suffix(".part").replace(path)
    deadline = time.monotonic() + 120
    while not (root / "exit-job").exists() and time.monotonic() < deadline:
        time.sleep(.025)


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

    target = Path.cwd() / "復旧 work"
    report = "argv=" + ",".join(map(encode, reported_argv())) + ":cwd=" + encode(str(target))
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
    if input() != "probe":
        sys.exit(1)
    Path("responsive").write_text(str(os.getpid()), encoding="ascii")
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
if __name__ == "__main__" and sys.argv[1:2] == ["--resumed"]:
    resumed()
    sys.exit()

from check_kitty_keyboard_windows import (
    VK_CONTROL, VK_LCONTROL, attached_keyboard, focus, hold_modifier, private_desktop, tap,
)
from check_session_protocol_windows import checked, open_token, token_info, win
from distribution_desktop.window import (
    GuiThreadInfo, WindowEnum, capture_client, gui_info, owner, send, window_class,
)
from check_workspace_recovery_windows import (
    USER, cleanup_servers, fixture_server, isolated_check, shells, stop_server, workspace,
)
from win32_harness import (
    ROOT, close, command, executable, find_window, key, nushell_executable, wait_file, wait_until,
    window_rect,
)


def check_decision(client):
    # The server's rejection appears only in the owner title for three seconds.
    # Read it during the wait, before a launch timeout loses that evidence.
    title = ctypes.create_unicode_buffer(256)
    USER.GetWindowTextW(client.hwnd, title, len(title))
    if title.value == "laztty — program request expired":
        raise RuntimeError(title.value)


def saved(directory, present, shutdown=None, start_dir=None, *, decision=None, pane_id=None):
    def committed():
        if decision is not None:
            check_decision(decision)
        try:
            current = json.loads((directory / "index.json").read_bytes())["current"]
            data = (directory / "generation-{number}-{suffix}.json".format(**current)).read_bytes()
        except (FileNotFoundError, PermissionError):
            return None
        assert hashlib.sha256(data).hexdigest() == current["sha256"]
        state = json.loads(data)
        if shutdown and state["shutdown_state"] != shutdown:
            return None
        item, = [p for p in state["layout"]["panes"] if pane_id is None or p["id"] == pane_id]
        if start_dir is not None and not Path(item["start_dir"]).samefile(start_dir):
            return None
        if (item["data"]["resume"] is not None) == present:
            return item
    return wait_until(committed, 12, f"committed resume presence={present}, shutdown={shutdown}", interval=.05)


def clean_shutdown(check, server, directory):
    # No broadcast or OS logoff. Exercise only the fixture's hidden endpoint.
    def endpoint():
        windows = []

        @WindowEnum
        def visit(hwnd, _):
            pid = wintypes.DWORD()
            owner(hwnd, ctypes.byref(pid))
            if pid.value == server.pid:
                name = ctypes.create_unicode_buffer(128)
                window_class(hwnd, name, len(name))
                if name.value == "LazttySessionShutdown":
                    windows.append(hwnd)
            return True

        USER.EnumWindows(visit, 0)
        if windows:
            hwnd, = windows
            return hwnd

    hwnd = wait_until(endpoint, 8, "fixture shutdown window", interval=.05)
    for message, value in ((0x11, 0), (0x16, 1)):  # WM_QUERYENDSESSION, WM_ENDSESSION
        pid = wintypes.DWORD()
        owner(hwnd, ctypes.byref(pid))
        if pid.value != server.pid or not server.is_running() or not fixture_server(server, check):
            raise RuntimeError("Unverified fixture shutdown target")
        result = ctypes.c_size_t()
        if not send(hwnd, message, value, 0, 2, 10000, ctypes.byref(result)):
            raise ctypes.WinError(ctypes.get_last_error())
        if message == 0x11:
            assert result.value
    saved(directory, True, "Clean")
    check.record("fixture accepted end-session messages and committed Clean")


def pending_frame(client, *, left_split=False):
    frame = capture_client(client.hwnd)
    w, h = frame.size
    # Three bright lines centered on a dark idle pane. The owner-bound
    # confirmation dialog independently identifies the rendered state.
    left, right = (w // 8, w // 2) if left_split else (w // 4, 3 * w // 4)
    center = frame.crop((left, h // 3, right, 2 * h // 3))
    bounds = center.convert("L").point(lambda x: 255 if x > 140 else 0).getbbox()
    if bounds and bounds[3] - bounds[1] > 30:
        return frame


def focus_private(client):
    with attached_keyboard(USER.GetWindowThreadProcessId(client.hwnd, None)):
        focus(client.hwnd)
    USER.SendMessageW(client.hwnd, 0x86, 1, 0)  # WM_NCACTIVATE
    USER.SendMessageW(client.hwnd, 0x07, 0, 0)  # WM_SETFOCUS


def decide(check, client, action, image=PYTHON, *, left_split=False, follow_up=False):
    # SendMessage would block the harness in the modal dialog.
    x, y, right, bottom = window_rect(client.hwnd, client=True)
    dx, dy = (right - x) // (4 if left_split else 2), (bottom - y) // 2
    state = GuiThreadInfo(ctypes.sizeof(GuiThreadInfo))
    if follow_up:
        # Re-focusing here would hide a delayed owner blur from the first dialog.
        if not gui_info(USER.GetWindowThreadProcessId(client.hwnd, None), ctypes.byref(state)):
            raise ctypes.WinError(ctypes.get_last_error())
        check.record("before follow-up review", parent=client.hwnd, active=state.active, focus=state.focus)
        assert state.active == state.focus == client.hwnd, "Review did not return focus to its owner"
        dx += 16
    else:
        focus_private(client)
    for msg, buttons in ((0x200, 0), (0x201, 1), (0x202, 0)):
        if not USER.PostMessageW(client.hwnd, msg, buttons, dx | (dy << 16)):
            raise ctypes.WinError()
    pid = client.process.pid
    dialog, owner = wait_until(lambda: find_window(pid, "#32770"), 6, "resume decision dialog")
    title = ctypes.create_unicode_buffer(128)
    USER.GetWindowTextW(dialog, title, len(title))
    if owner != pid or USER.GetWindow(dialog, 4) != client.hwnd or title.value != "laztty - Resume pending":
        raise RuntimeError("Unexpected confirmation window")
    edit = wait_until(lambda: USER.GetDlgItem(dialog, 1003), 3, "resume details")
    details = ctypes.create_unicode_buffer(32768)
    if not send(edit, 0x0D, len(details), ctypes.addressof(details), 2, 3000, None):  # WM_GETTEXT
        raise ctypes.WinError(ctypes.get_last_error())
    assert USER.GetDlgItem(dialog, 1001), "Resume missing on an eligible server"
    assert f"Executable = {lua(image)}\r\n" in details.value, "incorrect executable in resume dialog"
    for index, value in enumerate(reported_argv()):
        if index == 3:  # The path may contain user-specific escaped Unicode.
            continue
        expected = f"argv[{index}] = {json.dumps(value, ensure_ascii=False)}"
        assert expected in details.value, f"missing argv[{index}] in resume dialog"
    assert USER.SendMessageW(dialog, 0x400, 0, 0) & 0xffff == 2  # DM_GETDEFID, IDCANCEL
    thread = USER.GetWindowThreadProcessId(dialog, None)
    cancel = USER.GetDlgItem(dialog, 2)
    assert cancel

    def ready():
        if not gui_info(thread, ctypes.byref(state)):
            raise ctypes.WinError(ctypes.get_last_error())
        return state.active == dialog and state.focus == cancel

    try:
        wait_until(ready, 3, "active decision dialog with default Cancel focused")
    finally:
        check.record("before decision", action=action, dialog=dialog, cancel=cancel,
                     active=state.active, focus=state.focus)
    if action != "cancel":
        button = USER.GetDlgItem(dialog, {"resume": 1001, "shell": 1002}[action])
        assert button and USER.IsWindowEnabled(button)
        if not send(button, 0xF5, 0, 0, 2, 3000, None):  # BM_CLICK
            raise ctypes.WinError(ctypes.get_last_error())
    else:
        key(dialog, 0x0D)  # Accept the safe default.
    wait_until(lambda: not USER.IsWindow(dialog), 6, "decision dialog to close")
    if not gui_info(thread, ctypes.byref(state)):
        raise ctypes.WinError(ctypes.get_last_error())
    check.record("after decision", action=action, parent=client.hwnd,
                 active=state.active, focus=state.focus)


def pending(check, client, server, directory, record, label, *, left_pane=None):
    frame = wait_until(lambda: pending_frame(client, left_split=left_pane is not None), 10, label, interval=.1)
    frame.save(check.output / f"{label}.png")
    assert saved(directory, True, pane_id=left_pane)["data"]["resume"] == record
    children = server.children(recursive=True)
    if left_pane is None:
        assert not children, "A process started while resume was pending"
    else:
        assert not any(Path(p.exe()).samefile(PYTHON) for p in children), "App started before approval"
    assert not (check.cwd / "unexpected-launch").exists()
    assert not list(check.cwd.glob("resumed-*.json"))


def verify_resumed(check, client, server, directory, item, image):
    def receipts():
        check_decision(client)
        return list(check.cwd.glob("resumed-*.json"))

    path, = wait_until(receipts, 25, "resumed child receipt")
    proof = json.loads(path.read_bytes())
    process, = shells(server, image, 1)
    assert proof["pid"] == process.pid and proof["pane"] == item["id"]
    record = item["data"]["resume"]
    assert proof["argv"] == record["argv"] == reported_argv()
    assert Path(proof["exe"]).samefile(image) and Path(process.exe()).samefile(image)
    assert Path(proof["cwd"]).samefile(check.cwd / "復旧 work") and Path(proof["cwd"]).samefile(record["cwd"])
    consumed = saved(directory, False, start_dir=check.cwd / "復旧 work", pane_id=item["id"])
    assert consumed["id"] == item["id"]
    attempt = consumed["data"]["last_attempt"]
    assert attempt["record_id"] == record["record_id"]
    assert attempt["outcome"] == "Claimed"
    assert not (check.cwd / "unexpected-launch").exists()
    check.record("resumed child matched image, bare argv[0], all arguments and reported cwd",
                 pid=process.pid, pane=proof["pane"])
    return process


def job_commands(check, mode):
    check.env["RESUME_TEST_PYTHON"] = str(PYTHON)
    check.env["RESUME_TEST_SCRIPT"] = str(Path(__file__).resolve())
    if mode == "job-pwsh":
        shell = [executable("pwsh"), "-NoLogo", "-NoProfile"]
        launch = ["-NoExit", "-Command", "& $env:RESUME_TEST_PYTHON -I -S $env:RESUME_TEST_SCRIPT --fixture"]
    else:
        shell = [nushell_executable(), "--no-config-file", "--no-history"]
        launch = ["-e", "^$env.RESUME_TEST_PYTHON -I -S $env.RESUME_TEST_SCRIPT --fixture"]
    return shell, [*shell, *launch]


def change_shell_path(check):
    # Use a separate native image, not a shim or a user profile. Keep Python's
    # standard library in its installation directory.
    image = check.root / "alternate" / PYTHON.name
    image.parent.mkdir()
    shutil.copyfile(PYTHON, image)
    image.with_suffix("._pth").write_text(
        "\n".join(str(PYTHON.parent / leaf) for leaf in ("Lib", "DLLs")), encoding="utf-8"
    )
    check.env["RESUME_TEST_ALT"] = str(image.parent)
    config = Path(check.env["XDG_CONFIG_HOME"]) / "nushell"
    config.mkdir()
    (config / "env.nu").write_text(
        "$env.PATH = ($env.PATH | prepend $env.RESUME_TEST_ALT)\n"
        "'ready' | save -f ($env.RESUME_TEST_DIRECTORY | path join 'profile-loaded')\n"
    )
    (config / "config.nu").touch()
    return image


def verify_job_return(check, mode, client, process, shell):
    helper = process.parent()
    parent = helper.parent()
    assert Path(helper.exe()).samefile(check.binary) and helper.cmdline()[1] == "__resume-job"
    assert Path(parent.exe()).samefile(shell[0])
    with attached_keyboard(USER.GetWindowThreadProcessId(client.hwnd, None)):
        focus(client.hwnd)
        for count in (1, 2):
            with hold_modifier(client.hwnd, VK_CONTROL, VK_LCONTROL):
                tap(client.hwnd, ord("C"))
                assert int(wait_file(check.cwd / f"interrupt-{count}")) == process.pid
            assert process.is_running() and helper.is_running() and parent.is_running()
            assert process.parent() == helper and helper.parent() == parent
    check.record("child handled two interrupts with original helper and shell alive",
                 mode=mode, child=process.pid, helper=helper.pid, shell=parent.pid)
    (check.cwd / "exit-job").touch()
    wait_until(lambda: not process.is_running() and not helper.is_running(), 10, "resumed job exit")
    assert parent.is_running()
    # A newly spawned fallback shell must not pass this check.
    prompt = ("$PID | Set-Content -Encoding ascii returned.txt" if mode == "job-pwsh"
              else "$nu.pid | into string | save returned.txt")
    command(client.hwnd, prompt)
    assert int(wait_file(check.cwd / "復旧 work/returned.txt")) == parent.pid
    check.record("same shell accepted input after resumed job exited", mode=mode, pid=parent.pid)
    return parent


def lua(value):
    return json.dumps(str(value), ensure_ascii=False)


def policy_config(mode, cwd):
    if mode in ("ask", "off"):
        return f'{{ mode = "{mode}" }}'
    args = reported_argv()[1:-1]
    if mode == "allowlist-mismatch":
        args[5] = "different"
    literals = ", ".join(map(lua, args))
    return f"""{{ mode = "allowlist", rules = {{ {{
    executable = {lua(PYTHON)}, cwd_under = {lua(cwd)},
    args = {{ {literals}, {{ type = "uuid" }} }},
  }} }} }}"""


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


def elevated_session(check, mode, desktop):
    """A high-integrity server must allow live sessions but never persist them."""
    name = f"volatile-{mode}-{secrets.token_hex(6)}"
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.lua"
    profile.parent.mkdir(exist_ok=True)
    profile.write_text(f'return {{program_resume = {{mode = "{mode}"}}}}', encoding="utf-8")
    start_managed_server(check, desktop, f"new-{mode}")
    client = check.open(f"new-{mode}", [
        "session", "new", name, "--cwd", check.cwd, "--",
        sys._base_executable, "-I", "-S", str(Path(__file__).resolve()), "--disabled-fixture",
    ], check.root, foreground=False, desktop=desktop)
    pid = int(wait_file(check.cwd / "disabled"))
    check.detach(client)
    assert check.listed(name)
    restored = check.open(f"attach-{mode}", ["session", "attach", name], check.root,
                          foreground=False, desktop=desktop)
    command(restored.hwnd, "probe")
    assert int(wait_file(check.cwd / "responsive")) == pid
    check.detach(restored)
    unavailable = check.cli("recover", "--list", required=False)
    assert unavailable.returncode and "workspace storage requires medium integrity" in unavailable.stderr, unavailable
    assert not list((check.root / "LOCALAPPDATA").rglob("name-*.id"))
    check.cli("close", name)
    assert not check.listed(name)
    check.record("elevated live session reattached without reporting or storage", mode=mode, pid=pid)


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


def start_report(check, mode, desktop, name, initial):
    start_managed_server(check, desktop, f"new-{mode}")
    client = check.open(f"new-{mode}", [
        "session", "new", name, "--cwd", check.cwd, "--",
        *initial,
    ], check.root, foreground=False, desktop=desktop)
    directory, server = workspace(check, name)
    pid = int(wait_file(check.cwd / "reported"))
    child, = [p for p in server.children(recursive=True) if p.pid == pid]
    assert Path(child.exe()).samefile(sys._base_executable)
    return client, directory, server, child, saved(directory, True)


def initial_report(check, mode, desktop, name, initial):
    client, directory, server, child, first = start_report(check, mode, desktop, name, initial)
    (check.cwd / "clear").touch()
    saved(directory, False)
    check.detach(client)
    assert child.is_running()
    (check.cwd / "again").touch()
    item = saved(directory, True)
    record = item["data"]["resume"]
    assert item["id"] == first["id"]
    assert record["record_id"] != first["data"]["resume"]["record_id"]
    assert record["owner_kind"] == ("Job" if mode.startswith("job-") else "Root")
    assert record["argv"] == reported_argv()
    assert record["cwd_source"] == "Reported" and Path(record["cwd"]).samefile(check.cwd / "復旧 work")
    assert Path(record["verification_summary"]["image"]).samefile(child.exe())
    check.record("signed report, clear and detached replacement committed", mode=mode, pid=child.pid)
    if mode in ("allowlist", "allowlist-mismatch"):
        clean_shutdown(check, server, directory)
    if server.is_running():
        stop_server(check, server)
    wait_until(lambda: not child.is_running(), 10, "application to exit after server crash")
    assert saved(directory, True)["data"]["resume"] == item["data"]["resume"]
    return directory, item


def recover_session(check, desktop, name, directory, label):
    start_managed_server(check, desktop, label)
    restored = check.open(label, ["session", "recover", name], check.root,
                          foreground=False, desktop=desktop)
    focus_private(restored)
    recovered, owner = workspace(check, name)
    assert recovered == directory
    return restored, owner


def mixed(check, desktop, name, shell, initial):
    from check_workspace_recovery_windows import split_profile
    from program_resume_mixed import split_and_crash

    split_profile(check, shell, ["/d", "/q"], ask=True)
    client, directory, server, child, item = start_report(check, "mixed", desktop, name, initial)
    focus_private(client)
    layout = split_and_crash(check, client, directory, server, child, item, shell)
    restored, current = recover_session(check, desktop, name, directory, "recover-mixed")
    pending(check, restored, current, directory, item["data"]["resume"], "pending", left_pane=item["id"])
    visible = layout.check_visible(check, restored, current)
    decide(check, restored, "resume", left_split=True)
    app = verify_resumed(check, restored, current, directory, item, PYTHON)
    focus_private(restored)
    active = layout.check_hidden(check, restored, current, visible)
    assert app.is_running() and len(list(check.cwd.glob("resumed-*.json"))) == 1
    check.detach(restored)
    check.cli("close", name)
    wait_until(lambda: all(not p.is_running() for p in [app, *active]), 12, "mixed panes to stop")


def scenario(check, mode, desktop):
    name = f"resume-{mode}-{secrets.token_hex(6)}"
    shell = (Path(os.environ["SystemRoot"]) / "System32/cmd.exe").resolve()
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.lua"
    profile.parent.mkdir(exist_ok=True)
    (check.cwd / "復旧 work").mkdir()
    check.env["PATH"] = str(PYTHON.parent) + os.pathsep + check.env["PATH"]
    check.env["RESUME_TEST_DIRECTORY"] = str(check.cwd)

    default = [shell, "/d", "/q"]
    job = mode.startswith("job-")
    image = PYTHON
    if job:
        job_shell, initial = job_commands(check, mode)
        if mode == "job-nu-path":
            job_shell.remove("--no-config-file")
            image = change_shell_path(check)
    else:
        fixture = "--fixture"
        initial = [PYTHON, "-I", "-S", str(Path(__file__).resolve()), fixture]

    if mode == "mixed":
        return mixed(check, desktop, name, shell, initial)

    def configure(policy, program):
        profile.write_text(f"""return {{
  default_prog = {{ {", ".join(map(lua, program))} }},
  program_resume = {policy_config(policy, check.cwd)},
}}
""", encoding="utf-8")

    configure("ask", default)
    directory, item = initial_report(check, mode, desktop, name, initial)
    record = item["data"]["resume"]

    def recover(policy, label, program):
        configure(policy, program)
        return recover_session(check, desktop, name, directory, label)

    def verify_shell(client, owner, label):
        # Opening a program commits its new directory to the layout. A
        # discarded or disabled candidate leaves the original directory intact.
        cwd = check.cwd if mode in ("ask", "off") else check.cwd / "復旧 work"
        saved(directory, False, start_dir=cwd, decision=client)
        process, = shells(owner, shell, 1)
        assert process.cmdline()[1:] == ["/d", "/q"]
        command(client.hwnd, f">{label}.txt echo %LAZTTY_PANE_ID%")
        assert int(wait_file(cwd / f"{label}.txt")) == item["id"]
        assert not (check.cwd / "unexpected-launch").exists()
        return process

    restored, server = recover("ask" if job else mode, f"recover-{mode}", job_shell if job else default)
    if mode == "ask":
        pending(check, restored, server, directory, record, "pending")
        key(restored.hwnd, ord("X"))
        key(restored.hwnd, 0x0D)
        assert not find_window(restored.process.pid, "#32770")
        pending(check, restored, server, directory, record, "after-input")
        decide(check, restored, "cancel")
        pending(check, restored, server, directory, record, "after-cancel")
        decide(check, restored, "cancel", follow_up=True)
        pending(check, restored, server, directory, record, "after-second-cancel")
        check.record("pending request survived input and two reviews in the same window")
    elif mode == "off":
        previous = verify_shell(restored, server, "shell-off")
        check.record("off removed the request and opened the default shell", pid=previous.pid)
    else:
        if mode != "allowlist":
            pending(check, restored, server, directory, record, mode)
            decide(check, restored, "resume")
            check.record("explicit approval required", mode=mode)
        if mode == "job-nu-path":
            def profile_loaded():
                check_decision(restored)
                path = check.cwd / "profile-loaded"
                return path.exists() and "ready" in path.read_text(encoding="utf-8")

            try:
                wait_until(profile_loaded, 22, "shell profile to load")
            except RuntimeError:
                print("Path review diagnostics", [p.name() for p in server.children(recursive=True)],
                      [p.name for p in check.cwd.iterdir()], flush=True)
                capture_client(restored.hwnd).save(check.output / "path-failure.png")
                raise
            wait_until(lambda: not server.children(recursive=True), 25, "old shell hook to stop")
            pending(check, restored, server, directory, record, "path-changed")
            decide(check, restored, "resume", image, follow_up=True)
            check.record("shell PATH change required review of a different executable")
        try:
            previous = verify_resumed(check, restored, server, directory, item, image)
        except RuntimeError:
            print("Observed processes", [(p.name(), p.pid) for p in server.children(recursive=True)],
                  [entry.name for entry in check.cwd.iterdir()], flush=True)
            capture_client(restored.hwnd).save(check.output / "launch-failure.png")
            raise
        if job:
            previous = verify_job_return(check, mode, restored, previous, job_shell)

    # Kill before detaching so a graceful GUI shutdown cannot flush a late update.
    stop_server(check, server)
    close(restored.process, restored.hwnd)
    if mode != "ask":
        wait_until(lambda: not previous.is_running(), 10, "child to exit after server crash")
    saved(directory, mode == "ask")
    restored, server = recover("ask", f"second-recovery-after-{mode}", default)
    if mode == "ask":
        pending(check, restored, server, directory, record, "after-second-crash")
        decide(check, restored, "shell")
    process = verify_shell(restored, server, f"second-shell-after-{mode}")
    check.record("second ask recovery verified and default shell responsive", mode=mode, pid=process.pid)
    check.detach(restored)
    check.cli("close", name)
    wait_until(lambda: not process.is_running(), 10, "shell to exit")
    assert len(list(check.cwd.glob("resumed-*.json"))) == int(job or mode.startswith("allowlist"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/program-resume")
    parser.add_argument("--case", choices=(*DEFAULT_CASES, "mixed"), action="append",
                        help="run only these scenarios (mixed is opt-in)")
    parser.add_argument("--managed-server", action="store_true",
                        help="start each server inside a runner that forbids job breakaway")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    USER.SetProcessDPIAware()
    admin = elevated()
    cases = ("ask", "off") if admin else DEFAULT_CASES
    if admin and args.case and not set(args.case).issubset(cases):
        parser.error("program execution tests require a non-elevated process")
    # Never switch the input desktop. All HWNDs and focus changes stay on this one.
    with private_desktop() as (desktop, _):
        for mode in args.case or cases:
            with TemporaryDirectory(prefix="laztty-resume-") as tmp:
                check = isolated_check(args.binary, Path(tmp).resolve(), args.out / mode)
                check.report["managed_server"] = args.managed_server
                try:
                    run = elevated_session if admin else scenario
                    check.finish(lambda: run(check, mode, desktop))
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
