# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "cbor2>=5.6,<6"]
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
import tempfile
import time


PYTHON = Path(sys._base_executable).resolve()
# "auto" resumes after a clean shutdown, "callback-auto" does so through the
# recovering window's function, and "auto-crash" still needs a person's Resume.
DEFAULT_CASES = ("ask", "off", "auto", "callback-auto", "auto-crash",
                 "job-pwsh", "job-nu", "job-nu-path", "job-pwsh-repeat", "job-nu-repeat")
ALL_CASES = (*DEFAULT_CASES, "storage-unavailable", "mixed", "job-cancel", "callback-skip")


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
    request = root / "report-job"
    while not (root / "exit-job").exists() and time.monotonic() < deadline:
        if request.exists():
            request.unlink()
            emit, report = reporter(Path.cwd())
            emit(report)
        time.sleep(.025)


def reporter(target):
    import msvcrt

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

    report = "argv=" + ",".join(map(encode, reported_argv())) + ":cwd=" + encode(str(target))
    return emit, report


def application():
    if Path("reported").exists():
        Path("unexpected-launch").touch()
        return
    emit, report = reporter(Path.cwd() / "復旧 work")
    emit(report)
    Path("reported").write_text(str(os.getpid()))
    if "--first-paint-marker" in sys.argv:
        print("\x1b[48;2;240;32;240m    \x1b[0m", flush=True)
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
from distribution_desktop.recovery import CMD_PROMPT, ready_pane, wait_first_paint
from distribution_desktop.window import (
    GuiThreadInfo, WindowEnum, capture_client, gui_info, owner, send, window_class,
)
from check_session_server_windows import start_managed_server
from e2e_retry import retry_timeout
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


