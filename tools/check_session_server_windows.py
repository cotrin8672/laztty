# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise a named session through real Windows clients and check direct launch as a control."""

import argparse
import ctypes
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

from check_resize_windows import frame_geometry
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
    wait_file,
    wait_until,
)


READY = {"B": (39, 127, 194), "C": (176, 67, 119), "D": (34, 149, 88), "E": (174, 108, 40)}
HISTORY = (163, 83, 185)
TAIL = (36, 155, 161)
BEFORE_RESUME = (185, 146, 61)
EDITOR = (202, 81, 46)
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
    until = time.monotonic() + 180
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
                raise ctypes.WinError()
            code = wintypes.DWORD()
            window.check(window.get_exit_code(self.handle, ctypes.byref(code)))
            self.returncode = code.value
            window.close_handle(self.handle)
        return self.returncode

    def poll(self):
        try:
            return self.wait(0)
        except subprocess.TimeoutExpired:
            return None

    def terminate(self):
        from distribution_desktop import window

        if self.poll() is None and not window.terminate(self.handle, 1) and self.poll() is None:
            raise ctypes.WinError()

    kill = terminate


class Client(NamedTuple):
    process: subprocess.Popen | DesktopProcess
    hwnd: int


def submit(client, text):
    type_keys(client.hwnd, text)
    chord(client.hwnd, 0x0D)


def for_json(path):
    def read():
        try:
            return json.loads(path.read_text(encoding="utf-8-sig"))
        except (FileNotFoundError, PermissionError, json.JSONDecodeError):
            return None
    return wait_until(read, 8, path.name)


