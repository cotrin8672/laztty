"""Two-tab layout checks for check_program_resume_windows.py --case mixed."""

import time
from pathlib import Path
from typing import NamedTuple

from check_workspace_recovery_windows import F2, F4, pane, saved_layout, shells, stop_server
from win32_harness import close, wait_until


def layout_at(directory, tab, active):
    def selected():
        state = saved_layout(directory, tab)
        if state and state["layout"]["last_location"][1] == active:
            return state["layout"]
    return wait_until(selected, 12, f"saved tab {tab}, pane {active}", interval=.05)


def shape(layout):
    return [(tab["id"], tab["layout"]) for tab in layout["tabs"]]


def ready_pane(check, client, label, *, split=False):
    # Discovering cmd.exe can precede installation of its PTY in the restored pane.
    # Wait for its green prompt in the right split or the left half of the new tab.
    start = time.monotonic()

    def prompt():
        frame = client.image()
        w, h = frame.size
        left, right = (w // 2, w) if split else (0, w // 2)
        crop = frame.crop((left, 0, right, h // 2))
        return any(
            count > 80 and g > 150 and r < 100 and b < 100
            for count, (r, g, b) in crop.getcolors(crop.width * crop.height)
        )

    wait_until(prompt, 10, f"{label} cmd prompt", interval=.05)
    check.record("cmd prompt visible", label=label, elapsed_ms=round((time.monotonic() - start) * 1000))
    return pane(check, client, label)


class MixedLayout(NamedTuple):
    directory: Path
    shell: Path
    tabs: list
    left: int
    right: int
    hidden: int

    def check_visible(self, check, client, server):
        visible, = shells(server, self.shell, 1)
        assert ready_pane(check, client, "first-active", split=True) == self.right
        assert shape(layout_at(self.directory, 0, self.right)) == self.tabs
        check.record("only the right shell started while the left pane was pending", pid=visible.pid)
        return visible

    def check_hidden(self, check, client, server, visible):
        assert shape(layout_at(self.directory, 0, self.left)) == self.tabs
        assert shells(server, self.shell, 1) == [visible]
        client.key(0x75)  # F6, reveal the other tab
        active = shells(server, self.shell, 2)
        other, = set(active) - {visible}
        # The process can exist while the selected pane is still dormant.
        # Wait for the server to publish the selection before typing.
        assert shape(layout_at(self.directory, 1, self.hidden)) == self.tabs
        assert ready_pane(check, client, "revealed") == self.hidden
        client.key(0x74)  # F5
        assert shape(layout_at(self.directory, 0, self.left)) == self.tabs
        assert set(shells(server, self.shell, 2)) == set(active)
        check.record("hidden shell started on selection; split and shell PIDs survived",
                     pid=other.pid, pane=self.hidden)
        return active


def split_and_crash(check, client, directory, server, child, item, shell):
    client.key(F2)
    shells(server, shell, 1)
    right = ready_pane(check, client, "right", split=True)
    client.key(F4)
    original = shells(server, shell, 2)
    hidden = ready_pane(check, client, "hidden")
    assert len({item["id"], right, hidden}) == 3
    layout_at(directory, 1, hidden)
    client.key(0x74)  # F5, back to the split tab
    layout = layout_at(directory, 0, right)
    candidates = [(p["id"], p["data"]["resume"]) for p in layout["panes"] if p["data"]["resume"]]
    assert candidates == [(item["id"], item["data"]["resume"])]
    check.record("mixed split and hidden tab committed", left=item["id"], right=right,
                 hidden=hidden, tabs=layout["tabs"], server=server.pid)
    # Keep the window attached until the crash, so detach cannot flush a late change.
    children = [child, *original]
    assert all(p.is_running() for p in children)
    stop_server(check, server)
    close(client.process, client.hwnd)
    wait_until(lambda: all(not p.is_running() for p in children), 12, "original panes to stop")
    return MixedLayout(directory, shell, shape(layout), item["id"], right, hidden)
