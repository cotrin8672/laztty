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


# Only the reviewed functions may relax these lints. Do not grandfather entire files.
EXCEPTIONS = {
    ('crates/terminal-core/src/lib.rs', 'unsafe_code'): {'bundled_conpty_loaded'},
    ('crates/terminal-core/src/interrupt.rs', 'unsafe_code'): {
        'new', 'stop', 'visit_processes', 'collect', 'wait_branch',
    },
    ('crates/terminal-render/src/com_bridge.rs', 'clippy::disallowed_methods'): {'into_windows'},
}
LINT = re.compile(r'\b(?:unsafe_code|unsafe_op_in_unsafe_fn|clippy::(?:all|style|restriction|disallowed_methods|undocumented_unsafe_blocks|mem_forget))\b')
NON_CODE = re.compile(
    r"b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\])'"
    r'|//[^\n]*|/\*.*?\*/|r(#+)".*?"\1|"(?:\\.|[^"\\])*"',
    re.S,
)


def suppressions(path, data):
    # Scan common Rust attribute forms, not prose, reasons or quoted examples.
    code = NON_CODE.sub(lambda m: ' ' + '\n' * m[0].count('\n'), data.decode('utf-8'))
    # Clippy also sees crossbeam's internal transmute in select_biased!.
    for use in re.finditer(r'\btransmute\b', code):
        line = code.count('\n', 0, use.start()) + 1
        yield f'{path}:{line}: replace transmute with a typed conversion'
    seen = set()
    for attr in re.finditer(r'#\s*(!?)\s*\[([^]]*)\]', code):
        for override in re.finditer(r'\b(?:allow|expect)\s*\(([^)]*)\)', attr[2]):
            for lint in LINT.findall(re.sub(r'\s*::\s*', '::', override[1])):
                decl = re.match(r'\s*(?:pub\s+)?fn\s+(\w+)', code[attr.end():])
                name = decl[1] if decl and not attr[1] else None
                if name in EXCEPTIONS.get((path, lint), ()) and (lint, name) not in seen:
                    seen.add((lint, name))
                    continue
                line = code.count('\n', 0, attr.start()) + 1
                yield f'{path}:{line}: do not suppress {lint}; use a typed boundary or document the unsafe operation'


def violations(path, data):
    if HANDOFF.search(path) or LOCAL.search(path.encode()):
        yield f"{path}: remove local agent files from the index"
    if b"\0" in data[:8192]:
        return
    if path.endswith('.rs') and any(token in data for token in (
            b'transmute', b'unsafe_code', b'unsafe_op_in_unsafe_fn', b'clippy')):
        yield from suppressions(path, data)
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