def show_color(client, color, description):
    def rendered():
        frame = capture(client.hwnd).convert("RGB")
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
        self.launches = []
        self.children = []
        self.report = {
            "binary": str(binary),
            "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
            "events": [],
        }
        self.env = dict(os.environ, XDG_CONFIG_HOME=str(root / "xdg"))
        fixture = [sys.executable, str(Path(__file__).resolve()), "--fixture", str(root)]
        self.profile = root / "test.lua"
        argv = ", ".join(json.dumps(arg, ensure_ascii=False) for arg in fixture)
        self.profile.write_text(f"""local act = require('laztty').action
return {{
  default_prog = {{ {argv} }}, font = 'Cascadia Mono', font_size = 12,
  keys = {{
    {{ key = 'F2', action = act.SplitPane {{ direction = 'Right' }} }},
    {{ key = 'F4', action = act.SpawnTab }},
    {{ key = 'F5', action = act.activate_tab(0) }},
    {{ key = 'F6', action = act.activate_tab(1) }},
  }}
}}
""", encoding="utf-8")

    def record(self, stage, **data):
        self.report["events"].append(dict(stage=stage, **data))
        print(stage, data, flush=True)

    def open(self, label, args, cwd, *, foreground=True, desktop=None):
        log = self.output / f"{label}-stderr.txt"
        if desktop is None:
            with log.open("wb") as err:
                process = subprocess.Popen([self.binary, *args], cwd=cwd, env=self.env,
                                           stdout=subprocess.DEVNULL, stderr=err)
        else:
            process = DesktopProcess(desktop, self.binary, args, cwd, self.env, log)
        self.launches.append(Client(process, 0))

        def window():
            if process.poll() is not None:
                raise RuntimeError(f"{label} exited {process.returncode} before showing a window")
            return find_window(process.pid, "LazttyWindow")

        hwnd, owner = wait_until(window, 20, f"{label} HWND")
        assert owner == process.pid, (label, owner, process.pid)
        client = Client(process, hwnd)
        self.launches[-1] = client
        if foreground:
            activate(hwnd)
        geometry = frame_geometry(hwnd)
        # The RESIZE profile exposes native resize grips on all three top targets.
        assert geometry["top hit tests"][1] == 12, (label, geometry)  # HTTOP
        assert (geometry["corners"][0], geometry["corners"][-1]) == (13, 14), (label, geometry)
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
        chord(client.hwnd, ord("X"))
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
                if (client.hwnd and not isinstance(client.process, DesktopProcess)
                        and USER.GetForegroundWindow() == client.hwnd):
                    try:
                        capture(client.hwnd).save(self.output / "failure.png")
                    except (OSError, RuntimeError):
                        pass
                    break
            self.report["fixture_processes"] = [
                {"pid": child.pid, "alive": child.is_running()} for child in self.children
            ]
            raise
        finally:
            try:
                self.cleanup(name)
            finally:
                (self.output / "result.json").write_text(
                    json.dumps(self.report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
                )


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
    USER.SetCursorPos(screen.x, screen.y)
    for message, buttons in ((0x200, 0), (0x201, 1), (0x202, 0)):
        USER.SendMessageW(client.hwnd, message, buttons, point)
    time.sleep(.2)  # allow the focus change to round-trip through the session server


def scroll_history(client, notches):
    rect = wintypes.RECT()
    USER.GetClientRect(client.hwnd, ctypes.byref(rect))
    point = wintypes.POINT(rect.right * 3 // 4, rect.bottom // 2)
    USER.ClientToScreen(client.hwnd, ctypes.byref(point))
    USER.SendMessageW(client.hwnd, 0x20a, ((notches * 120) & 0xffff) << 16,
                      (point.x & 0xffff) | ((point.y & 0xffff) << 16))


def managed(check, name):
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
    chord(first.hwnd, F2)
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
    chord(first.hwnd, F4)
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
    chord(second.hwnd, 0x74)  # F5 selects the first tab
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
    submit(second, f"^'{Path(nvim).as_posix()}' --clean -i NONE -n draft.txt -c '{ready}'")
    server, editor_pid = wait_file(check.cwd / "editor-ready.txt").splitlines()
    editor = psutil.Process(int(editor_pid))
    check.children.append(editor)

    def editor_state():
        query = "json_encode([getpid(), getbufline('%', 1, '$'), &modified])"
        result = subprocess.run([nvim, "--headless", "--server", server, "--remote-expr", query],
                                text=True, encoding="utf-8", capture_output=True, timeout=6, check=True)
        return json.loads((result.stdout + result.stderr).strip())

    edited = [editor.pid, [disk_text + editor_text], 1]
    type_keys(second.hwnd, f"A{editor_text}")
    chord(second.hwnd, 0x1B)
    wait_until(lambda: editor_state() == edited, 6, "modified editor buffer")
    color = "%02x%02x%02x" % EDITOR
    submit(second, f":set termguicolors | highlight SessionProof guibg=#{color} "
           f"| call matchadd('SessionProof', '{editor_text}')")
    show_color(second, EDITOR, "painted unsaved editor buffer before disconnect")
    assert draft.read_text().strip() == disk_text
    chord(second.hwnd, 0x75)  # F6 selects the second tab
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
    chord(third.hwnd, 0x74)  # F5 selects the first tab
    show_color(third, EDITOR, "painted unsaved editor buffer after reconnect").save(
        check.output / "reattached-editor.png"
    )
    assert editor.is_running() and editor_state() == edited
    assert draft.read_text().strip() == disk_text
    submit(third, ":wq")
    assert wait_file(draft, editor_text) == disk_text + editor_text
    editor.wait(8)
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


def direct(check):
    check.next_pane("D")
    client = check.open("direct", ["--config-file", check.profile, "--cwd", check.cwd], check.root)
    primary, full = check.child("D")
    assert client.process.pid in {p.pid for p in primary.parents()}, (primary.pid, client.process.pid)
    show_color(client, READY["D"], "direct pane")
    check.next_pane("E")
    chord(client.hwnd, F2)
    split, half = check.child("E")
    assert 0 < half[0] < full[0], (half, full)
    show_color(client, READY["E"], "direct split")
    check.hit(client, "E", 1)
    check.detach(client)
    wait_until(lambda: not primary.is_running() and not split.is_running(), 8, "direct children reaped")
    check.record("direct launch closed both child processes with the last GUI", full=full, split=half)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/laztty.exe")
    parser.add_argument("--baseline", type=Path, help="repeat the direct control on a pre-server release")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/session-server")
    parser.add_argument("--fixture", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.fixture:
        fixture_program(args.fixture)
        sys.exit()

    sys.stdout.reconfigure(encoding="utf-8")
    USER.SetProcessDPIAware()
    previous = USER.GetForegroundWindow()
    try:
        for label, binary in [("direct", args.binary), ("baseline", args.baseline)]:
            if binary:
                with tempfile.TemporaryDirectory(prefix=f"laztty-{label}-e2e-", ignore_cleanup_errors=True) as folder:
                    check = Check(binary.resolve(), Path(folder), args.out / label)
                    check.finish(lambda: direct(check))
        with tempfile.TemporaryDirectory(prefix="laztty-session-e2e-", ignore_cleanup_errors=True) as folder:
            name = f"e2e-{secrets.token_hex(6)}"
            check = Check(args.binary.resolve(), Path(folder), args.out / "managed")
            check.finish(lambda: managed(check, name), name)
    finally:
        if previous and USER.IsWindow(previous):
            USER.SetForegroundWindow(previous)
