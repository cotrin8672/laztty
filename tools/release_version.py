"""Choose the Windows package layout from a canonical release version."""
import os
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


def windows_candidate(tag, run):
    """Only stable monolithic tags may label and publish the legacy CI ZIP."""
    if tag:
        if not tag.startswith("v"):
            raise ValueError("expected a v-prefixed release tag")
        version = tag[1:]
        if release_layout(version) == "monolithic" and "-" not in version:
            return version, True
    return f"0.0.0-ci.{run}", False


if __name__ == "__main__":
    version, publish = windows_candidate(
        os.environ["GITHUB_REF_NAME"] if os.environ["GITHUB_REF_TYPE"] == "tag" else None,
        os.environ["GITHUB_RUN_ID"],
    )
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as outputs:
        print(f"version={version}\npublish={str(publish).lower()}", file=outputs)
