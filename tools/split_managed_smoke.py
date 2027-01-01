"""Test a real signed pair inside its hosted job; not independent launch or rollout."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time

from distribution_desktop.bundle import SERVER_IMAGE, SIGNATURE, extract, sha256, verify_generation_manifest


def check_runner(in_job, is_admin):
    if (
        os.environ.get("GITHUB_ACTIONS") != "true"
        or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
        or os.environ.get("RUNNER_OS") != "Windows"
        or os.environ.get("RUNNER_ARCH") != "X64"
    ):
        raise RuntimeError("Managed connect is only for an isolated GitHub-hosted x64 Windows job")
    if not in_job() or not is_admin():
        raise RuntimeError("Expected a job-bound, elevated managed smoke runner")
    groups = subprocess.check_output(["whoami", "/groups", "/fo", "csv", "/nh"])
    if b'"S-1-16-12288"' not in groups:
        raise RuntimeError("Managed connect requires High integrity; run native acceptance separately")


def verify_source(root, source, tree):
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, encoding="utf-8").strip()

    if git("rev-parse", "HEAD") != source or git("rev-parse", "HEAD^{tree}") != tree:
        raise RuntimeError("Managed connect checkout does not match the expected source SHA and tree")
    if git("status", "--porcelain", "--untracked-files=no"):
        raise RuntimeError("Managed connect requires an unchanged tracked source checkout")


def fixture_env(env, root):
    # Do not pass runner service credentials, signing inputs or arbitrary app
    # configuration to the fixture executable or its shell.
    allowed = {
        "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "LAZTTY_LOG_FILE", "PATH",
        "PATHEXT", "COMSPEC", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "PROGRAMFILES",
        "PROGRAMFILES(X86)", "PROGRAMDATA", "NUMBER_OF_PROCESSORS",
    }
    temp = root / "tmp"
    temp.mkdir()
    return {k: v for k, v in env.items() if k.upper() in allowed} | {"TMP": str(temp), "TEMP": str(temp)}


def control(client, path, env, name):
    return subprocess.run(
        [client, "session", "control", name, "--stdio"], cwd=path, env=env,
        input=b'{"op":"panes"}\n', capture_output=True, timeout=60,
    )


def require_absent(result):
    if (result.returncode != 1 or result.stdout.strip()
            or b"the local session server is not running" not in result.stderr):
        raise RuntimeError("Expected the authentic client to report no server, not a reply or auth failure")


def active_pane(result, name, cwd):
    if result.returncode != 0:
        raise RuntimeError("The signed client could not complete the managed control exchange")
    reply = json.loads(result.stdout)
    if reply in ({"error": f'session "{name}" is unavailable'},
                 {"error": f'session "{name}" is still starting'}):
        return None
    if not isinstance(reply, dict) or set(reply) != {"result", "panes"} or reply["result"] != "panes":
        raise RuntimeError("Managed control did not return a panes response")
    panes = reply["panes"]
    if (not isinstance(panes, list) or len(panes) != 1 or not isinstance(panes[0], dict)
            or not isinstance(panes[0].get("cwd"), str) or not Path(panes[0]["cwd"]).samefile(cwd)):
        raise RuntimeError("Expected one actual pane in the isolated working directory")
    return panes


@contextmanager
def owned_process(process):
    failure = None
    try:
        yield process
    except BaseException as error:
        failure = error
        raise
    finally:
        try:
            try:
                if process.poll() is None:
                    process.terminate()
                    process.wait(10)
            finally:
                process.close()
        except (OSError, subprocess.TimeoutExpired) as error:
            if failure is None:
                raise
            failure.add_note(f"Managed process cleanup: {type(error).__name__}")


def require_tampered_rejection(result):
    if (result.returncode != 1 or result.stdout.strip()
            or b"untrusted runtime manifest" not in result.stderr):
        raise RuntimeError("Expected modified fixture signature to fail before any control exchange")


@contextmanager
def managed_directory():
    directory = tempfile.TemporaryDirectory(prefix="laztty-managed-split-")
    try:
        yield directory.name
    finally:
        # OpenConsole can still have its image mapped just after server exit.
        # Retry only teardown of this fixture, never the smoke test itself.
        deadline = time.monotonic() + 5
        while True:
            try:
                directory.cleanup()
                break
            except PermissionError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.05)


def verify_managed_pair(archive, expected_generation, *, stopping_archive=None,
                        stopping_generation=None):
    # Native modules are only loaded by the explicitly enabled Windows check.
    from _winapi import WaitNamedPipe
    import psutil

    from check_kitty_keyboard_windows import private_desktop
    from check_session_generations_windows import Commands
    from check_session_protocol_windows import endpoint
    from check_session_server_windows import DesktopProcess
    from win32_harness import wait_until

    with managed_directory() as tmp, private_desktop() as (desktop, _):
        root = Path(tmp)
        package = root / "image"
        archive_hash = sha256(archive)
        binaries = extract(archive, package, allow_split=True)
        identity = verify_generation_manifest(package, binaries)
        if SERVER_IMAGE not in binaries or identity["generation_id"] != expected_generation:
            raise RuntimeError("Managed smoke did not extract the expected signed fixture")
        commands = Commands(root, desktop)
        env = fixture_env(commands.env, root)
        profile = root / "XDG_CONFIG_HOME/laztty/laztty.ts"
        cwd = root / "pane"
        cwd.mkdir()
        client = package / "laztty.exe"
        server_image = package / SERVER_IMAGE
        name = f"managed-{secrets.token_hex(6)}"
        pipe_name = endpoint(expected_generation)

        def listen_ready(server):
            if server.poll() is not None:
                raise RuntimeError("Owned signed server exited before listening")
            try:
                WaitNamedPipe(pipe_name, 100)
            except FileNotFoundError:
                return False
            return True

        require_absent(control(client, package, env, name))
        # DesktopProcess keeps both roles inside the same Windows Job Object.
        # Do not use the legacy fixture launcher or its stand-in wire client.
        with owned_process(DesktopProcess(desktop, str(server_image), ["__session-server"],
                                          package, env, root / "server.log")) as server:
            wait_until(lambda: listen_ready(server), 15, "signed managed server listening")
            observed = psutil.Process(server.pid)
            actual = Path(observed.exe())
            if not actual.samefile(server_image) or sha256(actual) != binaries[SERVER_IMAGE]["sha256"]:
                raise RuntimeError("Managed server is not the executable from the signed ZIP")
            started = observed.create_time()
            args = ["session", "new", name, "--config-file", str(profile), "--cwd", str(cwd),
                    "--", str(Path(os.environ["SystemRoot"]) / "System32/cmd.exe"), "/d", "/q"]
            with owned_process(DesktopProcess(desktop, str(client), args, package,
                                              env, root / "client.log")) as gui:
                def ready():
                    if gui.poll() is not None or server.poll() is not None:
                        raise RuntimeError("Signed client or owned server stopped before the pane response")
                    return active_pane(control(client, package, env, name), name, cwd)

                try:
                    panes = wait_until(ready, 60, "one pane through the signed pair")
                    if not observed.is_running() or observed.create_time() != started:
                        raise RuntimeError("Managed control response outlived its owned server")
                finally:
                    primary = sys.exception()
                    try:
                        subprocess.run([client, "session", "close", name], cwd=package, env=env,
                                       capture_output=True, check=primary is None, timeout=60)
                    except (OSError, subprocess.TimeoutExpired) as error:
                        if primary is None:
                            raise
                        primary.add_note(f"Managed session cleanup: {type(error).__name__}")
            if stopping_archive is not None:
                # Stay within the existing High-integrity managed launch:
                # the server has no store, and its one fixture session is closed.
                newer = root / "newer"
                expected_sha = sha256(stopping_archive)
                new_binaries = extract(stopping_archive, newer, allow_split=True)
                generation = verify_generation_manifest(newer, new_binaries)["generation_id"]
                if (SERVER_IMAGE not in new_binaries or generation == expected_generation
                        or generation != stopping_generation):
                    raise RuntimeError("Expected the second independently signed fixture generation")
                result = subprocess.run(
                    [newer / "laztty.exe", "session", "save-and-exit", expected_generation],
                    cwd=newer, env=env, capture_output=True, timeout=30,
                )
                if result.returncode:
                    raise RuntimeError(f"Signed save and exit failed: {result.stderr!r}")
                if server.wait(20) != 0 or observed.is_running():
                    raise RuntimeError("The selected managed server did not exit successfully")
                if sha256(stopping_archive) != expected_sha:
                    raise RuntimeError("The newer immutable fixture archive changed")
            pid = server.pid
        require_absent(control(client, package, env, name))

        signature = package / SIGNATURE
        original = signature.read_bytes()
        signature.write_bytes(bytes([original[0] ^ 1]) + original[1:])
        require_tampered_rejection(control(client, package, env, name))
        if sha256(archive) != archive_hash:
            raise RuntimeError("Managed smoke changed the immutable fixture archive")
        return dict(
            mode="elevated-job-managed-only", authenticated_control=True, pane_count=len(panes),
            server_pid=pid, server_started_at=started, server_image=SERVER_IMAGE,
            server_path_verified=True, archive_sha256=archive_hash,
            client_sha256=binaries["laztty.exe"]["sha256"], server_sha256=binaries[SERVER_IMAGE]["sha256"],
            absent_before_and_after=True, tampered_signature_rejected=True,
            managed_empty_save_and_exit_checked=stopping_archive is not None,
            persisted_save_and_exit_checked=False,
            independent_launch_checked=False, native_rollout_checked=False,
        )
