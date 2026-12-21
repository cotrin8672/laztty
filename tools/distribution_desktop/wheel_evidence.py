"""Decide one wheel gesture from its observed pixel offsets, never from retries."""


def intermediate_offsets(offset, target, samples, animated):
    if samples[-2:] != [target, target]:
        raise ValueError(f"expected settled offset {target}px, observed {samples}")
    direction = 1 if target > offset else -1
    if any(direction * (after - before) < 0 for before, after in zip([offset, *samples], samples)):
        raise ValueError(f"offsets reversed direction within one notch: {samples}")
    intermediate = list(dict.fromkeys(moved for moved in samples if moved not in (offset, target)))
    if animated and len(intermediate) < 2:
        raise ValueError(f"expected at least two intermediate frames in one notch, observed {intermediate}")
    if not animated and intermediate:
        raise ValueError(f"fractional input interpolated through {intermediate}")
    return intermediate
