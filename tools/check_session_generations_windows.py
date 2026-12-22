# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise a ZIP upgrade and rollback through public session commands on a private desktop."""

import argparse
from _winapi import (CloseHandle, CreateFile, GENERIC_READ, GetExitCodeProcess,
                     OPEN_EXISTING, OpenProcess, WAIT_OBJECT_0, WaitForSingleObject)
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
from distribution_desktop.bundle import (
    RUNTIME, SERVER_IMAGE, SIGNATURE, extract, loaded_runtime, sha256, verify_archive,
    verify_generation_manifest,
)
from package_windows import RUNTIME_MANIFEST, runtime_manifest
from win32_harness import find_window, wait_until
from windows_rollout_preflight import check_native_runner, native_result, require_assertions, verified_archive


SHELL = (Path(os.environ["SystemRoot"]) / "System32/cmd.exe").resolve()


def archived_generation(archive, directory, expected=None):
    record = {"path": str(archive), "sha256": expected.lower() if expected else sha256(archive)}
    binaries = extract(archive, directory, allow_split=True)
    if (directory / "laztty-view.exe").exists():
        raise RuntimeError(f"Unexpected historical viewer executable in {archive}")
    verify_archive(archive, None, {"archive": record, "binaries": binaries})
    return binaries, record


def generations(root, archive, previous=None, *, previous_sha256=None, sha256_pin=None):
    original, upgraded = root / "original", root / "upgrade"
    if previous is not None:
        old_binaries, old_archive = archived_generation(previous, original, previous_sha256)
        new_binaries, new_archive = archived_generation(archive, upgraded, sha256_pin)
    else:
        old_binaries, old_archive = archived_generation(archive, original)
        if SERVER_IMAGE in old_binaries:
            raise RuntimeError("Signed split runtime requires --previous-zip")
        # Only the legacy synthetic mode rewrites an extracted fixture.
        shutil.copytree(original, upgraded)
        with (upgraded / "laztty.exe").open("ab") as stream:
            stream.write(secrets.token_bytes(32))
        (upgraded / RUNTIME_MANIFEST).write_text(runtime_manifest(upgraded), encoding="utf-8")
        new_binaries = {
            name: {"path": str(upgraded / name), "sha256": sha256(upgraded / name)}
            for name in old_binaries
        }
        new_archive = None

    def generation(directory, binaries, source):
        identity = verify_generation_manifest(directory, binaries)
        build = identity["generation_id"]
        split = SERVER_IMAGE in binaries
        runtime = root / "LOCALAPPDATA/laztty/runtimes" / identity["directory_key"]
        report = {"sha256": build, "runtime_identity": identity, "archive": source}
        print(directory.name, json.dumps(report), flush=True)
        return SimpleNamespace(root=root, cli=directory / RUNTIME[0], client=runtime / RUNTIME[0],
                               binary=runtime / (SERVER_IMAGE if split else RUNTIME[0]),
                               split=split, binaries=binaries, report=report)

    a = generation(original, old_binaries, old_archive)
    b = generation(upgraded, new_binaries, new_archive)
    if a.split and not b.split:
        raise RuntimeError("Pass the single-executable release as --previous-zip, not --zip")
    images = {name: {v.binaries[name]["sha256"] for v in (a, b) if v.binary.name == name}
              for name in {a.binary.name, b.binary.name}}
    if a.report["sha256"] == b.report["sha256"]:
        raise RuntimeError("Upgrade and rollback require different runtime generations")

    # Check both generations before launching or managing any process.
    for process in psutil.process_iter(["name"]):
        try:
            fingerprints = images.get((process.info["name"] or "").casefold())
            if fingerprints and process.cmdline()[1:] in (["__session-server"], ["__session-server", "--detached"]) and (
                sha256(Path(process.exe())) in fingerprints
            ):
                raise RuntimeError(f"The ZIP build already has a session server: PID {process.pid}")
        except psutil.NoSuchProcess:
            pass
    return a, b


