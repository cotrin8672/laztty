# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise automatically and explicitly named sessions through real Windows clients."""

import argparse
import ctypes
from contextlib import nullcontext
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from typing import NamedTuple

import psutil

from build_windows import VERSION, binary_arch, stage_conpty
from check_resize_windows import check_restored_grips
from win32_harness import (
    ROOT,
    activate,
    capture,
    chord,
    close,
    color_bounds,
    command,
    executable,
    find_window,
    nushell_executable,
    type_keys,
    type_text,
    wait_file,
    wait_until,
)


READY = {"B": (39, 127, 194), "C": (176, 67, 119), "D": (34, 149, 88), "E": (174, 108, 40)}
HISTORY = (163, 83, 185)
TAIL = (36, 155, 161)
BEFORE_RESUME = (185, 146, 61)
EDITOR = (202, 81, 46)
AFTER_EDITOR = (58, 152, 203)
F2, F4 = 0x71, 0x73
USER = ctypes.windll.user32


def paint(color):
    return "\x1b[48;2;%d;%d;%dm        \x1b[0m" % color


def fixture_program(root):
    import msvcrt

    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    name = (root / "next-pane").read_text()
    output = sys.stdout.buffer
    grid = None
    key_count = 0
    wrote_output = False
    until = time.monotonic() + 240
    while time.monotonic() < until:
        size = tuple(os.get_terminal_size())
        if grid != size:
            grid = size
            output.write(("\x1b[H\x1b[?25l" + paint(READY[name])).encode())
            output.flush()
            (root / f"{name}-state.json").write_text(json.dumps({
                "pid": os.getpid(), "cwd": os.getcwd(), "grid": grid,
            }))
        if name == "B" and not wrote_output and (root / "emit-B").exists():
            # Earlier rows are outside the viewport when the final marker is shown.
            past = "".join(f"{paint(HISTORY)} detached B {n:03}\r\n" for n in range(120))
            last = "".join(f"detached B {n:03}\r\n" for n in range(120, 155))
            # Send both OSC terminators while no GUI is attached. The two
            # blocks must touch after reattach, without consuming a cell.
            resume = "\x1b]7577;?\x07\x1b]7577;ignored\x1b\\"
            output.write(("\x1b[0m\r\n" + past + last + paint(BEFORE_RESUME) + resume
                          + paint(TAIL) + " detached B 155").encode())
            output.flush()
            (root / "B-output-complete").touch()
            wrote_output = True
        if msvcrt.kbhit() and msvcrt.getwch() == "x":
            key_count += 1
            (root / f"{name}-keys.txt").write_text(str(key_count))
        if (root / f"exit-{name}").exists():
            (root / f"{name}-exited").touch()
            return
        time.sleep(.008)
    raise RuntimeError(f"Fixture {name} exceeded its deadline")


class DesktopProcess:
    """Keep the native process handle for the exit status, even after the PID is gone."""

    def __init__(self, desktop, binary, args, cwd, env, log):
        from distribution_desktop import window

        info = window.ProcessInfo()
        window.start_on_desktop(info, desktop, binary, [binary, *args], cwd, env, log)
        window.close_handle(info.thread)
        self.pid = info.pid
        self.handle = info.process
        self.returncode = None

    def wait(self, timeout):
        from distribution_desktop import window

        if self.returncode is None:
            status = window.wait_process(self.handle, int(timeout * 1000))
            if status == window.WAIT_TIMEOUT:
                raise subprocess.TimeoutExpired("private desktop client", timeout)
            if status != 0:
                raise ctypes.WinError(ctypes.get_last_error())
            code = wintypes.DWORD()
            window.check(window.get_exit_code(self.handle, ctypes.byref(code)))
            self.returncode = code.value
            self.close()
        return self.returncode

    def close(self):
        """Release the owned process handle, including after an interrupted wait."""
        from distribution_desktop import window

        if self.handle is not None:
            window.check(window.close_handle(self.handle))
            self.handle = None

    def poll(self):
        try:
            return self.wait(0)
        except subprocess.TimeoutExpired:
            return None

    def terminate(self):
        from _winapi import ERROR_ACCESS_DENIED, STILL_ACTIVE
        from distribution_desktop import window

        if self.poll() is not None or window.terminate(self.handle, 1):
            return
        # use_last_error=True: save TerminateProcess's error before another Win32 call.
        error = ctypes.get_last_error()
        code = wintypes.DWORD()
        # As in subprocess.Popen.terminate, ACCESS_DENIED can mean the process
        # has exited. Its handle need not be signaled yet. Leave it open for wait().
        if (error == ERROR_ACCESS_DENIED and window.get_exit_code(self.handle, ctypes.byref(code))
                and code.value != STILL_ACTIVE):
            return
        raise ctypes.WinError(error)

    kill = terminate


