"""Choose the Windows package layout from a canonical release version."""
import re


def release_layout(version, *, stable_only=False):
    number = r"(0|[1-9][0-9]*)"
    match = re.fullmatch(rf"{number}\.{number}\.{number}(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?", version)
    if not match:
        raise ValueError(f"invalid release version: {version!r}")
    major, minor, _, prerelease = match.groups()
    if prerelease and (stable_only or any(
        part.isdigit() and len(part) > 1 and part.startswith("0") for part in prerelease.split(".")
    )):
        raise ValueError(f"expected a stable release or valid prerelease: {version!r}")
    return "split" if (int(major), int(minor)) >= (0, 6) else "monolithic"
