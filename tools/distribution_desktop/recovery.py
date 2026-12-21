"""Synchronize recovery input with the pane painted by the attached client."""

import time

from win32_harness import command, wait_file, wait_until


# cmd.exe renders this four-cell green bar before it reads a command.
CMD_PROMPT = "$E[48;2;32;240;64m$S$S$S$S$E[0m$G"


def _visible(frame, *, right=False, first_paint=False):
    w, h = frame.size
    left, end = (w // 2, w) if right else (0, w // 2)
    crop = frame.crop((left, 0, end, h // 2))
    # The mixed fixture is magenta, not green. Its old left pane may still be
    # visible after F4 even when the new tab's shell process already exists.
    for count, (r, g, b) in crop.getcolors(crop.width * crop.height):
        if count <= 80:
            continue
        if first_paint and r > 150 and g < 100 and b > 150:
            return True
        if not first_paint and r < 100 and g > 150 and b < 100:
            return True
    return False


def wait_first_paint(check, client):
    start = time.monotonic()
    wait_until(lambda: _visible(client.image(), first_paint=True),
               10, "first attached paint marker", interval=.05)
    check.record("initial pane paint marker visible",
                 elapsed_ms=round((time.monotonic() - start) * 1000))


def ready_pane(check, client, label, *, split=False, cwd=None, select=None):
    # The server can spawn cmd.exe before installing its PTY in the restored pane.
    start = time.monotonic()
    def shown():
        frame = client.image()
        # A targeted click requires the split, not the old unsplit prompt.
        return _visible(frame, right=split) and (select is None or _visible(frame, right=not split))

    wait_until(shown, 10, f"{label} cmd prompt", interval=.05)
    check.record("cmd prompt visible", label=label, elapsed_ms=round((time.monotonic() - start) * 1000))
    if select is not None:
        select()
    command(client.hwnd, f">{label}.txt echo %LAZTTY_PANE_ID%")
    return int(wait_file((check.cwd if cwd is None else cwd) / f"{label}.txt"))