class Commands:
    def __init__(self, root, desktop):
        self.desktop = desktop
        self.env = {k: v for k, v in os.environ.items()
                    if not k.upper().startswith(("LAZTTY_", "ORZMA_")) and k.upper() != "OSC7577_TOKEN"}
        # DesktopProcess combines stdout and stderr. Keep generation warnings
        # separate so we still validate the entire CLI JSON response.
        self.env["LAZTTY_LOG_FILE"] = str(root / "generations.log")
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

    def gui(self, version, target, action, name, *, volatile=False):
        with self.launch(version, (action, name)) as (proc, _):
            def window():
                if proc.poll() is not None:
                    raise RuntimeError(f"{action} exited before showing its GUI")
                return find_window(proc.pid, "LazttyWindow")

            # A forwarded launch verifies both bundles and may start a server.
            hwnd, pid = wait_until(window, 60, f"{action} window", interval=.05)
            gui_image = Path(psutil.Process(pid).exe())
            if version is not target:
                assert pid != proc.pid and gui_image.samefile(target.client)
            else:
                assert pid == proc.pid, "a different build intercepted a local window"
                assert gui_image.samefile(target.cli)
            if volatile:
                registration, = target.binary.parent.glob("server-*.json")
                server = psutil.Process(json.loads(registration.read_bytes())["owner"]["pid"])
                directory = None
            else:
                directory, server = workspace(target, name)
            shell, = shells(server, SHELL, 1)
            runtime = loaded_runtime(server.pid, target.binaries, server_name=target.binary.name,
                                     staged_dir=target.binary.parent)
            assert not target.binary.with_name("laztty-view.exe").exists()
            print(json.dumps({"action": action, "session": name,
                              "generation_id": target.report["runtime_identity"]["generation_id"],
                              "client_pid": pid, "client_image": str(gui_image),
                              "server_pid": server.pid, "shell_pid": shell.pid,
                              "loaded_runtime": runtime}), flush=True)
            if not USER.PostMessageW(hwnd, 0x0010, 0, 0):
                raise ctypes.WinError()
        wait_until(lambda: not USER.IsWindow(hwnd), 5, "GUI detach")
        return directory, server, shell


def scenario(commands, a, b):
    old, new = (f"generation-{secrets.token_hex(6)}" for _ in range(2))
    # A live but non-persistent session reserves no on-disk name. When
    # storage returns, a second build can legitimately have the same name.
    assert commands.cli(a, "list") == []  # Let laztty create its private registry.
    blocker = a.root / "LOCALAPPDATA/laztty/workspaces/v1"
    blocker.parent.mkdir()
    blocker.touch()
    _, volatile, transient = commands.gui(a, a, "new", new, volatile=True)
    blocker.unlink()
    blocker.parent.rmdir()
    assert commands.cli(b, "list") == [new]
    current = commands.gui(b, b, "new", new)
    _, second, other = current
    assert commands.gui(b, b, "attach", new) == current
    for version in (a, b):
        pane, = commands.cli(version, "panes", new)
        assert Path(pane["cwd"]).samefile(version.cli.parent)
        assert commands.cli(version, "list") == [new]
    commands.cli(a, "close", new)
    wait_until(lambda: not transient.is_running(), 10, "volatile shell exit")
    assert other.is_running()
    stop_server(a, volatile)

    directory, first, shell = commands.gui(a, a, "new", old)
    assert first != second and shell != other
    assert sorted(commands.cli(b, "list")) == sorted([old, new])
    # Legacy clients cannot understand signed split generations. Rollback must
    # preserve both, not grant the old CLI new cross-role access.
    assert sorted(commands.cli(a, "list")) == sorted([old] if b.split and not a.split else [old, new])
    assert commands.gui(b, a, "attach", old) == (directory, first, shell)
    assert commands.gui(a, a, "attach", old) == (directory, first, shell)
    if a.split:
        assert commands.gui(a, b, "attach", new) == current
    assert commands.gui(b, b, "attach", new) == current
    panes = commands.cli(b, "panes", old)
    assert len(panes) == 1 and Path(panes[0]["cwd"]).samefile(a.cli.parent)
    assert commands.cli(b, "control", old, "--stdio") == {"result": "panes", "panes": panes}
    wait_until(lambda: (directory / "index.json").exists(), 10, "committed workspace")
    stop_server(a, first)
    wait_until(lambda: not shell.is_running(), 10, "old shell exit")
    # Deny access to the runtime registry without changing the saved workspace.
    # Local commands should still work while compatible clients are unavailable.
    lock = b.binary.parent.parent / "registry.lock"
    handle = CreateFile(str(lock), GENERIC_READ, 0, 0, OPEN_EXISTING, 0, 0)
    try:
        assert commands.cli(b, "list") == [new]
        assert commands.gui(b, b, "attach", new) == current
        saved, = commands.cli(b, "recover", "--list")
        assert saved["name"] == old and saved["reason"].startswith("different build")
    finally:
        CloseHandle(handle)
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
    if b.split and not a.split:
        # A rolled-back legacy build must not partially retire a split runtime.
        stop_server(b, second)
        names = [*b.binaries, RUNTIME_MANIFEST, SIGNATURE]
        names.extend(path.name for path in b.binary.parent.glob("server-*.json"))
        assert len(names) > len(b.binaries) + 2, "missing split runtime registration"
        before = {name: sha256(b.binary.parent / name) for name in names}
        assert commands.cli(a, "list") == []
        assert {name: sha256(b.binary.parent / name) for name in names} == before



