"""Narrow pointer evidence shared by the Windows WebView test fixtures."""

from contextlib import contextmanager
from datetime import UTC, datetime
import json
import os
import time

POINTER_TRACE = """(() => {
    const events = [];
    let sequence = 0;
    for (const kind of ['mousedown', 'mouseup', 'pointercancel', 'mouseout']) {
        window.addEventListener(kind, event => {
            events.push({
                sequence: ++sequence,
                kind,
                point: [event.clientX, event.clientY],
                target: event.target?.id ?? '',
                trusted: event.isTrusted,
                buttons: event.buttons,
            });
            if (events.length > 32) events.shift();
        }, true);
    }
    return events;
})()"""


def now_utc():
    return datetime.now(UTC).isoformat(timespec="milliseconds")


def enable_native_pointer_log(env, log, base_filter="warn"):
    env.update(LAZTTY_LOG_FILE=str(log),
               RUST_LOG=f"{base_filter},laztty::webview_input=debug")


@contextmanager
def record_fixture_click(window, output, report, label, point, placement):
    """Diagnostics only, from this fixture's HWND and log. Never retry or bless an input."""
    log = output / f"{label}-client.log"
    row = {"started_utc": now_utc(), "client_px": point, "placement_px": placement,
           "native_log": log.name}
    report.setdefault("click_evidence", {})[label] = row
    try:
        offset = log.stat().st_size
    except OSError:
        offset = 0
    try:
        yield
    except Exception:
        row["failed_utc"] = now_utc()
        image = output / f"{label}-click-failed.png"
        try:
            window.capture().save(image)
            row["failure_image"] = image.name
        except Exception as error:
            row["capture_error"] = str(error)
        try:
            with log.open("rb") as native:
                native.seek(offset)
                row["native_events"] = [line.decode("utf-8", errors="replace").strip() for line in native
                                        if b"laztty::webview_input:" in line][-16:]
        except OSError as error:
            row["log_error"] = str(error)
        print(f"Orzma fixture click failed: {json.dumps(row)}", flush=True)
        raise


def use_hosted_cursor_alignment(enabled):
    return (enabled and os.getenv("GITHUB_ACTIONS") == "true"
            and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted")


def align_cursor_with_retry(
    set_pos,
    get_pos,
    target,
    *,
    deadline_s=1.0,
    interval_s=0.02,
    verify=None,
    error_message="Windows cursor did not reach the target point",
):
    """Retry cursor placement briefly after SwitchDesktop until Windows applies it."""
    deadline = time.monotonic() + deadline_s
    while True:
        set_pos(*target)
        observed = get_pos()
        if observed == target and (verify is None or verify(observed)):
            return
        if time.monotonic() >= deadline:
            raise RuntimeError(f"{error_message} (expected {target}, observed {observed})")
        time.sleep(interval_s)


def verify_click(window, browser, before, results, name, point, expected, *, click=None):
    """Keep the last observed state without changing which gestures pass."""
    prior = before["pointerEvents"]
    sequence = prior[-1]["sequence"] if prior else 0
    count = len(before["clicks"])
    probe = {"host_px": point, "expected_dom_css_px": expected, "events": [],
             "pointer_events": [], "started_utc": now_utc()}
    results[name] = probe
    probe["win32_messages"] = (window.click if click is None else click)(point)

    def observed():
        state = browser.state()
        probe.update(
            events=state["clicks"][count:], sampled_utc=now_utc(),
            pointer_events=[event for event in state["pointerEvents"] if event["sequence"] > sequence],
        )
        return state

    if expected is None:
        # Allow Chromium to dispatch a click before querying for misrouting.
        time.sleep(0.2)
        after = observed()
    else:
        def clicked():
            state = observed()
            return state if probe["events"] else None

        after = window.until(clicked, f"{name} native WebView click")
    received = probe["events"]
    if after["documentId"] != before["documentId"]:
        raise RuntimeError(f"{name}: the WebView document changed during the click")
    if expected is None:
        if received:
            raise RuntimeError(f"{name}: the previous WebView position received a click: {received}")
    elif (len(received) != 1 or not received[0]["trusted"] or received[0]["target"] != "probe"
          or any(abs(got - want) > 1 for got, want in zip(received[0]["point"], expected))):
        raise RuntimeError(f"{name}: expected one trusted DOM click at {expected}, received {received}")
