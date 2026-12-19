"""Evidence for the SSH WebView coverage probe, independent of Win32."""

import json
import os
from pathlib import Path
from tempfile import NamedTemporaryFile
import time

UIA_STAGES = ("script_started", "client_loaded", "types_loaded", "element_resolved",
              "descendants_found", "names_read", "names_written")
UIA_PREFIX = "laztty-consent-uia: "
NAMES_PREFIX = "laztty-consent-names: "


def read_output(path):
    try:
        return path.read_text(encoding="utf-8-sig", errors="replace"), None
    except OSError as error:
        return "", type(error).__name__


def _attempt(original, operation, *args, **kwargs):
    """Cleanup and diagnostics must not replace an earlier failure or echo private data."""
    try:
        operation(*args, **kwargs)
    except BaseException as error:
        if original is None:
            raise
        kind = type(error).__name__
        original.add_note(f"SSH WebView cleanup or evidence failed: {kind}")
        return kind


def _stop_probe(process, original):
    # Even a failed TerminateProcess can race with a normal exit. Always wait.
    terminate_error = _attempt(original, process.terminate)
    wait_error = _attempt(original, process.wait, 5)
    # DesktopProcess.wait closes the handle on success, but not on timeout.
    close_error = _attempt(original, process.close)
    return terminate_error or wait_error or close_error


def probe_consent(launch, log, record):
    """Keep the last completed UIA stage, including after the helper is killed."""
    start = time.monotonic()
    process = exit_code = failure = cleanup_error = None
    raw, read_error = "", None
    try:
        process = launch()
        exit_code = process.wait(15)
        raw, read_error = read_output(log)
        return _consent_names(exit_code, raw)
    except BaseException as error:
        failure = error
        if exit_code is None:
            if process is not None:
                cleanup_error = _stop_probe(process, error)
            raw, read_error = read_output(log)
        raise
    finally:
        unlink_error = _attempt(failure, log.unlink, missing_ok=True)
        stages = [line[len(UIA_PREFIX):-1] for line in raw.splitlines(keepends=True)
                  if line.startswith(UIA_PREFIX) and line.endswith("\n")]
        # Only fixed names go into the uploaded report; never dump the
        # helper's command, UI strings, environment, or partial stdout.
        _attempt(failure, record, "consent probe", started=process is not None, exit_code=exit_code,
                 milliseconds=round((time.monotonic() - start) * 1000),
                 last_stage=next((s for s in reversed(stages) if s in UIA_STAGES), None),
                 first_missing=next((s for s in UIA_STAGES if s not in stages), None),
                 read_error=read_error, cleanup_error=cleanup_error, unlink_error=unlink_error)


def _consent_names(exit_code, raw):
    if exit_code != 0:
        raise RuntimeError(f"consent UI Automation helper exited {exit_code}; see consent probe")
    names = json.loads(next((line[len(NAMES_PREFIX):] for line in raw.splitlines()
                             if line.startswith(NAMES_PREFIX)), "null"))
    if isinstance(names, str):
        names = [names]
    if not isinstance(names, list) or not all(isinstance(name, str) for name in names):
        raise RuntimeError("consent UI Automation helper returned invalid names")
    return names


def publish_rpc(path, data):
    # The parent can inspect partial gestures while the fixture is still writing.
    stream = NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent, delete=False)
    try:
        with stream:
            json.dump(data, stream)
        os.replace(stream.name, path)
    except BaseException as error:
        _attempt(error, Path(stream.name).unlink, missing_ok=True)
        raise


def read_click(path, expected_id):
    try:
        data = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError, RecursionError) as error:
        return None, type(error).__name__
    # A successful earlier guest can leave evidence on disk. It must not
    # count for this guest, even when both share the same fixture directory.
    if not isinstance(data, dict):
        return None, "InvalidPayload"
    if data.get("id") != expected_id:
        return None, "UnexpectedPage"
    return data, None


def verify_click(deliver_and_paint, directory, expected_id, record):
    """Retain the DOM and RPC state even if the screenshot or coordinate check fails."""
    painted = False
    observed = None

    def record_failure():
        hit, click_error = observed or read_click(directory / "click.json", expected_id)
        pointer, pointer_error = read_click(directory / "pointer.json", expected_id)
        record("directory click failed", painted=painted, click=hit, pointer=pointer,
               click_error=click_error, pointer_error=pointer_error)

    try:
        deliver_and_paint()
        painted = True
        observed = read_click(directory / "click.json", expected_id)
        hit, _ = observed
        assert hit is not None, "missing click RPC for the acknowledged page"
        assert hit["x"] > 0 and hit["y"] > 0, hit
    except Exception as error:
        _attempt(error, record_failure)
        raise
    record("directory click", **hit)
