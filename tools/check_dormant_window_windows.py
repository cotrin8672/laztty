# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=12.1", "psutil>=6"]
# ///
"""Render restored panes through an isolated test server and the actual window client."""

import json
from pathlib import Path
import shutil
import subprocess
import tempfile

import psutil

from build_windows import ROOT, VERSION, binary_arch, stage_conpty
from check_session_server_windows import Check, USER, submit
from win32_harness import capture, chord, place_on_screen, type_keys, wait_until

TEST = "session_server::tests::dormant::dormant_window_fixture"


def test_binary():
    build = subprocess.run(
        ["cargo", "test", "--locked", "-p", "laztty", "--bin", "laztty", "--no-run",
         "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8", check=True,
    )
    (binary,) = (
        Path(item["executable"]) for item in map(json.loads, build.stdout.splitlines())
        if item["reason"] == "compiler-artifact" and item["target"]["name"] == "laztty"
        and item["target"]["kind"] == ["bin"] and item["profile"]["test"] and item["executable"]
    )
    return binary


def exercise(check):
    check.env["LAZTTY_DORMANT_TEST_CONFIG"] = str(check.profile)
    client = check.open("waiting", ["--ignored", "--exact", TEST, "--nocapture"], check.root)
    place_on_screen(client.hwnd)
    process = psutil.Process(client.process.pid)

    def fixtures():
        matches = []
        for child in process.children():
            try:
                if Path(child.exe()).samefile(check.binary):
                    matches.append(child)
            except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
                # ConPTY helpers may disappear during enumeration. Do not
                # hide an inspection failure for a child that is still alive.
                if child.is_running():
                    raise
        return matches

    def markers(name, expected):
        # Default window has a left tab strip (~19% of the width).
        # Sample left, single and right pane centers in the remaining area.
        # GPU presentation is asynchronous with respect to the key event.
        def presented():
            frame = capture(client.hwnd).convert("RGB")
            w, h = frame.size

            def has_text(x):
                area = frame.crop((int(w * (x - .08)), int(h * .39), int(w * (x + .08)), int(h * .64)))
                # A separator is a tall solid line, never a cluster of glyphs.
                bright = [i % area.width for i, rgb in enumerate(area.get_flattened_data()) if min(rgb) > 140]
                return len(bright) >= 30 and len(set(bright)) >= 10

            if tuple(map(has_text, (.39, .595, .80))) != expected:
                return None
            if name == "mixed":
                # Wait for the child to render text on the right before typing.
                output = frame.crop((int(.60 * w), int(.08 * h), int(.80 * w), int(.23 * h)))
                if sum(min(rgb) > 140 for rgb in output.get_flattened_data()) < 40:
                    return None
            return frame

        frame = wait_until(presented, 15, name, interval=.08)
        frame.save(check.output / f"{name}.png")
        check.record(name, markers=expected)
        return frame

    def left_brightness(frame):
        w, h = frame.size
        label = frame.crop((int(w * .31), int(h * .39), int(w * .47), int(h * .64)))
        return label.getextrema()[0][1]

    def click_pane(x, focused):
        w, h = initial.size
        point = (h // 2 << 16) | int(w * x)
        for msg, state in ((0x200, 0), (0x201, 1), (0x202, 0)):
            assert USER.PostMessageW(client.hwnd, msg, state, point)
        # The inactive pane is dimmed. Use the initial focused label as a
        # reference so a failed click cannot pass as silently discarded input.
        def presented():
            frame = capture(client.hwnd).convert("RGB")
            peak = left_brightness(frame)
            if peak > 140 and (peak >= initial_peak - 5) == focused:
                return frame
            return None
        return wait_until(presented, 10, "pane focus change", interval=.08)

    initial = markers("two-waiting", (True, False, True))
    initial_peak = left_brightness(initial)
    assert not fixtures()
    chord(client.hwnd, 0x75)  # F6 selects the second tab.
    markers("one-waiting", (False, True, False))
    assert not fixtures()
    chord(client.hwnd, 0x71)  # F2 splits the waiting pane to its right.
    markers("mixed", (True, False, False))
    children = wait_until(fixtures, 10, "new terminal child")
    assert len(children) == 1, children
    check.record("only the new pane started a child", pid=children[0].pid)
    click_pane(.39, True)
    type_keys(client.hwnd, "discard")
    markers("typing-on-waiting", (True, False, False))
    assert fixtures() == children
    click_pane(.80, False)
    # If "discard" leaked to the terminal, its command would be "discardQUIT".
    submit(client, "QUIT")
    wait_until(lambda: not children[0].is_running(), 10, "test child exited")
    markers("after-child-exit", (False, True, False))
    assert not fixtures()
    check.detach(client)


def main():
    binary = test_binary()
    USER.SetProcessDPIAware()
    previous = USER.GetForegroundWindow()
    try:
        with tempfile.TemporaryDirectory(prefix="laztty-waiting-", ignore_cleanup_errors=True) as folder:
            root = Path(folder)
            exe = root / "window-test.exe"
            shutil.copyfile(binary, exe)
            stage_conpty(root, binary_arch(exe.read_bytes()))
            check = Check(exe, root, ROOT / "target/measurements/dormant-window")
            check.record("test build", conpty=VERSION, source=binary.name)
            check.finish(lambda: exercise(check))
    finally:
        if previous and USER.IsWindow(previous):
            USER.SetForegroundWindow(previous)


if __name__ == "__main__":
    main()
