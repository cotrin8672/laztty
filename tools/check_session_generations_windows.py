# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise a ZIP upgrade and rollback through public session commands on a private desktop."""

import argparse
from contextlib import contextmanager
import ctypes
import json
import os
from pathlib import Path
import secrets
import shutil
import time
from tempfile import TemporaryDirectory
from types import SimpleNamespace

import psutil

from check_kitty_keyboard_windows import private_desktop
from check_session_server_windows import DesktopProcess, USER
from check_workspace_recovery_windows import cleanup_servers, shells, stop_server, workspace
from distribution_desktop.bundle import extract, loaded_runtime, sha256, verify_archive
from package_windows import RUNTIME_MANIFEST, runtime_manifest
from win32_harness import find_window, wait_until


SHELL = (Path(os.environ["SystemRoot"]) / "System32/cmd.exe").resolve()


def generations(root, archive):
    original = root / "original"
    digest = sha256(archive)
    binaries = extract(archive, original)
    view = original / "laztty-view.exe"
    binaries[view.name] = {"path": str(view), "sha256": sha256(view)}
    hashes = {name: entry["sha256"] for name, entry in binaries.items()}
    if hashes != json.loads((original / RUNTIME_MANIFEST).read_bytes()):
        raise RuntimeError("Runtime manifest does not describe the ZIP binaries")
    verify_archive(archive, None, {"archive": {"sha256": digest}, "binaries": binaries})
    # The pipe namespace includes the image digest, not LOCALAPPDATA.
    for process in psutil.process_iter(["name"]):
        try:
            if (process.info["name"] or "").lower() == "laztty.exe" and (
                process.cmdline()[1:] == ["__session-server"]
                and sha256(Path(process.exe())) == hashes["laztty.exe"]
            ):
                raise RuntimeError(f"The ZIP build already has a session server: PID {process.pid}")
        except psutil.NoSuchProcess:
            pass
    upgraded = shutil.copytree(original, root / "upgrade")
    with (upgraded / "laztty.exe").open("ab") as stream:
        stream.write(secrets.token_bytes(32))
    (upgraded / RUNTIME_MANIFEST).write_text(runtime_manifest(upgraded), encoding="utf-8")

    def generation(directory):
        entries = {name: {"path": str(directory / name), "sha256": sha256(directory / name)}
                   for name in binaries}
        build = entries["laztty.exe"]["sha256"]
        runtime = root / "LOCALAPPDATA/laztty/runtimes" / build
        print(directory.name, build, flush=True)
        return SimpleNamespace(root=root, cli=directory / "laztty.exe", binary=runtime / "laztty.exe",
                               binaries=entries, report={"sha256": build})

    return generation(original), generation(upgraded)


