"""Shared Cargo command and image assertions for separately built Windows roles."""

import json
from pathlib import Path


TARGET = "x86_64-pc-windows-msvc"
ROLES = {
    "client": ("laztty", frozenset({"client"})),
    "server-bin": ("laztty-server", frozenset({"server-bin", "server"})),
}


def split_options(role):
    return ["--locked", "-p", "laztty", "--no-default-features", "--features", role]


def split_artifact(output, role, *, debug_assertions):
    name, features = ROLES[role]
    artifacts = [report for line in output.splitlines()
                 if (report := json.loads(line)).get("executable")
                 and report.get("target", {}).get("name") == name]
    if len(artifacts) != 1:
        raise ValueError(f"{role}: expected exactly one {name} executable from Cargo")
    artifact = artifacts[0]
    image = Path(artifact["executable"])
    profile = artifact.get("profile", {})
    if (image.name != name + ".exe" or artifact["target"].get("kind") != ["bin"]
            or set(artifact.get("features", ())) != features or profile.get("test") is not False
            or profile.get("debug_assertions") is not debug_assertions):
        raise ValueError(f"{role}: wrong image, role features, or Cargo profile")
    return image