def marker_mask(frame, left_split=False):
    w, h = frame.size
    left, right = (w // 8, w // 2) if left_split else (w // 4, 3 * w // 4)
    center = frame.crop((left, h // 3, right, 2 * h // 3))
    return center.convert("L").point(lambda x: 255 if x > 140 else 0)


def pending_frame(client, *, left_split=False, lines=None):
    frame = capture_client(client.hwnd)
    marker = marker_mask(frame, left_split)
    if lines is not None:
        # Wait for the marker to change before either click in job-cancel.
        rows = marker.getprojection()[1]
        if sum(row and not prev for row, prev in zip(rows, [0, *rows])) == lines:
            return frame
        return None
    bounds = marker.getbbox()
    if bounds and bounds[3] - bounds[1] > 30:
        return frame


def focus_private(client):
    with attached_keyboard(USER.GetWindowThreadProcessId(client.hwnd, None)):
        focus(client.hwnd)
    USER.SendMessageW(client.hwnd, 0x86, 1, 0)  # WM_NCACTIVATE
    USER.SendMessageW(client.hwnd, 0x07, 0, 0)  # WM_SETFOCUS


def post_click(hwnd, dx, dy):
    # SendMessage would block the harness in the modal dialog.
    for msg, buttons in ((0x200, 0), (0x201, 1), (0x202, 0)):
        if not USER.PostMessageW(hwnd, msg, buttons, dx | (dy << 16)):
            raise ctypes.WinError()


def decide(check, client, action, image=PYTHON, *, left_split=False, follow_up=False):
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
    post_click(client.hwnd, dx, dy)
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
    assert f"Executable = {ts_string(image)}\r\n" in details.value, "incorrect executable in resume dialog"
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


def pending(check, client, server, directory, record, label, *, left_pane=None, lines=None):
    frame = wait_until(lambda: pending_frame(client, left_split=left_pane is not None, lines=lines),
                       10, label, interval=.1)
    frame.save(check.output / f"{label}.png")
    data = saved(directory, True, pane_id=left_pane)["data"]
    assert data["resume"] == record
    children = server.children(recursive=True)
    if left_pane is None:
        assert not children, "A process started while resume was pending"
    else:
        assert not any(Path(p.exe()).samefile(PYTHON) for p in children), "App started before approval"
    assert not (check.cwd / "unexpected-launch").exists()
    assert not list(check.cwd.glob("resumed-*.json"))
    return data


def verify_resumed(check, client, server, directory, item, image, *, preparing=None):
    def receipt():
        check_decision(client)
        if preparing is not None and not preparing.is_running():
            raise RuntimeError(f"approved shell {preparing.pid} exited after resize before job launch")
        paths = list(check.cwd.glob("resumed-*.json"))
        if not paths:
            return None
        path, = paths
        try:
            data = path.read_bytes()
        except (FileNotFoundError, PermissionError):
            # A newly renamed receipt can still be locked on Windows.
            return None
        return (json.loads(data),)

    proof, = wait_until(receipt, 25, "readable resumed child receipt")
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
    if mode.startswith("job-pwsh"):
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


def slow_shell_profile(check):
    # The original job uses --no-config-file. Only the recovery shell waits.
    config = Path(check.env["XDG_CONFIG_HOME"]) / "nushell"
    config.mkdir()
    (config / "config.nu").touch()
    (config / "env.nu").write_text("""
let root = $env.RESUME_TEST_DIRECTORY
let release = ($root | path join 'allow-retry')
if not ($release | path exists) {
    $nu.pid | into string | save ($root | path join 'profile-started')
    let deadline = (date now) + 18sec
    while (date now) < $deadline {
        if ($release | path exists) { break }
        sleep 50ms
    }
    'finished' | save ($root | path join 'profile-finished')
}
""", encoding="utf-8")


def blocked_shell(check, server, shell):
    pid = int(wait_file(check.cwd / "profile-started", timeout=6))
    profile, = [p for p in server.children(recursive=True) if p.pid == pid]
    assert Path(profile.exe()).samefile(shell[0])
    return profile


def cancel_preparation(check, client, server, directory, item, shell):
    profile = blocked_shell(check, server, shell)
    frame = wait_until(lambda: pending_frame(client, lines=2), 5,
                       "two-line shell wait marker", interval=.05)
    frame.save(check.output / "preparing-shell.png")
    started = time.monotonic()
    # Click the painted second line. Replaying the first review's coordinates
    # after the modal dialog can leave winit without a fresh CursorMoved event.
    left, top, right, bottom = marker_mask(frame).getbbox()
    dx = frame.width // 4 + (left + right) // 2
    dy = frame.height // 3 + (top + 3 * bottom) // 4
    post_click(client.hwnd, dx, dy)
    try:
        wait_until(lambda: not server.children(recursive=True), 6, "cancelled profile to stop")
    except RuntimeError:
        title = ctypes.create_unicode_buffer(256)
        USER.GetWindowTextW(client.hwnd, title, len(title))
        check.record("shell cancellation timed out", title=title.value,
                     children=[(p.name(), p.pid) for p in server.children(recursive=True)],
                     finished=(check.cwd / "profile-finished").exists())
        capture_client(client.hwnd).save(check.output / "cancel-timeout.png")
        raise
    assert not profile.is_running() and not (check.cwd / "profile-finished").exists()
    elapsed = time.monotonic() - started
    data = pending(check, client, server, directory, item["data"]["resume"], "after-job-cancel", lines=3)
    assert data["last_attempt"] == item["data"]["last_attempt"]
    check.record("click cancelled the blocked shell before claim", shell=profile.pid, seconds=elapsed,
                 click=[dx, dy])
    (check.cwd / "profile-started").unlink()


def retry_with_resize(check, client, server, shell, name):
    def grid():
        pane, = json.loads(check.cli("panes", name).stdout)
        return pane["rect"][2:]

    decide(check, client, "resume", follow_up=True)
    profile = blocked_shell(check, server, shell)
    # Wait for the server to see the GUI resize before releasing the shell.
    # A resized HWND alone does not guarantee the layout command has arrived.
    before = grid()
    left, top, right, bottom = window_rect(client.hwnd)
    if not USER.SetWindowPos(client.hwnd, None, 0, 0, right - left + 96, bottom - top + 64, 0x16):
        raise ctypes.WinError()
    after = wait_until(lambda: (size := grid()) != before and size, 5,
                       "server grid after resize", interval=.05)
    check.record("resized during approved shell preparation", shell=profile.pid, before=before, after=after)
    assert not (check.cwd / "profile-finished").exists()
    (check.cwd / "allow-retry").touch()
    return profile


def job_parents(check, process, shell):
    from distribution_desktop import server

    helper = process.parent()
    parent = helper.parent()
    assert (any(server.same_image(helper.exe(), image.with_name(check.binary.name))
                for image in check.servers)
            and helper.cmdline()[1] == "__resume-job")
    assert Path(parent.exe()).samefile(shell[0])
    return helper, parent


def verify_job_return(check, mode, client, process, shell):
    import psutil

    helper, parent = job_parents(check, process, shell)
    with attached_keyboard(USER.GetWindowThreadProcessId(client.hwnd, None)):
        focus(client.hwnd)
        for count in (1, 2):
            with hold_modifier(client.hwnd, VK_CONTROL, VK_LCONTROL):
                tap(client.hwnd, ord("C"))
                assert int(wait_file(check.cwd / f"interrupt-{count}")) == process.pid
            # PowerShell can stop a native pipeline asynchronously after the
            # app acknowledges Ctrl+C. The helper must keep waiting until the
            # app exits, even when interrupt delivery has already completed.
            try:
                code = helper.wait(timeout=.25)
            except psutil.TimeoutExpired:
                pass
            else:
                capture_client(client.hwnd).save(check.output / "premature-prompt.png")
                raise AssertionError(f"helper {helper.pid} exited ({code}) after Ctrl+C {count}, "
                                     f"app alive={process.is_running()}, shell alive={parent.is_running()}")
            assert process.is_running() and helper.is_running() and parent.is_running()
            assert process.parent() == helper and helper.parent() == parent
    check.record("child handled two interrupts with original helper and shell alive",
                 mode=mode, child=process.pid, helper=helper.pid, shell=parent.pid)
    assert job_parents(check, process, shell) == (helper, parent)
    (check.cwd / "exit-job").touch()
    wait_until(lambda: not process.is_running() and not helper.is_running(), 10, "resumed job exit")
    assert parent.is_running()
    # A newly spawned fallback shell must not pass this check.
    prompt = ("$PID | Set-Content -Encoding ascii returned.txt" if mode == "job-pwsh"
              else "$nu.pid | into string | save returned.txt")
    returned = check.cwd / "復旧 work/returned.txt"
    try:
        if mode == "job-pwsh":
            # A key sent before PSReadLine reads can be lost, so retry until the file appears.
            for _ in range(4):
                tap(client.hwnd, 0x1B)  # Escape clears a partly received line.
                # Escape directly followed by a key reads as Alt+key in VT input.
                time.sleep(.15)
                command(client.hwnd, prompt)
                deadline = time.monotonic() + 3
                while not returned.exists() and time.monotonic() < deadline:
                    time.sleep(.05)
                if returned.exists():
                    break
        else:
            command(client.hwnd, prompt)
        assert int(wait_file(returned)) == parent.pid
    except (RuntimeError, AssertionError):
        capture_client(client.hwnd).save(check.output / "failed-return.png")
        raise
    check.record("same shell accepted input after resumed job exited", mode=mode, pid=parent.pid)
    return parent


def ts_string(value):
    return json.dumps(str(value), ensure_ascii=False)


def policy_config(mode, cwd):
    if mode in ("ask", "off"):
        return ts_string(mode)
    if mode in ("auto", "auto-crash"):
        return ts_string("auto")
    if mode == "callback-auto":
        # The window answers "auto"; the server still checks the clean-shutdown
        # record, owner and image before it runs anything.
        return """(p) => {
          if (p.owner !== "root" || typeof p.executable !== "string" || typeof p.cwd !== "string") throw new Error("candidate");
          if (p.argv[4] !== "--resumed" || p.argv[5] !== "" || p.argv[6] !== "日本語") throw new Error("argv");
          return "auto";
        }"""
    if mode == "callback-skip":
        # Exercise the distribution's config, local recovery window and decision channel.
        # Nothing is clicked. Asking instead of skipping leaves the candidate pending.
        return """(p) => {
          if (p.owner !== "root" || typeof p.executable !== "string" || typeof p.cwd !== "string") throw new Error("candidate");
          if (p.argv[4] !== "--resumed" || p.argv[5] !== "" || p.argv[6] !== "日本語") throw new Error("argv");
          return "skip";
        }"""
    raise ValueError(f"no resume policy for {mode}")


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


def volatile_session(check, mode, desktop):
    """An elevated server or unavailable storage must still allow live sessions."""
    blocked = mode == "storage-unavailable"
    if blocked:
        from distribution_desktop import server

        # The obstacle must block only the store, not the private parent directory.
        server.server_image(check.binary, check.env, check.report["sha256"])
        # A regular file where the store expects its private v1 directory.
        obstacle = check.root / "LOCALAPPDATA/laztty/workspaces/v1"
        if obstacle.is_dir():
            shutil.rmtree(obstacle)
        obstacle.parent.mkdir(parents=True, exist_ok=True)
        obstacle.write_bytes(b"preserve me")
    name = f"volatile-{mode}-{secrets.token_hex(6)}"
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.ts"
    profile.parent.mkdir(exist_ok=True)
    policy = "ask" if blocked else mode
    profile.write_text(
        'import { config } from "laztty";\n'
        f"config({{ script: {{ timeLimit: 1000 }}, shell: {{ resume: {json.dumps(policy)} }} }});\n",
        encoding="utf-8",
    )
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
    reason = "workspace storage unavailable" if blocked else "workspace storage requires medium integrity"
    assert unavailable.returncode and reason in unavailable.stderr, unavailable
    if blocked:
        assert obstacle.read_bytes() == b"preserve me"
    assert not list((check.root / "LOCALAPPDATA").rglob("name-*.id"))
    check.cli("close", name)
    assert not check.listed(name)
    check.record("live session reattached without reporting or storage", mode=mode, pid=pid)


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
    if mode in ("auto", "callback-auto", "callback-skip"):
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


def repeat_job(check, client, server, directory, child, item, shell, recover):
    # The initial crash required approval. The app behind the helper must
    # remain eligible when it reports again after each successful claim.
    pane = item["id"]
    for cycle in (1, 2):
        helper, parent = job_parents(check, child, shell)
        (check.cwd / f"resumed-{child.pid}.json").rename(check.cwd / f"receipt-{cycle}.json")
        (check.cwd / "report-job").touch()
        previous = item["data"]["resume"]
        item = saved(directory, True, pane_id=pane)
        record = item["data"]["resume"]
        assert record["record_id"] != previous["record_id"]
        assert record["owner_kind"] == "Job" and record.get("confirm") is False
        assert Path(record["verification_summary"]["image"]).samefile(child.exe())
        relationship = record["verification_summary"]["relationship"]
        check.record("resumed job reported again", cycle=cycle, child=child.pid,
                     helper=helper.pid, shell=parent.pid, pane=pane, relationship=relationship)
        check.detach(client)
        clean_shutdown(check, server, directory)
        if server.is_running():
            stop_server(check, server)
        wait_until(lambda: not child.is_running(), 10, "job to exit after shutdown")
        assert saved(directory, True, "Clean")["data"]["resume"] == record
        assert relationship == "DirectShellChild", relationship
        client, server = recover("auto", f"automatic-{cycle}", shell)
        child = verify_resumed(check, client, server, directory, item, PYTHON)
        check.record("job resumed automatically", cycle=cycle, child=child.pid)
    job_parents(check, child, shell)
    return client, server, child


def mixed(check, desktop, name, shell, initial):
    from check_workspace_recovery_windows import split_profile
    from program_resume_mixed import split_and_crash

    split_profile(check, shell, ["/d", "/q"], ask=True)
    client, directory, server, child, item = start_report(
        check, "mixed", desktop, name, [*initial, "--first-paint-marker"])
    focus_private(client)
    wait_first_paint(check, client)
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
    profile = Path(check.env["XDG_CONFIG_HOME"]) / "laztty/laztty.ts"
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
        elif mode == "job-cancel":
            job_shell.remove("--no-config-file")
            slow_shell_profile(check)
    else:
        fixture = "--fixture"
        initial = [PYTHON, "-I", "-S", str(Path(__file__).resolve()), fixture]

    if mode == "mixed":
        return mixed(check, desktop, name, shell, initial)

    def configure(policy, program):
        profile.write_text(f"""import {{ config }} from "laztty";
config({{
  script: {{ timeLimit: 1000 }},
  shell: {{
    program: [{', '.join(map(ts_string, program))}],
    resume: {policy_config(policy, check.cwd)},
  }},
}});
""", encoding="utf-8")

    configure("ask", default)
    directory, item = initial_report(check, mode, desktop, name, initial)
    record = item["data"]["resume"]

    def recover(policy, label, program):
        configure(policy, program)
        if program == default:
            check.env["PROMPT"] = CMD_PROMPT
        return recover_session(check, desktop, name, directory, label)

    def verify_shell(client, owner, label):
        # Opening a program commits its new directory to the layout. A
        # discarded or disabled candidate leaves the original directory intact.
        cwd = check.cwd if mode in ("ask", "off", "callback-skip") else check.cwd / "復旧 work"
        saved(directory, False, start_dir=cwd, decision=client)
        process, = shells(owner, shell, 1)
        assert process.cmdline()[1:] == ["/d", "/q"]
        pane = ready_pane(check, client, label, cwd=cwd)
        assert pane == item["id"]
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
    elif mode in ("off", "callback-skip"):
        previous = verify_shell(restored, server, f"shell-{mode}")
        check.record("request discarded and default shell opened without a click",
                     mode=mode, pid=previous.pid)
    else:
        if mode not in ("auto", "callback-auto"):
            pending(check, restored, server, directory, record, mode)
            decide(check, restored, "resume")
            check.record("explicit approval required", mode=mode)
        preparing = None
        if mode == "job-cancel":
            cancel_preparation(check, restored, server, directory, item, job_shell)
            preparing = retry_with_resize(check, restored, server, job_shell, name)
        elif mode == "job-nu-path":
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
            previous = verify_resumed(check, restored, server, directory, item, image, preparing=preparing)
        except RuntimeError:
            print("Observed processes", [(p.name(), p.pid) for p in server.children(recursive=True)],
                  [entry.name for entry in check.cwd.iterdir()], flush=True)
            capture_client(restored.hwnd).save(check.output / "launch-failure.png")
            raise
        if mode.endswith("-repeat"):
            restored, server, previous = repeat_job(
                check, restored, server, directory, previous, item, job_shell, recover
            )
        elif job:
            previous = verify_job_return(check, mode, restored, previous, job_shell)
            if preparing is not None:
                assert previous == preparing, "resize replaced the approved shell"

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
    assert len(list(check.cwd.glob("resumed-*.json"))) == int(job or mode in ("auto", "callback-auto", "auto-crash"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/program-resume")
    parser.add_argument("--case", choices=ALL_CASES,
                        action="append", help="run only these scenarios (mixed and job-cancel are opt-in)")
    parser.add_argument("--managed-server", action="store_true",
                        help="start each server inside a runner that forbids job breakaway")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    USER.SetProcessDPIAware()
    admin = elevated()
    cases = ("ask", "off") if admin else (*DEFAULT_CASES, "storage-unavailable")
    if admin and args.case and not set(args.case).issubset(cases):
        parser.error("program execution tests require a non-elevated process")
    for mode in args.case or cases:
        def attempt(path, mode=mode):
            # Never switch the input desktop. All HWNDs and focus changes stay on this one.
            with private_desktop() as (desktop, _), tempfile.TemporaryDirectory(
                    prefix="laztty-program-resume-") as root:
                check = isolated_check(args.binary, Path(root).resolve(), path)
                check.report["managed_server"] = args.managed_server

                def exercise():
                    run = volatile_session if admin or mode == "storage-unavailable" else scenario
                    try:
                        run(check, mode, desktop)
                    except Exception:
                        import psutil

                        # Capture the receipt while the owned fixture is still live, not after cleanup.
                        marker = check.cwd / "reported"
                        pid = marker.read_text(encoding="ascii") if marker.exists() else ""
                        error = check.cwd / "fixture-error"
                        receipts = {}
                        for pattern in ("receipt-*.json", "resumed-*.json"):
                            for path in check.cwd.glob(pattern):
                                try:
                                    child = json.loads(path.read_bytes())["pid"]
                                    receipts[path.name] = {"pid": child, "live": psutil.pid_exists(child)}
                                except (KeyError, TypeError, ValueError, OSError):
                                    receipts[path.name] = "unreadable"
                        check.record("resume fixture at failure", initial_report_pid=pid or None,
                                     initial_pid_live=psutil.pid_exists(int(pid)) if pid.isdecimal() else None,
                                     recovery_receipts=receipts,
                                     fixture_error=error.read_text(encoding="utf-8") if error.exists() else None)
                        raise

                try:
                    check.finish(exercise)
                finally:
                    cleanup_servers(check)

        retry_timeout(args.out / mode, attempt)


if __name__ == "__main__":
    main()
