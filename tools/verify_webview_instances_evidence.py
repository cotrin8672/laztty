# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2"]
# ///
"""Verify saved Windows multi-instance WebView composition and click evidence."""

import argparse
import json
from pathlib import Path

from PIL import Image
from verify_webview_evidence import color_bounds


def verify_capture(path, frame, palette, stage):
    with Image.open(path) as source:
        shot = source.convert("RGB")
    if list(shot.size) != frame["client_px"]:
        raise ValueError(f"{stage}: expected client size {frame['client_px']}, got {shot.size}")
    for alias, color in palette.items():
        bounds = color_bounds(shot, color)
        actual = list(bounds) if bounds else None
        if actual != frame["expected_px"][alias] or actual != frame["actual_px"][alias]:
            raise ValueError(f"{stage}/{alias}: unexpected bounds {actual}")
    return shot


def verify_click(stage, click):
    if click["host_messages"] != [512, 513, 514]:
        raise ValueError(f"{stage}: expected host mouse messages")
    hit = {alias: entries for alias, entries in click["events"].items() if entries}
    winner = click["winner"]
    if winner is None and not hit:
        return
    if set(hit) != {winner} or len(hit[winner]) != 1:
        raise ValueError(f"{stage}: wrong click target {hit}")
    event = hit[winner][0]
    actual, expected = event["point"], click["expected_dom_px"]
    if not event["trusted"] or len(actual) != 2 or any(abs(a - b) > 1 for a, b in zip(actual, expected, strict=True)):
        raise ValueError(f"{stage}: click arrived at {actual}, expected {expected}")


def verify_lifecycle(report):
    if report["destroyed"] != ["alpha", "beta", "passive", "other", "right"]:
        raise ValueError("Incomplete handle and connection teardown")
    if report["panes"]["left"]["pid"] == report["panes"]["right"]["pid"]:
        raise ValueError("Both panes used the same ConPTY child")
    operations = [item for item in report["operations"] if item["action"] == "socket"]
    shared = next(item for item in operations if item["message"].get("entry") == "shared.html")["result"]
    new = next(item for item in operations if item["message"]["op"] == "new_instance")
    if new["message"]["handle"] != shared["handle"] or new["result"]["instance"] == shared["instance"]:
        raise ValueError("The shared handle did not create a distinct second instance")
    dom, retired = report["dom"], report["retired"]
    independent = dom["shared-handle-independent"]
    raised = dom["raise-keeps-both-docs"]
    if raised != independent:
        raise ValueError("Raising an instance replaced a live DOM")
    if independent["alpha"]["id"] == independent["beta"]["id"]:
        raise ValueError("The two instances shared a DOM")
    for alias in ("alpha", "beta"):
        if independent[alias]["value"] != alias:
            raise ValueError(f"{alias}: independent input was lost")
    named_fresh = dom["named-remount-fresh"]["alpha"]
    if (retired["named-unmount"] != {"alpha": independent["alpha"]["id"]}
        or named_fresh["id"] == independent["alpha"]["id"] or named_fresh["value"] != ""
        or dom["named-unmount-keeps-beta"]["beta"] != independent["beta"]):
        raise ValueError("Named unmount did not replace just the named document")
    before = dom["before-unmount-all"]
    after = dom["bulk-remount-keeps-right-and-refreshes-left"]
    if after["right"] != before["right"]:
        raise ValueError("Pane-local unmount all replaced the other pane's document")
    for alias in ("alpha", "beta", "passive", "other"):
        if retired["pane-local-apc-unmount-all"][alias] != before[alias]["id"] or after[alias]["id"] == before[alias]["id"]:
            raise ValueError(f"{alias}: pane-local unmount all did not retire its document")


def verify(report_path):
    report = json.loads(report_path.read_text(encoding="utf-8"))
    if (
        not report["passed"] or report["terminal_exit"] != 0
        or report["input_desktop_before"] != report["input_desktop_after"]
    ):
        raise ValueError("A successful private-desktop run is required")
    frames, clicks, palette = report["frames"], report["clicks"], report["palette"]
    required_frames = {
        "two-instances", "alpha-raised", "named-unmount", "passive-overlay", "both-panes",
        "pane-local-apc-unmount-all", "multiple-remount", "unregister-shared-handle",
        "disconnect-guest", "unregister-left", "all-removed",
    }
    required_clicks = {
        "beta-on-top": "beta",
        "raised-alpha-wins": "alpha",
        "passive-passes-pointer": "alpha",
        "divider-clips-left-pointer": None,
        "other-pane-still-interactive": "right",
        "other-handle-still-interactive": "other",
        "right-still-interactive": "right",
    }
    missing = required_frames.difference(frames) | set(required_clicks).difference(clicks)
    if missing:
        raise ValueError(f"Missing required stages {sorted(missing)}")
    cw, ch = report["cell_px"]
    probes = {
        "two-instances": ((11 * cw, 7 * ch), "beta"),
        "alpha-raised": ((11 * cw, 7 * ch), "alpha"),
        "passive-overlay": (tuple(clicks["passive-passes-pointer"]["host_px"]), "passive"),
    }
    for stage, frame in frames.items():
        png = verify_capture(report_path.parent / frame["screenshot"], frame, palette, stage)
        if stage in probes:
            point, winner = probes[stage]
            if any(abs(a - b) > 3 for a, b in zip(png.getpixel(point), palette[winner], strict=True)):
                raise ValueError(f"{stage}: the topmost visible instance at {point} was not {winner}")
    for stage, click in clicks.items():
        if stage in required_clicks and click["winner"] != required_clicks[stage]:
            raise ValueError(f"{stage}: wrong expected click target {click['winner']}")
        verify_click(stage, click)
    verify_lifecycle(report)
    print(f"{len(frames)} captures, {len(clicks)} native click records, and owner cleanup verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    verify(parser.parse_args().report)
