"""Run the session server of a signed package or a development build inside the test job."""

from pathlib import Path
import shutil
import subprocess

import psutil

from check_session_protocol_windows import endpoint
from package_windows import RUNTIME_MANIFEST
from win32_harness import wait_until
from .bundle import RUNTIME, SERVER_IMAGE, SIGNATURE, SPLIT_PREFIX, sha256, verify_generation_manifest


def is_split(client):
    return client.with_name(SERVER_IMAGE).is_file()


def images(client):
    names = (*RUNTIME, SERVER_IMAGE) if is_split(client) else RUNTIME
    return {name: {"path": str(client.with_name(name)), "sha256": sha256(client.with_name(name))}
            for name in names}


def build_id(client):
    """The identity in the pipe name and in persisted owners."""
    if is_split(client):
        return verify_generation_manifest(client.parent, images(client))["generation_id"]
    return sha256(client)


def copy_package(client, directory):
    """Copy the signed set unchanged. Its throwaway key already separates it from installed builds."""
    for name in (*RUNTIME, SERVER_IMAGE, RUNTIME_MANIFEST, SIGNATURE):
        shutil.copy2(client.with_name(name), directory / name)
    if client.with_name("cef").is_dir():
        shutil.copytree(client.with_name("cef"), directory / "cef")
    return directory / client.name


def server_images(client, env, build):
    """Every path this fixture's server can run from: the package, then its staged copy."""
    if not is_split(client):
        return (client,)
    staged = Path(env["LOCALAPPDATA"]) / "laztty/runtimes" / (SPLIT_PREFIX + build) / SERVER_IMAGE
    return client.with_name(SERVER_IMAGE), staged


def same_image(path, image):
    """Compare by file identity; callers see 8.3 short names and different case."""
    try:
        return Path(path).samefile(image)
    except OSError:
        return False


def server_image(client, env, build, *, ssh_share=False):
    package, *staged = server_images(client, env, build)
    if ssh_share or not staged:
        return package
    # A standard user's server registers only from the private runtime directory, which the
    # client creates. It stages the files before the runner's job refuses the server it would
    # start next. An elevated client never stages.
    staged, = staged

    def staged_ready():
        return staged.is_file() and staged.with_name(RUNTIME_MANIFEST).is_file()

    if staged_ready():
        return staged  # Already staged by an earlier start.
    # Recover must not reach someone else's server.
    require_no_server(build)
    result = subprocess.run([client, "session", "recover", "--list"], cwd=client.parent, env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True,
                            encoding="utf-8", errors="replace", timeout=60)
    # Outside such a job the client did start a server. The test owns its own.
    for process in psutil.process_iter(["exe"]):
        if process.info["exe"] and same_image(process.info["exe"], staged):
            try:
                process.kill()
                process.wait(10)
            except psutil.NoSuchProcess:
                pass
    if staged_ready():
        return staged
    if "requires medium integrity" in result.stderr:
        return package
    raise RuntimeError(f"The client did not stage its runtime: {result.stderr}")


def pipe_exists(build, *, ssh_share=False):
    from _winapi import WaitNamedPipe

    try:
        WaitNamedPipe(endpoint(build, ssh_share=ssh_share), 100)
    except FileNotFoundError:
        return False
    except OSError as error:
        # Every instance is busy, so the pipe exists.
        if error.winerror == 121:
            return True
        raise
    return True


def require_no_server(build, *, ssh_share=False):
    if pipe_exists(build, ssh_share=ssh_share):
        raise RuntimeError("Another server already owns this build's session pipe")


def wait_listening(server, build, *, ssh_share=False):
    def listening():
        if server.poll() is not None:
            raise RuntimeError(f"Session server exited with {server.returncode}")
        return pipe_exists(build, ssh_share=ssh_share)

    wait_until(listening, 30, "session server pipe")