class Commands:
    def __init__(self, root, desktop):
        self.desktop = desktop
        self.env = {k: v for k, v in os.environ.items()
                    if not k.upper().startswith(("LAZTTY_", "ORZMA_")) and k.upper() != "OSC7577_TOKEN"}
        for key in ("LOCALAPPDATA", "APPDATA", "XDG_CONFIG_HOME"):
            (root / key).mkdir()
            self.env[key] = str(root / key)
        profile = root / "XDG_CONFIG_HOME/laztty/laztty.lua"
        profile.parent.mkdir()
        shell = json.dumps(str(SHELL), ensure_ascii=False)
        profile.write_text(f'return {{ default_prog = {{ {shell}, "/d", "/q" }} }}', encoding="utf-8")

    @contextmanager
    def launch(self, version, args):
        binary = version.cli
        cwd = binary.parent
        log = version.root / f"{secrets.token_hex(6)}.log"
        command = ["session", *args]
        if args[0] == "control":
            # Supply a real stdin request while keeping the CLI on our desktop.
            (cwd / "request.json").write_bytes(b'{"op":"panes"}\n')
            binary = SHELL
            command = ["/d", "/q", "/c", r".\laztty.exe", *command, "<", "request.json"]
        start = time.monotonic()
        proc = DesktopProcess(self.desktop, binary, command, cwd, self.env, log)
        try:
            yield proc, log
            if proc.wait(60):
                raise RuntimeError(f"session {args} failed with {proc.returncode}")
        except Exception:
            print(log.read_text(encoding="utf-8", errors="replace"), flush=True)
            if proc.poll() is None:
                for child in psutil.Process(proc.pid).children(recursive=True):
                    try:
                        if (Path(child.exe()).is_relative_to(version.root)
                                and child.cmdline()[1:3] == ["session", "__generation"]):
                            child.kill()
                            child.wait(10)
                    except psutil.NoSuchProcess:
                        pass
            raise
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(10)
            print(version.cli.parent.name, args, f"{time.monotonic()-start:.2f}s", flush=True)

    def cli(self, version, *args):
        with self.launch(version, args) as (_, log):
            pass
        raw = log.read_bytes()
        return json.loads(raw) if raw.strip() else None

    def gui(self, version, target, action, name):
        with self.launch(version, (action, name)) as (proc, _):
            def window():
                if proc.poll() is not None:
                    raise RuntimeError(f"{action} exited before showing its GUI")
                return find_window(proc.pid, "LazttyWindow")

            # A forwarded launch verifies both bundles and may start a server.
            hwnd, pid = wait_until(window, 60, f"{action} window", interval=.05)
            if version is not target:
                assert pid != proc.pid and Path(psutil.Process(pid).exe()) == target.binary
            directory, server = workspace(target, name)
            shell, = shells(server, SHELL, 1)
            runtime = loaded_runtime(server.pid, target.binaries, localappdata=self.env["LOCALAPPDATA"])
            view = target.binary.with_name("laztty-view.exe")
            assert sha256(view) == target.binaries[view.name]["sha256"]
            print(action, name, "GUI", pid, "server", server.pid, "shell", shell.pid, runtime, flush=True)
            if not USER.PostMessageW(hwnd, 0x0010, 0, 0):
                raise ctypes.WinError()
        wait_until(lambda: not USER.IsWindow(hwnd), 5, "GUI detach")
        return directory, server, shell


def scenario(commands, a, b):
    old, new = (f"generation-{secrets.token_hex(6)}" for _ in range(2))
    directory, first, shell = commands.gui(a, a, "new", old)
    assert commands.cli(b, "list") == [old]
    _, second, other = commands.gui(b, b, "new", new)
    assert first != second and shell != other
    for version in (a, b):
        assert sorted(commands.cli(version, "list")) == sorted([old, new])
    assert commands.gui(b, a, "attach", old) == (directory, first, shell)
    panes = commands.cli(b, "panes", old)
    assert len(panes) == 1 and Path(panes[0]["cwd"]).samefile(a.cli.parent)
    assert commands.cli(b, "control", old, "--stdio") == {"result": "panes", "panes": panes}
    wait_until(lambda: (directory / "index.json").exists(), 10, "committed workspace")
    stop_server(a, first)
    wait_until(lambda: not shell.is_running(), 10, "old shell exit")
    candidate, = commands.cli(b, "recover", "--list")
    assert candidate["name"] == old and candidate["reason"] == "unclean shutdown"
    restored, restarted, replacement = commands.gui(b, a, "recover", old)
    assert restored == directory and restarted != first and replacement != shell
    assert commands.cli(b, "recover", "--list") == []
    commands.cli(b, "close", old)
    wait_until(lambda: not replacement.is_running(), 10, "restored shell exit")
    if restarted.is_running():
        stop_server(a, restarted)
    assert commands.cli(b, "list") == [new]
    wait_until(lambda: not a.binary.parent.exists(), 10, "obsolete runtime removal")
    assert second.is_running() and other.is_running() and b.binary.exists()
    commands.cli(b, "close", new)
    wait_until(lambda: not other.is_running(), 10, "new shell exit")
    assert commands.cli(b, "list") == []


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zip", type=Path, required=True)
    args = parser.parse_args()
    if ctypes.windll.shell32.IsUserAnAdmin():
        raise RuntimeError("Run as a non-elevated user to enable workspace recovery")
    with TemporaryDirectory(prefix="laztty-generation-") as tmp, private_desktop() as (desktop, _):
        root = Path(tmp).resolve()
        a, b = generations(root, args.zip)
        commands = Commands(root, desktop)
        try:
            scenario(commands, a, b)
        finally:
            cleanup_servers(a)
            cleanup_servers(b)
    print("ZIP upgrade, rollback, recovery and runtime cleanup passed")


if __name__ == "__main__":
    main()
