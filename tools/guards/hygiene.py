"""Reject machine-local references in tracked, first-party files."""
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[2]
LOCAL = re.compile(
    rb"[a-z](?::|%3a)(?:[/\\]|%5c|%2f)+users(?:[/\\]|%5c|%2f)"
    rb"|pcrunner[-]workspace|\.(?:pi[/\\]+agent|codex|claude)[/\\]+(?:sessions|projects)[/\\]"
    rb"|\b(?:agent|codex|claude|pi)[ _-]+session(?:[ _-]id)?[ :=]+[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}\b",
    re.I,
)
HANDOFF = re.compile(r"(?:^|/)(?:[\w.-]+[-_.])?handoff(?:[-_.][\w.-]+)?\.(?:md|txt|jsonl?)$", re.I)


def violations(path, data):
    if HANDOFF.search(path) or LOCAL.search(path.encode()):
        yield f"{path}: remove local agent files from the index"
    if b"\0" in data[:8192]:
        return
    for match in LOCAL.finditer(data):
        line = data.count(b"\n", 0, match.start()) + 1
        yield f"{path}:{line}: use a portable path or remove the agent session reference"


def main():
    paths = subprocess.check_output(["git", "ls-files", "-z", "--", ".", ":!vendor"], cwd=ROOT)
    failed = False
    for name in paths.decode().split("\0")[:-1]:
        file = ROOT / name
        if file.is_symlink() or not file.is_file():
            continue
        for error in violations(name, file.read_bytes()):
            print(error)
            failed = True
    return failed


if __name__ == "__main__":
    raise SystemExit(main())