class Client(NamedTuple):
    process: subprocess.Popen | DesktopProcess
    hwnd: int

    @property
    def private(self):
        return isinstance(self.process, DesktopProcess)

    def key(self, vk):
        if self.private:
            from check_kitty_keyboard_windows import tap
            tap(self.hwnd, vk)
        else:
            chord(self.hwnd, vk)

    def text(self, text):
        (type_text if self.private else type_keys)(self.hwnd, text)

    def image(self):
        if self.private:
            from distribution_desktop.window import capture_client
            return capture_client(self.hwnd)
        return capture(self.hwnd).convert("RGB")


def submit(client, text):
    client.text(text)
    client.key(0x0D)


def for_json(path):
    def read():
        try:
            return json.loads(path.read_text(encoding="utf-8-sig"))
        except (FileNotFoundError, PermissionError, json.JSONDecodeError):
            return None
    return wait_until(read, 8, path.name)


def show_color(client, color, description):
    def rendered():
        frame = client.image()
        colors = frame.getcolors(frame.width * frame.height)
        return frame if any(count >= 20 and pixel == color for count, pixel in colors) else None
    return wait_until(rendered, 8, description)


class Check:
    def __init__(self, binary, root, output):
        self.binary = binary
        self.root = root
        self.output = output
        self.output.mkdir(parents=True, exist_ok=True)
        self.cwd = root / "日本語 work"
        self.cwd.mkdir()
        self.desktop = None
        self.launches = []
        self.children = []
        self.report = {
            "binary": str(binary),
            "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
            "events": [],
        }
        self.env = dict(os.environ, XDG_CONFIG_HOME=str(root / "xdg"))
        fixture = [sys.executable, str(Path(__file__).resolve()), "--fixture", str(root)]
        self.profile = root / "test.ts"
        argv = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in fixture)
        self.profile.write_text(f"""import {{ action, config, keymap }} from "laztty";
import {{ DefaultSidebar }} from "laztty/defaults";

keymap.set("n", "<F2>", action.splitPane("right"));
keymap.set("n", "<F4>", action.newTab());
keymap.set("n", "<F5>", action.activateTab(0));
keymap.set("n", "<F6>", action.activateTab(1));
keymap.set("n", "<F7>", action.scrollLines(-30));
keymap.set("n", "<F8>", action.scrollLines(30));
config({{
  script: {{ timeLimit: 1000 }},
  shell: {{ program: [{argv}] }},
  font: {{ family: "Cascadia Mono", size: 12 }},
  sidebar: {{ render: DefaultSidebar }},
}});
""", encoding="utf-8")

    def record(self, stage, **data):
        self.report["events"].append(dict(stage=stage, **data))
        print(stage, data, flush=True)

    def open(self, label, args, cwd, *, foreground=True, desktop=None):
        log = self.output / f"{label}-stderr.txt"
        desktop = desktop or self.desktop
        env = self.env
        if desktop and self.report.get("managed_server"):
            # A window can disappear before the process finishes. Retain its
            # exit decision even when the normal GUI exit status will be zero.
            env = dict(env, RUST_LOG="warn,laztty::window_lifetime=debug",
                       LAZTTY_LOG_FILE=str(self.output / f"{label}-lifetime.log"))
        if desktop is None:
            with log.open("wb") as err:
                process = subprocess.Popen([self.binary, *args], cwd=cwd, env=env,
                                           stdout=subprocess.DEVNULL, stderr=err)
        else:
            process = DesktopProcess(desktop, self.binary, args, cwd, env, log)
        self.launches.append(Client(process, 0))

        def window():
            if process.poll() is not None:
                raise RuntimeError(f"{label} exited {process.returncode} before showing a window")
            return find_window(process.pid, "LazttyWindow")

        hwnd, owner = wait_until(window, 45, f"{label} HWND")
        assert owner == process.pid, (label, owner, process.pid)
        client = Client(process, hwnd)
        self.launches[-1] = client
        if foreground and client.private:
            from check_kitty_keyboard_windows import attached_keyboard, focus
            with attached_keyboard(USER.GetWindowThreadProcessId(hwnd, None)):
                focus(hwnd)
                USER.SendMessageW(hwnd, 0x86, 1, 0)  # WM_NCACTIVATE
                USER.SendMessageW(hwnd, 0x07, 0, 0)  # WM_SETFOCUS
        elif foreground:
            activate(hwnd)
        # DWM extended frame bounds are physical, even on a scaled monitor.
        from distribution_desktop.window import check, send, set_thread_dpi
        old_context = check(set_thread_dpi(ctypes.c_void_p(-4)))  # Per-monitor DPI aware v2
        try:
            check_restored_grips(hwnd, label, self.record, send)
        except (AssertionError, OSError, RuntimeError):
            # Capture process state before finish()/cleanup closes our clients.
            status = process.poll()
            live = bool(USER.IsWindow(hwnd))
            settled_status = status
            if not live and status is None:
                # Post-failure only: never retry a hit or change its expectation.
                try:
                    settled_status = process.wait(1)
                except subprocess.TimeoutExpired:
                    pass
            servers = []
            for c in self.launches:
                if not c.hwnd and c.process.poll() is None:
                    try:
                        peers = psutil.Process(c.process.pid).children(recursive=True)
                        servers.append((c.process.pid, [(p.pid, p.name()) for p in peers]))
                    except psutil.Error:
                        servers.append((c.process.pid, None))
            self.record("resize grip failure", label=label, hwnd=hwnd, pid=process.pid,
                        client_exit=status, settled_client_exit=settled_status,
                        hwnd_live=live, live_managed_server_children=servers)
            raise
        finally:
            check(set_thread_dpi(old_context))
        return client

    def detach(self, client, force=False):
        if force:
            assert client.process.poll() is None and USER.IsWindow(client.hwnd)
            client.process.kill()
        elif not USER.PostMessageW(client.hwnd, 0x0010, 0, 0):
            raise ctypes.WinError()
        status = client.process.wait(10)
        assert (status != 0) == force, status
        wait_until(lambda: not USER.IsWindow(client.hwnd), 5, "client HWND destroyed")
        self.record("GUI closed", pid=client.process.pid, forced=force, exit_code=status)

    def cli(self, *args, required=True):
        result = subprocess.run([self.binary, "session", *args], cwd=self.root, env=self.env,
                                capture_output=True, text=True, encoding="utf-8", errors="replace",
                                timeout=12)
        if required:
            assert result.returncode == 0, (args, result.returncode, result.stdout, result.stderr)
        return result

    def listed(self, name):
        result = self.cli("list")
        names = json.loads(result.stdout)
        assert isinstance(names, list) and all(isinstance(n, str) for n in names), result.stdout
        return name in names

    def next_pane(self, name):
        (self.root / "next-pane").write_text(name)

    def child(self, name):
        proof = for_json(self.root / f"{name}-state.json")
        process = psutil.Process(proof["pid"])
        assert Path(proof["cwd"]).samefile(self.cwd), proof
        assert process.is_running() and Path(process.exe()).samefile(sys._base_executable), proof
        self.children.append(process)
        return process, proof["grid"]

    def shell(self, client, label):
        submit(client, f"{{pid: $nu.pid, value: $session_proof, cwd: $env.PWD, "
               f"grid: (term size)}} | to json | save -f {label}.json")
        proof = for_json(self.cwd / f"{label}.json")
        assert Path(proof["cwd"]).samefile(self.cwd), proof
        return proof

    def hit(self, client, name, count):
        client.key(ord("X"))
        assert wait_file(self.root / f"{name}-keys.txt", str(count)) == str(count)

    def cleanup(self, name=None):
        for client in reversed(self.launches):
            close(client.process, client.hwnd)
        if name and self.report.get("session_started") and not self.report.get("session_closed"):
            try:
                result = self.cli("close", name, required=False)
                self.report["cleanup"] = {"session_close_exit": result.returncode, "stderr": result.stderr}
            except subprocess.TimeoutExpired:
                self.report["cleanup"] = {"session_close_timeout": True}
        for process in self.children:
            try:
                if process.is_running():
                    process.terminate()
                    process.wait(5)
            except (psutil.NoSuchProcess, psutil.TimeoutExpired):
                pass

    def finish(self, run, name=None):
        try:
            run()
        except Exception as error:
            self.report["error"] = repr(error)
            for client in reversed(self.launches):
                if client.hwnd and USER.IsWindow(client.hwnd) and (
                        client.private or USER.GetForegroundWindow() == client.hwnd):
                    try:
                        client.image().save(self.output / "failure.png")
                    except (OSError, RuntimeError):
                        pass
                    break
            self.report["fixture_processes"] = [
                {"pid": child.pid, "alive": child.is_running()} for child in self.children
            ]
            raise
        finally:
            try:
                self.cleanup(name or self.report.get("session"))
            finally:
                (self.output / "result.json").write_text(
                    json.dumps(self.report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
                )


def isolated_check(source, root, output):
    from distribution_desktop import server

    if server.is_split(source):
        binary = server.copy_package(source, root)
        check = Check(binary, root, output)
        check.report["sha256"] = server.build_id(binary)
        check.record("isolated package", source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
                     conpty=VERSION)
    else:
        # session_pipe/build.rs hashes the entire image. A plain copy would share
        # the user's pipe even with a different LOCALAPPDATA and a random name.
        image = source.read_bytes()
        binary = root / "laztty.exe"
        binary.write_bytes(image + secrets.token_bytes(32))
        stage_conpty(root, binary_arch(image))
        check = Check(binary, root, output)
        original = hashlib.sha256(image).hexdigest()
        if check.report["sha256"] == original:
            raise RuntimeError("Failed to isolate the fixture's session pipe")
        check.record("isolated binary", source_sha256=original, conpty=VERSION)
    for key in list(check.env):
        if key.upper().startswith("LAZTTY_") or key.upper() == "OSC7577_TOKEN":
            del check.env[key]
    for key in ("LOCALAPPDATA", "APPDATA", "XDG_CONFIG_HOME"):
        directory = root / key
        directory.mkdir()
        check.env[key] = str(directory)
    check.servers = server.server_images(binary, check.env, check.report["sha256"])
    return check


def start_managed_server(check, desktop, label, *, ssh_share=False):
    """Hosted runners forbid job breakaway. Keep the real server in the test job."""
    if not check.report.get("managed_server"):
        return
    from distribution_desktop import server

    args = ["__session-server"]
    if ssh_share:
        args.append("--ssh-share")
    build = check.report["sha256"]
    image = server.server_image(check.binary, check.env, build, ssh_share=ssh_share)
    server.require_no_server(build, ssh_share=ssh_share)
    process = DesktopProcess(desktop, image, args, check.root,
                             check.env, check.output / f"{label}-server.txt")
    check.launches.append(Client(process, 0))
    server.wait_listening(process, build, ssh_share=ssh_share)
    check.record("managed server ready on isolated pipe", pid=process.pid, label=label)


def serves(check, exe):
    from distribution_desktop import server

    images = getattr(check, "servers", (check.binary,))
    return any(server.same_image(exe, image) for image in images)


def fixture_server(process, check):
    return (serves(check, process.exe())
            and process.cmdline()[1:] in (["__session-server"], ["__session-server", "--detached"]))


def stop_server(check, process):
    if not process.is_running() or not fixture_server(process, check):
        raise RuntimeError("Refusing to stop an unverified server")
    process.kill()
    process.wait(10)


def cleanup_servers(check):
    # A CLI command can auto-start a server before any workspace is published.
    names = {Path(image).name.casefold() for image in getattr(check, "servers", (check.binary,))}
    for process in psutil.process_iter(["exe"]):
        if (process.info["exe"] and Path(process.info["exe"]).name.casefold() in names
                and serves(check, process.info["exe"])):
            try:
                if fixture_server(process, check):
                    stop_server(check, process)
            except psutil.NoSuchProcess:
                pass


def attach(check, name, label):
    return check.open(label, ["session", "attach", name, "--config-file", check.profile], check.root)


def assert_shell(current, original, columns):
    assert (current["pid"], current["value"]) == (original["pid"], original["value"]), current
    assert current["grid"]["columns"] == columns, (current, columns)


def click_fraction(client, fraction):
    rect = wintypes.RECT()
    USER.GetClientRect(client.hwnd, ctypes.byref(rect))
    x = int(rect.right * fraction)
    y = rect.bottom // 2
    point = x | (y << 16)
    screen = wintypes.POINT(x, y)
    USER.ClientToScreen(client.hwnd, ctypes.byref(screen))
    if not client.private:
        USER.SetCursorPos(screen.x, screen.y)
    for message, buttons in ((0x200, 0), (0x201, 1), (0x202, 0)):
        if client.private:
            if not USER.PostMessageW(client.hwnd, message, buttons, point):
                raise ctypes.WinError()
        else:
            USER.SendMessageW(client.hwnd, message, buttons, point)
    time.sleep(.2)  # allow the focus change to round-trip through the session server


def scroll_history(client, notches):
    if client.private:
        # The isolated desktop cannot own the physical pointer. Exercise the
        # same history via a bound action without moving the user's mouse.
        assert abs(notches) == 10
        client.key(0x76 if notches > 0 else 0x77)
        return
    rect = wintypes.RECT()
    USER.GetClientRect(client.hwnd, ctypes.byref(rect))
    point = wintypes.POINT(rect.right * 3 // 4, rect.bottom // 2)
    USER.ClientToScreen(client.hwnd, ctypes.byref(point))
    USER.SendMessageW(client.hwnd, 0x20a, ((notches * 120) & 0xffff) << 16,
                      (point.x & 0xffff) | ((point.y & 0xffff) << 16))


def managed(check):
    name = f"e2e-{secrets.token_hex(6)}"
    value = f"session-state-{name}"
    editor_text = f"unsaved-{name}"
    disk_text = "original on disk"
    draft = check.cwd / "draft.txt"
    draft.write_text(disk_text + "\n")
    (check.cwd / "startup.nu").write_text("'ready' | save -f shell-ready.txt")
    nu = nushell_executable()
    nvim = executable("nvim")
    assert not check.listed(name), name
    check.report.update(session=name, session_started=True)
    first = check.open("create", [
        "session", "new", name, "--config-file", check.profile, "--cwd", check.cwd,
        "--", nu, "-n", "--no-history", "-e", "source startup.nu",
    ], check.root)
    wait_file(check.cwd / "shell-ready.txt", "ready")
    # Posted WM_CHAR text and its following Return must reach the pane in order.
    for marker in ("first", "second"):
        command(first.hwnd, f"'{marker}' | save -f native-{marker}.txt")
    for marker in ("first", "second"):
        assert wait_file(check.cwd / f"native-{marker}.txt") == marker
    check.record("standalone text and Return preserved command order")

    submit(first, f"let session_proof = '{value}'")
    original = check.shell(first, "shell-initial")
    assert original["value"] == value, original
    shell = psutil.Process(original["pid"])
    check.children.append(shell)
    assert Path(shell.exe()).samefile(nu)
    assert shell.ppid() != first.process.pid, "managed child belongs to the GUI"
    columns = original["grid"]["columns"]
    check.record("named session created", gui=first.process.pid, child=shell.pid,
                 child_parent=shell.ppid(), grid=original["grid"])
    assert check.listed(name)

    check.next_pane("B")
    first.key(F2)
    b, split = check.child("B")
    assert 0 < split[0] < columns, (split, columns)
    show_color(first, READY["B"], "visible split pane")
    click_fraction(first, .25)
    left = check.shell(first, "shell-split")
    assert left["grid"]["columns"] + split[0] == columns - 1, (left, split)
    assert_shell(left, original, left["grid"]["columns"])
    click_fraction(first, .75)
    check.hit(first, "B", 1)

    check.next_pane("C")
    first.key(F4)
    c, tab_grid = check.child("C")
    assert tab_grid[0] == columns, tab_grid
    show_color(first, READY["C"], "visible second tab")
    check.hit(first, "C", 1)
    check.detach(first)
    assert all(p.is_running() for p in (shell, b, c))
    assert check.listed(name)
    (check.root / "emit-B").touch()
    wait_until((check.root / "B-output-complete").exists, 10, "output completed while detached")

    second = attach(check, name, "attach-after-close")
    show_color(second, READY["C"], "restored selected tab")
    check.hit(second, "C", 2)
    second.key(0x74)  # F5 selects the first tab
    click_fraction(second, .75)
    tail = show_color(second, TAIL, "last detached output")
    tail.save(check.output / "detached-tail.png")
    before, after = color_bounds(tail, BEFORE_RESUME), color_bounds(tail, TAIL)
    assert before and after and before[1::2] == after[1::2] and before[2] == after[0], (before, after)
    width = after[2] - after[0]
    assert before[2] - before[0] == width, (before, after)
    check.record("OSC 7577 consumed no cells during detach", pane=b.pid, block_width=width)
    scroll_history(second, 10)
    show_color(second, HISTORY, "earlier detached output").save(check.output / "detached-history.png")
    scroll_history(second, -10)
    show_color(second, TAIL, "return from detached history")
    check.hit(second, "B", 2)
    click_fraction(second, .25)
    assert_shell(check.shell(second, "shell-after-close"), original, left["grid"]["columns"])
    check.record("normal detach preserved both tabs, child PIDs, shell state and detached history",
                 shell=shell.pid, split=b.pid, tab=c.pid)

    ready = 'call writefile([v:servername, string(getpid())], "editor-ready.txt")'
    # Only the prompt after Neovim exits may display this color. Waiting for the
    # process alone can send the next command while Nu still restores input mode.
    prompt = paint(AFTER_EDITOR).replace("\x1b", r"\e")
    submit(second, f"^'{Path(nvim).as_posix()}' --clean -i NONE -n draft.txt -c '{ready}'; "
           f'$env.PROMPT_COMMAND = {{|| "{prompt}" }}')
    server, editor_pid = wait_file(check.cwd / "editor-ready.txt").splitlines()
    editor = psutil.Process(int(editor_pid))
    check.children.append(editor)

    def editor_state():
        query = "json_encode([getpid(), getbufline('%', 1, '$'), &modified])"
        result = subprocess.run([nvim, "--headless", "--server", server, "--remote-expr", query],
                                text=True, encoding="utf-8", capture_output=True, timeout=6, check=True)
        return json.loads((result.stdout + result.stderr).strip())

    edited = [editor.pid, [disk_text + editor_text], 1]
    second.text(f"A{editor_text}")
    second.key(0x1B)
    wait_until(lambda: editor_state() == edited, 6, "modified editor buffer")
    color = "%02x%02x%02x" % EDITOR
    submit(second, f":set termguicolors | highlight SessionProof guibg=#{color} "
           f"| call matchadd('SessionProof', '{editor_text}')")
    show_color(second, EDITOR, "painted unsaved editor buffer before disconnect")
    assert draft.read_text().strip() == disk_text
    second.key(0x75)  # F6 selects the second tab
    check.hit(second, "C", 3)
    check.detach(second, force=True)
    assert all(p.is_running() for p in (shell, b, c, editor))
    (check.root / "exit-B").touch()
    wait_until((check.root / "B-exited").exists, 5, "hidden pane exited without a GUI")
    status = b.wait(8)
    assert status in (None, 0), status
    assert check.listed(name)

    third = attach(check, name, "attach-after-kill")
    show_color(third, READY["C"], "second tab after forced disconnect")
    check.hit(third, "C", 4)
    third.key(0x74)  # F5 selects the first tab
    show_color(third, EDITOR, "painted unsaved editor buffer after reconnect").save(
        check.output / "reattached-editor.png"
    )
    assert editor.is_running() and editor_state() == edited
    assert draft.read_text().strip() == disk_text
    submit(third, ":wq")
    assert wait_file(draft, editor_text) == disk_text + editor_text
    editor.wait(8)
    show_color(third, AFTER_EDITOR, "Nushell prompt after Neovim exited")
    recovered = check.shell(third, "shell-after-kill")
    assert_shell(recovered, original, columns)
    check.record("forced disconnect preserved Neovim and the hidden split disappeared",
                 shell=shell.pid, editor=editor.pid, remaining_tab=c.pid, grid=recovered["grid"])
    check.detach(third)
    assert check.listed(name)
    check.cli("close", name)
    wait_until(lambda: not check.listed(name), 7, "closed session removed from list")
    wait_until(lambda: not shell.is_running() and not c.is_running(), 8, "session children reaped")
    check.report["session_closed"] = True
    check.record("explicit close removed the session and reaped its remaining children", name=name)


def ordinary(check, *, baseline=False):
    check.next_pane("D")
    client = check.open("ordinary", ["--config-file", check.profile, "--cwd", check.cwd], check.root)
    primary, full = check.child("D")
    if baseline:
        assert client.process.pid in {p.pid for p in primary.parents()}
    else:
        name, = json.loads(check.cli("list").stdout)
        assert name and primary.environ()["LAZTTY_SESSION"] == name
        check.report.update(session=name, session_started=True)
        # The first GUI may itself have started the independent server.
        owner = next(parent for parent in primary.parents() if serves(check, parent.exe()))
        assert fixture_server(owner, check) and owner.pid != client.process.pid
    show_color(client, READY["D"], "initial pane")
    check.next_pane("E")
    client.key(F2)
    split, half = check.child("E")
    assert 0 < half[0] < full[0], (half, full)
    show_color(client, READY["E"], "visible split")
    check.hit(client, "E", 1)
    check.detach(client)
    if baseline:
        wait_until(lambda: not primary.is_running() and not split.is_running(), 8, "direct children reaped")
        check.record("pre-server baseline reaped both children on GUI close", full=full, split=half)
        return

    assert primary.is_running() and split.is_running() and check.listed(name)
    assert split.environ()["LAZTTY_SESSION"] == name and owner in split.parents()
    attached = attach(check, name, "reattach")
    show_color(attached, READY["E"], "reattached split")
    check.hit(attached, "E", 2)
    click_fraction(attached, .4)  # focus the left pane before comparing its undimmed color
    show_color(attached, READY["D"], "reattached first pane")
    check.hit(attached, "D", 1)
    assert primary.is_running() and split.is_running()
    check.detach(attached)
    check.cli("close", name)
    wait_until(lambda: not primary.is_running() and not split.is_running(), 8, "ordinary children reaped")
    assert not check.listed(name)
    check.report["session_closed"] = True
    check.record("ordinary launch preserved both panes until explicit close", name=name,
                 primary=primary.pid, split=split.pid, full=full, half=half)


def run(args, desktop):
    if args.baseline:
        with tempfile.TemporaryDirectory(prefix="laztty-baseline-e2e-") as folder:
            check = Check(args.baseline.resolve(), Path(folder), args.out / "baseline")
            check.desktop = desktop
            check.finish(lambda: ordinary(check, baseline=True))
    for label, scenario in (("ordinary", ordinary), ("managed", managed)):
        with tempfile.TemporaryDirectory(prefix=f"laztty-{label}-e2e-", ignore_cleanup_errors=True) as folder:
            check = isolated_check(args.binary, Path(folder).resolve(), args.out / label)
            check.desktop = desktop
            try:
                check.finish(lambda: scenario(check))
            finally:
                cleanup_servers(check)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--baseline", type=Path, help="repeat the direct control on a pre-server release")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/session-server")
    parser.add_argument("--private-desktop", action="store_true",
                        help="use PrintWindow and posted input on a separate desktop")
    parser.add_argument("--fixture", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.fixture:
        fixture_program(args.fixture)
        sys.exit()

    sys.stdout.reconfigure(encoding="utf-8")
    USER.SetProcessDPIAware()
    from check_kitty_keyboard_windows import private_desktop
    previous = None if args.private_desktop else USER.GetForegroundWindow()
    try:
        with private_desktop() if args.private_desktop else nullcontext((None, None)) as (desktop, _):
            run(args, desktop)
    finally:
        if previous and USER.IsWindow(previous):
            USER.SetForegroundWindow(previous)
