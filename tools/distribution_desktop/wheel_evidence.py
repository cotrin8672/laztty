"""Correlate a single wheel input with submitted presents and independent DWM pixels."""

import re


def presented_offsets(log, cell_height):
    """Only successful GUI presents emit this trace; not redraw requests or elapsed time."""
    panes = {}
    for pane, rows, sub_px in re.findall(r"presented history pane=(\d+) rows=(\d+) sub_px=(\d+)", log):
        panes.setdefault(int(pane), []).append(int(rows) * cell_height + int(sub_px))
    return panes


def distinct_monotone(offset, target, samples):
    direction = 1 if target > offset else -1
    if any(direction * (after - before) < 0 for before, after in zip([offset, *samples], samples)):
        raise ValueError(f"offsets reversed direction within one notch: {samples}")
    return list(dict.fromkeys(moved for moved in samples if moved not in (offset, target)))


def intermediate_offsets(offset, target, samples, animated, presents):
    if samples[-2:] != [target, target]:
        raise ValueError(f"expected settled offset {target}px, observed {samples}")
    pixels = distinct_monotone(offset, target, samples)
    # A split fixture always has a stationary sibling. Never join two panes'
    # trace streams or let pixels from an earlier wheel satisfy this gesture.
    moving = [stream for stream in presents.values() if stream and stream[-1] == target]
    if len(moving) != 1 or len(presents) != 2 or any(
            value != 0 for stream in presents.values() if stream is not moving[0] for value in stream):
        raise ValueError(f"expected one scrolling pane and one stationary sibling: {presents}")
    trace = moving[0]
    intermediate = distinct_monotone(offset, target, trace)
    if any(pixel not in trace for pixel in pixels):
        raise ValueError(f"displayed offsets {pixels} disagree with successful presents {trace}")
    if animated and (len(intermediate) < 2 or not pixels):
        raise ValueError(f"need two intermediate presents and visible motion; presents={intermediate}, pixels={pixels}")
    if not animated and (pixels or intermediate):
        raise ValueError(f"fractional input interpolated: presents={intermediate}, pixels={pixels}")
    return pixels
