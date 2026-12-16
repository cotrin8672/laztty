"""Evidence for the SSH WebView coverage probe, independent of Win32."""

import json
import subprocess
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


def probe_consent(launch, log, record):
    """Keep the last completed UIA stage, including after the helper is killed."""
    start = time.monotonic()
    process, exit_code, cleanup_error = None, None, None
    try:
        process = launch()
        exit_code = process.wait(15)
    except (OSError, subprocess.TimeoutExpired):
        if process is not None:
            try:
                process.terminate()
                process.wait(5)
            except (OSError, subprocess.TimeoutExpired) as error:
                cleanup_error = type(error).__name__
        raise
    finally:
        raw, read_error = read_output(log)
        stages = [line[len(UIA_PREFIX):-1] for line in raw.splitlines(keepends=True)
                  if line.startswith(UIA_PREFIX) and line.endswith("\n")]
        # Only fixed names go into the uploaded report; never dump the
        # helper's command, UI strings, environment, or partial stdout.
        record("consent probe", started=process is not None, exit_code=exit_code,
               milliseconds=round((time.monotonic() - start) * 1000),
               last_stage=next((s for s in reversed(stages) if s in UIA_STAGES), None),
               first_missing=next((s for s in UIA_STAGES if s not in stages), None),
               read_error=read_error, cleanup_error=cleanup_error)

    if exit_code != 0:
        raise RuntimeError(f"consent UI Automation helper exited {exit_code}; see consent probe")
    names = json.loads(next((line[len(NAMES_PREFIX):] for line in raw.splitlines()
                             if line.startswith(NAMES_PREFIX)), "null"))
    if isinstance(names, str):
        names = [names]
    if not isinstance(names, list) or not all(isinstance(name, str) for name in names):
        raise RuntimeError("consent UI Automation helper returned invalid names")
    return names


def read_click(path, expected_id):
    raw, error = read_output(path)
    if error:
        return None
    try:
        data = json.loads(raw)
    except json.JSONDecodeError:
        return None
    # A successful earlier guest can leave evidence on disk. It must not
    # count for this guest, even when both share the same fixture directory.
    return data if isinstance(data, dict) and data.get("id") == expected_id else None


def verify_click(deliver_and_paint, directory, expected_id, record):
    """Retain the DOM and RPC state even if the screenshot or coordinate check fails."""
    painted = False
    try:
        deliver_and_paint()
        painted = True
        hit = read_click(directory / "click.json", expected_id)
        assert hit is not None, "missing click RPC for the acknowledged page"
        assert hit["x"] > 0 and hit["y"] > 0, hit
    except Exception:
        pointer = read_click(directory / "pointer.json", expected_id)
        hit = read_click(directory / "click.json", expected_id)
        record("directory click failed", painted=painted, click=hit, pointer=pointer)
        raise
    record("directory click", **hit)