def save_and_exit_scenario(commands, a, b, result, *, recover_on_current=False):
    if not a.split or not b.split:
        raise RuntimeError("Save and exit requires two independently signed split fixtures")
    result.update(stage="create-and-save", saved_generation=a.report["sha256"],
                  expected_restore_generation=(b if recover_on_current else a).report["sha256"],
                  zip_a_sha256=a.report["archive"]["sha256"], zip_b_sha256=b.report["archive"]["sha256"])
    name, untouched = (f"save-exit-{secrets.token_hex(6)}" for _ in range(2))
    original_directory, previous, shell = commands.gui(a, a, "new", name)
    _, current, other_shell = commands.gui(b, b, "new", untouched)
    pane, = commands.cli(a, "panes", name)
    commands.cli(a, "split", name, "--pane-id", str(pane["pane_id"]), "--right", "--cwd", str(a.root))
    commands.cli(a, "new-tab", name, "--cwd", str(a.cli.parent))

    def shape(panes):
        return sorted((p["tab_id"], p["pane_id"], p["rect"], str(Path(p["cwd"]).resolve())) for p in panes)

    before = shape(commands.cli(a, "panes", name))
    assert len(before) == 3 and len({p[0] for p in before}) == 2
    # Only the new client is invoked here. The selected old PID must exit,
    # not just disappear from a client session list.
    handle = OpenProcess(0x00101000, False, previous.pid)  # SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
    try:
        commands.cli(b, "save-and-exit", a.report["sha256"])
        assert WaitForSingleObject(handle, 20_000) == WAIT_OBJECT_0, "the old server did not exit"
        assert GetExitCodeProcess(handle) == 0, "the old server did not exit successfully"
    finally:
        CloseHandle(handle)
    wait_until(lambda: not shell.is_running(), 10, "saved workspace shell exit")
    assert current.is_running() and other_shell.is_running()
    target = b if recover_on_current else a
    result["stage"] = "list-saved-workspace"
    entry, = commands.cli(target, "recover", "--list")
    result["restore_reason"] = entry["reason"]
    assert entry["name"] == name, "unexpected saved workspace"
    # This is A's persisted shutdown state, not B's process state.
    assert entry["reason"] == "clean shutdown", f"unexpected recovery reason: {entry['reason']}"
    result["stage"] = "restore-gui"
    with commands.launch(target, ("recover", name)) as (proc, _):
        hwnd, gui_pid = wait_until(lambda: find_window(proc.pid, "LazttyWindow"), 60, "restored workspace window")
        # find_window also searches descendants: a forwarded window is not evidence for B.
        result["gui_is_invoked_client"] = gui_pid == proc.pid and Path(psutil.Process(gui_pid).exe()).samefile(target.cli)
        assert result["gui_is_invoked_client"], "recovery window did not belong to the invoked client"
        result["stage"] = "verify-restored-workspace"
        assert shape(commands.cli(target, "panes", name)) == before
        # Reads the persisted owner and verifies its generation, server image and command.
        directory, recovered = workspace(target, name)
        assert directory.samefile(original_directory) and recovered != previous
        if recover_on_current:
            assert recovered == current, "workspace did not return on the running B server"
        assert current.is_running() and other_shell.is_running()
        loaded_runtime(recovered.pid, target.binaries, server_name=target.binary.name,
                       staged_dir=target.binary.parent)
        if not USER.PostMessageW(hwnd, 0x0010, 0, 0):
            raise ctypes.WinError()
    commands.cli(target, "close", name)
    assert other_shell.is_running()
    commands.cli(b, "close", untouched)
    result.update(cross_generation_restore_checked=recover_on_current, restored_generation=target.report["sha256"],
                  restored_panes=len(before), restored_server_pid=recovered.pid,
                  old_pid=previous.pid, untouched_pid=current.pid)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zip", type=Path, required=True)
    parser.add_argument("--previous-zip", type=Path,
                        help="previous release ZIP; use both ZIPs without rewriting their binaries")
    parser.add_argument("--previous-sha256", help="expected SHA-256 of --previous-zip")
    parser.add_argument("--sha256", help="expected SHA-256 of --zip when using --previous-zip")
    parser.add_argument("--save-and-exit", action="store_true", help="test the fixed local control path with two signed split fixtures")
    parser.add_argument("--recover-on-current", action="store_true",
                        help="with --save-and-exit, require B itself to restore A (no forwarding)")
    parser.add_argument("--result-json", type=Path, help="write save-and-exit VM evidence to a new file (never overwrite)")
    args = parser.parse_args()
    if args.result_json and not args.save_and_exit:
        parser.error("--result-json requires --save-and-exit")
    if args.recover_on_current and not args.save_and_exit:
        parser.error("--recover-on-current requires --save-and-exit")
    if args.save_and_exit and args.previous_zip is None:
        parser.error("--save-and-exit requires two signed split fixture ZIPs")
    if args.previous_zip is not None:
        if args.previous_sha256 is None or args.sha256 is None:
            parser.error("--previous-zip requires both --previous-sha256 and --sha256")
    elif args.previous_sha256 is not None or args.sha256 is not None:
        parser.error("SHA-256 pins require --previous-zip")
    mode = "B-restores-A" if args.recover_on_current else "A-restores-A"
    with native_result(args.result_json, mode) as result:
        run(args, result)
    if args.save_and_exit:
        print(json.dumps({"save_and_exit": "passed", **result}), flush=True)


def run(args, result):
    require_assertions()
    if args.previous_zip is not None:
        check_native_runner()
        args.previous_zip = verified_archive(args.previous_zip, args.previous_sha256)
        args.zip = verified_archive(args.zip, args.sha256)
    elif ctypes.windll.shell32.IsUserAnAdmin():
        raise RuntimeError("Run as a non-elevated user to enable workspace recovery")
    with TemporaryDirectory(prefix="laztty-generation-") as tmp, private_desktop() as (desktop, _):
        root = Path(tmp).resolve()
        result["stage"] = "prepare-fixtures"
        a, b = generations(root, args.zip, args.previous_zip,
                           previous_sha256=args.previous_sha256, sha256_pin=args.sha256)
        commands = Commands(root, desktop)
        try:
            if args.save_and_exit:
                save_and_exit_scenario(commands, a, b, result, recover_on_current=args.recover_on_current)
                result["stage"] = "cleanup"
            else:
                scenario(commands, a, b)
        finally:
            cleanup_servers(a)
            cleanup_servers(b)
    if not args.save_and_exit:
        print("ZIP upgrade, rollback, recovery and runtime cleanup passed")


if __name__ == "__main__":
    main()
