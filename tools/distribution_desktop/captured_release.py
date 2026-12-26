"""Exercise normal and cancelled captured releases through the real HWND and WebView."""
from .window import WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, check, pack_point, post


def verify_capture(window, browser, rect, report):
    before = browser.state()
    dpr = before["dpr"]
    left, top = rect[:2]

    def location(x, y):
        return pack_point(left + round(x * dpr), top + round(y * dpr))

    first = before["pointerEvents"][-1]["sequence"] if before["pointerEvents"] else 0
    initial_clicks = len(before["clicks"])
    expected = []

    def observed():
        state = browser.state()
        report["pointer"] = [e for e in state["pointerEvents"] if e["sequence"] > first]
        report["clicks"] = state["clicks"][initial_clicks:]
        return [e for e in report["pointer"] if e["kind"] in ("mousedown", "mouseup")]

    def expect(kind, xy, target):
        expected.append((kind, xy, target))
        ready = window.until(lambda: (events if len(events := observed()) >= len(expected) else None),
                             f"capture: {kind} {xy}")
        if len(ready) != len(expected):
            raise RuntimeError(f"Unexpected number of button events: {ready}")
        for event, (k, point, node) in zip(ready, expected):
            if (event["kind"] != k or not event["trusted"] or event["target"] != node
                    or any(abs(a-b) > 1 for a, b in zip(event["point"], point))
                    or event["buttons"] != int(k == "mousedown")):
                raise RuntimeError(f"Expected trusted {k} on {node!r} at {point}, got {event}")

    def press(x, y, *, after_leave=False):
        window.require_owner()
        # Windows can invalidate hover immediately before an in-bounds button-down.
        moves = (WM_MOUSEMOVE, 0x02A3) if after_leave else (WM_MOUSEMOVE,)  # WM_MOUSELEAVE
        for msg in (*moves, WM_LBUTTONDOWN):
            check(post(window.hwnd, msg, int(msg == WM_LBUTTONDOWN), location(x, y)))
        expect("mousedown", (x, y), "probe")

    press(18, 10, after_leave=True)
    window.message(WM_MOUSEMOVE, 1, location(26, 14))  # Drag with the button held.
    window.message(0x02A3)  # WM_MOUSELEAVE invalidates the cached hover position.
    window.message(WM_LBUTTONUP, 0, location(30, 17))
    expect("mouseup", (30, 17), "probe")

    press(40, 13)
    window.message(0x001F)  # WM_CANCELMODE makes DefWindowProc release actual capture.
    expect("mouseup", (-1, -1), "")
    window.message(WM_LBUTTONUP, 0, location(40, 13))

    # Conversely, a stale in-page hover must not deliver an out-of-page press.
    window.message(WM_MOUSEMOVE, 0, location(18, 10))
    window.message(WM_LBUTTONDOWN, 1, location(-4, 10))
    window.message(WM_LBUTTONUP, 0, location(-4, 10))

    # A fresh click acts as a queue barrier and detects wrong or duplicate events.
    press(49, 18)
    window.message(WM_LBUTTONUP, 0, location(49, 18))
    expect("mouseup", (49, 18), "probe")
    clicks = window.until(lambda: (c if (c := browser.state()["clicks"][initial_clicks:])
                                   and c[-1]["point"][0] >= 48 else None), "final captured click")
    activations = [c for c in clicks if c["target"] == "probe"]
    if (len(activations) != 2 or any(not c["trusted"] or any(abs(a-b) > 1 for a,b in zip(c["point"], p))
                                    for c,p in zip(activations, ((30,17), (49,18))))):
        raise RuntimeError(f"Wrong button activations after normal and cancelled capture: {clicks}")
