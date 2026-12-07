# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2"]
# ///
"""Recheck a complete two-transport WebView GUI report against its saved captures."""

import argparse
import json
from pathlib import Path

from PIL import Image, ImageChops


def color_bounds(image, color):
    rgb = image.convert("RGB")
    diff = ImageChops.difference(rgb, Image.new("RGB", rgb.size, tuple(color)))
    red, green, blue = diff.split()
    distance = ImageChops.lighter(ImageChops.lighter(red, green), blue)
    return distance.point([255 if level <= 3 else 0 for level in range(256)]).getbbox()


def verify_documents(mode, case):
    fresh, retired, dom = case["fresh"], case["retired"], case["dom"]
    order = [
        ("normal-mount", "normal-unmount"),
        ("normal-remount", "atomic-unmount-remount"),
        ("atomic-unmount-remount", "alt-unmount"),
        ("alt-remount", "alt-scrolled-away"),
        ("alt-remount-after-scroll", "alt-region-anchor-deleted"),
        ("alt-remount-after-region", "alt-mount-gone-on-exit"),
        ("normal-remount-after-alt", "normal-history-cleared"),
        ("normal-remount-after-history-clear", "normal-region-anchor-deleted"),
        ("normal-remount-after-region", "unregister"),
    ]
    if len(set(fresh.values())) != len(order):
        raise ValueError(f"{mode}: expected a fresh DOM after each placement teardown")
    for created, destroyed in order:
        identity = fresh[created]
        if identity != retired[destroyed] or dom[created]["value"] != "" or dom[created]["document_id"] != identity:
            raise ValueError(f"{mode}: incorrect DOM creation/teardown at {created}, {destroyed}")
    for created, checkpoints in (
        ("normal-mount", ("normal-mount-resized", "normal-resize-clipped")),
        ("atomic-unmount-remount", ("normal-hidden-in-alt", "normal-restored-after-alt", "alt-mount-resized",
                                     "alt-resize-clipped", "alt-width-anchor-hidden", "alt-width-anchor-restored")),
        ("alt-remount-after-scroll", ("alt-region-guard-unmoved", "alt-region-lines-inserted",
                                      "alt-region-lines-deleted")),
        ("normal-remount-after-alt", ("normal-scroll-partial", "normal-scrolled-away", "normal-wheel-restored")),
        ("normal-remount-after-history-clear", ("normal-region-before-insert", "normal-region-line-inserted",
                                               "normal-region-line-deleted")),
    ):
        for stage in checkpoints:
            if dom[stage]["document_id"] != fresh[created] or not dom[stage]["value"]:
                raise ValueError(f"{mode}/{stage}: DOM or typed input was lost")


def verify(report_path):
    data = json.loads(report_path.read_text(encoding="utf-8"))
    if not data["passed"] or set(data["cases"]) != {"apc", "socket"}:
        raise ValueError("A complete successful APC and socket run is required")
    for mode, case in data["cases"].items():
        if not case["passed"] or case["terminal_exit"] != 0:
            raise ValueError(f"{mode}: terminal validation failed")
        for screen in ("normal", "alt"):
            required_frames = {f"{screen}-{stage}" for stage in (
                "mount", "scroll-shifted", "resize-clipped", "resize-restored", "unmount"
            )}
            required_clicks = {f"{screen}-{stage}" for stage in (
                "mount", "scroll-shifted", "resize-visible", "resize-hidden", "unmount"
            )}
            missing = required_frames.difference(case["frames"]) | required_clicks.difference(case["clicks"])
            if missing:
                raise ValueError(f"{mode}: missing GUI evidence for {sorted(missing)}")
        verify_documents(mode, case)
        frames = case["frames"]
        glyph_before = frames["normal-region-before-insert"]["glyph_px"]
        glyph_inserted = frames["normal-region-line-inserted"]["glyph_px"]
        ch = case["cell_px"][1]
        if glyph_inserted != [glyph_before[0], glyph_before[1] + ch, glyph_before[2], glyph_before[3] + ch]:
            raise ValueError(f"{mode}: insert-line moved the primary glyph to {glyph_inserted}")
        if frames["normal-region-line-deleted"]["glyph_px"] != glyph_before:
            raise ValueError(f"{mode}: delete-line did not restore the primary glyph")
        for stage, frame in case["frames"].items():
            with Image.open(report_path.parent / frame["screenshot"]) as shot:
                # The page has an opaque magenta background. The reference
                # cell run uses a distinct color outside its bounds.
                actual = color_bounds(shot, (247, 7, 183))
                rect = list(actual) if actual is not None else None
                if list(shot.size) != frame["client_px"] or rect != frame["expected_rect_px"]:
                    raise ValueError(f"{mode}/{stage}: capture shows {rect}, expected {frame['expected_rect_px']}")
                if frame["marker_color"]:
                    marker = color_bounds(shot, frame["marker_color"])
                    if marker is None or list(marker) != frame["expected_marker_px"]:
                        raise ValueError(f"{mode}/{stage}: reference cells at {marker}, expected {frame['expected_marker_px']}")
                if frame.get("glyph_color"):
                    glyph = color_bounds(shot, frame["glyph_color"])
                    if (list(glyph) if glyph else None) != frame["glyph_px"]:
                        raise ValueError(f"{mode}/{stage}: foreground glyph at {glyph}, expected {frame['glyph_px']}")
        for stage, click in case["clicks"].items():
            expected = click["expected_dom_px"]
            actual = click["dom_px"]
            if expected is None:
                accepted = actual is None and click["hit_count"] == 0
            else:
                accepted = (
                    click["hit_count"] == 1 and click["trusted"] and actual is not None
                    and len(actual) == len(expected) == 2
                    and all(abs(a - b) <= 1 for a, b in zip(actual, expected))
                )
            if not accepted or click["host_messages"] != [512, 513, 514]:
                raise ValueError(f"{mode}/{stage}: click result {actual}, expected {expected}")
        print(f"{mode}: {len(case['frames'])} captures and {len(case['clicks'])} clicks verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    verify(parser.parse_args().report)
