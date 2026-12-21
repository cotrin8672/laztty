"""Fail closed before native, independent Windows rollout acceptance."""

from contextlib import contextmanager
import csv
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import re
import subprocess
from traceback import walk_tb


def windows_in_job():
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    kernel.IsProcessInJob.argtypes = [wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL)]
    in_job = wintypes.BOOL()
    if not kernel.IsProcessInJob(kernel.GetCurrentProcess(), None, ctypes.byref(in_job)):
        raise ctypes.WinError(ctypes.get_last_error())
    return bool(in_job.value)


def require_assertions():
    if not __debug__:
        raise RuntimeError("Native rollout requires enabled Python assertions")


def check_native_runner():
    require_assertions()
    if ctypes.windll.shell32.IsUserAnAdmin():
        raise RuntimeError("Native rollout requires an isolated, non-elevated Windows desktop")
    # Do not attempt breakaway: an ancestor job can impose a separate limit.
    if windows_in_job():
        raise RuntimeError("Native rollout requires an isolated desktop outside a Windows Job Object")
    groups = subprocess.check_output(["whoami.exe", "/groups", "/fo", "csv", "/nh"])
    sids = {row[2] for row in csv.reader(groups.decode("ascii", errors="replace").splitlines()) if len(row) == 4}
    integrity = {sid for sid in sids if sid.startswith("S-1-16-")}
    if integrity != {"S-1-16-8192"} or "S-1-5-32-544" in sids:
        raise RuntimeError("Native rollout requires Medium integrity without Administrators membership")


def verified_archive(path, expected):
    if re.fullmatch(r"[0-9a-fA-F]{64}", expected) is None:
        raise ValueError(f"an exact SHA-256 is required for {path}")
    path = Path(path).resolve(strict=True)
    with path.open("rb") as stream:
        actual = hashlib.file_digest(stream, "sha256").hexdigest()
    if actual != expected.lower():
        raise ValueError(f"ZIP does not match its expected SHA-256: {path}")
    return path


@contextmanager
def native_result(path, mode):
    """Never overwrite earlier VM evidence or pass a partially completed run."""
    result = {"mode": mode, "stage": "preflight", "status": "failed"}
    output = path.open("x", encoding="utf-8") if path else None
    try:
        yield result
        result["status"] = "passed"
    except Exception as exc:
        # Report which check failed, never the exception text: process errors
        # may contain arguments, private paths or captured terminal output.
        error = {"type": type(exc).__name__}
        for frame, line in walk_tb(exc.__traceback__.tb_next):
            source = Path(frame.f_code.co_filename)
            if source.parent == Path(__file__).parent and not source.name.startswith("test_"):
                error["check"] = f"{source.name}:{line}"
        # These literal assertion reasons carry no caller or host data.
        if isinstance(exc, AssertionError) and exc.args in (
            ("the old server did not exit",), ("the old server did not exit successfully",),
            ("recovery window did not belong to the invoked client",),
            ("workspace did not return on the running B server",), ("unexpected saved workspace",),
        ):
            error["reason"] = exc.args[0]
        if isinstance(exc, OSError) and exc.errno is not None:
            error["errno"] = exc.errno
        if isinstance(exc, subprocess.CalledProcessError):
            error["exit_code"] = exc.returncode
        result["error"] = error
        raise
    finally:
        if output:
            with output:
                json.dump(result, output, indent=2)
                output.write("\n")
