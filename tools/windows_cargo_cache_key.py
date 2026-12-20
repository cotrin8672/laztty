"""Identify immutable downloads and Cargo-resolved Windows dependency builds."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tomllib


def fingerprint(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def sources(lock):
    return fingerprint(sorted((p["source"], p["name"], p["version"], p.get("checksum", ""))
                              for p in lock["package"] if "source" in p))


def build(metadata, manifest):
    packages = {p["id"]: p for p in metadata["packages"]}
    members = set(metadata["workspace_members"])

    def key(pid):
        p = packages[pid]
        return (p["source"] or "local", p["name"], p["version"])

    # Workspace products are cleaned before saving. Non-member vendored crates
    # are retained; their contents and compiler config are also hashed by CI.
    external = sorted((key(n["id"]), sorted(n["features"]),
                       sorted((key(d["pkg"]), d["name"], sorted((k["kind"] or "normal", k["target"] or "")
                              for k in d["dep_kinds"])) for d in n["deps"] if d["pkg"] not in members))
                      for n in metadata["resolve"]["nodes"] if n["id"] not in members)
    return fingerprint([external, manifest.get("profile", {}), manifest["workspace"].get("resolver")])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=("sources", "build"))
    args = parser.parse_args()
    if args.kind == "sources":
        print(sources(tomllib.loads(Path("Cargo.lock").read_text(encoding="utf-8"))))
    else:
        result = subprocess.check_output(["cargo", "+stable", "metadata", "--format-version", "1",
                                          "--locked", "--filter-platform", "x86_64-pc-windows-msvc"])
        print(build(json.loads(result), tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))))


if __name__ == "__main__":
    main()
