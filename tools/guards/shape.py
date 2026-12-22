"""Compare tracked working-tree files against the same base as CI quality checks."""
from collections import Counter
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools'))
from quality_complexity import TEST_ATTR, is_test_path, strip_code


def product_lines(text):
    # Like Rune, count physical lines outside inline test items, including comments.
    count = depth = 0
    skipping = False
    for line in text.splitlines():
        line = line.strip()
        if not skipping and (line == '#[cfg(test)]' or TEST_ATTR.match(line)):
            skipping = True
            continue
        if not skipping:
            count += 1
            continue
        code = strip_code(line).rstrip()
        depth += code.count('{') - code.count('}')
        if depth <= 0 and ('}' in code or code.endswith((';', ','))):
            skipping = False
            depth = 0
    return count


def severity(before, now, soft, hard):
    if now <= soft or now <= before:
        return None
    return 'error' if before > soft or now >= hard else 'warning'


def git(*args):
    return subprocess.check_output(['git', *args], cwd=ROOT).decode('utf-8')


def folders(paths):
    return Counter(path.rpartition('/')[0] for path in paths)


def main(base):
    scope = ['--', 'crates', 'tools']
    old = set(git('ls-tree', '-rz', '--name-only', base, *scope).split('\0')[:-1])
    current = set(git('ls-files', '-z', *scope).split('\0')[:-1])
    failed = False

    def compare(path, before, now, soft, hard, unit):
        nonlocal failed
        level = severity(before, now, soft, hard)
        if level:
            failed |= level == 'error'
            print(f'::{level} file={path}::{path}: {before} -> {now} {unit} '
                  f'(warn > {soft}, stop at {hard}; split by responsibility before growing further)')

    previous = folders(old)
    for folder, count in sorted(folders(current).items()):
        compare(folder, previous[folder], count, 40, 60, 'direct files')
    changed = git('diff', '--name-only', '-z', base, '--', 'crates').split('\0')
    for path in sorted(current.intersection(changed)):
        if not path.endswith('.rs') or is_test_path(path):
            continue
        now = product_lines((ROOT / path).read_text(encoding='utf-8'))
        if now > 800:
            before = product_lines(git('show', f'{base}:{path}')) if path in old else 0
            compare(path, before, now, 800, 1500, 'non-test Rust lines')
    return failed


if __name__ == '__main__':
    raise SystemExit(main(sys.argv[1] if len(sys.argv) > 1 else 'HEAD'))
