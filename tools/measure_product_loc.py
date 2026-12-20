# /// script
# requires-python = ">=3.12"
# dependencies = ["tree-sitter==0.25.2", "tree-sitter-rust==0.24.2"]
# ///
"""Count first-party Rust lines in one or two Git revisions, without a build."""

import argparse
from collections import defaultdict
from io import BytesIO
from pathlib import PurePosixPath
import posixpath
import re
import subprocess
import tarfile

from tree_sitter import Language, Parser
import tree_sitter_rust

PARSER = Parser(Language(tree_sitter_rust.language()))
TEST_FEATURES = {"test-support", "gpu-audit", "apc-fuzzing", "resume-fuzzing"}
COMMENTS = {"line_comment", "block_comment"}


def cfg_values(expression):
    """Possible truth values in non-test builds (unknown platform/flags vary)."""
    if expression in {"test", "kani"}:
        return {False}
    if match := re.fullmatch(r'feature\s*=\s*"([^"]+)"', expression):
        if match[1] in TEST_FEATURES:
            return {False}
    if match := re.fullmatch(r"(all|any|not)\s*\((.*)\)", expression, re.S):
        operator, args = match.groups()
        fields = []
        start = depth = 0
        for i, char in enumerate(args):
            if char == "," and depth == 0:
                fields.append(args[start:i].strip())
                start = i + 1
            depth += (char == "(") - (char == ")")
        if args[start:].strip():
            fields.append(args[start:].strip())
        options = [cfg_values(field) for field in fields]
        if operator == "not" and len(options) == 1:
            return {not value for value in options[0]}
        if operator == "all":
            possible = {False} if any(False in v for v in options) else set()
            return possible | ({True} if all(True in v for v in options) else set())
        if operator == "any":
            possible = {False} if all(False in v for v in options) else set()
            return possible | ({True} if any(True in v for v in options) else set())
    return {True, False}


def test_only(attribute):
    token = attribute.decode("utf-8").strip()
    if re.fullmatch(r"#\s*\[\s*test\s*\]", token):
        return True
    match = re.fullmatch(r"#\s*\[\s*cfg\s*\((.*)\)\s*\]", token, re.S)
    return bool(match and True not in cfg_values(match[1].strip()))


def blank(mask, node):
    start, end = node.start_byte, node.end_byte
    mask[start:end] = re.sub(rb"[^\r\n]", b" ", mask[start:end])


def scan(source, path):
    """Return all code, product code, and test-only out-of-line modules."""
    full = bytearray(source)
    product = bytearray(source)
    external = set()
    root = PARSER.parse(source).root_node
    if root.has_error:
        raise ValueError(f"cannot classify Rust reliably: {path} has a syntax error")
    parts = PurePosixPath(path)

    def visit(node, module_dir, in_test=False):
        children = node.named_children
        gated = [c for c in children if c.type == "inner_attribute_item"]
        if any(test_only(attr.text.replace(b"#!", b"#", 1)) for attr in gated):
            in_test = True
            blank(product, node)
        pending = []
        for child in children:
            if child.type in COMMENTS:
                blank(full, child)
                blank(product, child)
                continue
            if child.type == "attribute_item":
                pending.append(child)
                continue
            is_test = in_test or any(test_only(attr.text) for attr in pending)
            if is_test:
                for attr in pending:
                    blank(product, attr)
                blank(product, child)
                if (separator := child.next_sibling) is not None and separator.type == ",":
                    blank(product, separator)
            next_dir = module_dir
            if child.type == "mod_item":
                name = child.child_by_field_name("name").text.decode("utf-8").removeprefix("r#")
                next_dir = module_dir / name
                if is_test and child.child_by_field_name("body") is None:
                    for attr in pending:
                        if match := re.fullmatch(rb'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]', attr.text):
                            module = PurePosixPath(posixpath.normpath(parts.parent / match[1].decode()))
                            external.add(str(module))
                            directory = module.parent if module.stem == "mod" else module.with_suffix("")
                            if directory != parts.parent:
                                external.add(str(directory) + "/")
                            break
                    else:
                        external.update((str(next_dir.with_suffix(".rs")), str(next_dir / "mod.rs")))
                        external.add(str(next_dir) + "/")
            pending.clear()
            visit(child, next_dir, is_test)

    module_dir = parts.parent if parts.stem in {"lib", "main", "mod"} else parts.with_suffix("")
    visit(root, module_dir)
    return full, product, external


def totals(files):
    scanned = {path: scan(source, path) for path, source in sorted(files.items())}
    external = set().union(*(item[2] for item in scanned.values()))
    counts = defaultdict(lambda: [0, 0])
    for path, (full, product, _) in scanned.items():
        _, crate, target, *rest = path.split("/")
        explicit_test = target == "tests" or any(p in {"tests", "tests.rs"} for p in rest)
        test_file = explicit_test or path in external or any(p.endswith("/") and path.startswith(p) for p in external)
        code = sum(bool(line.strip()) for line in full.splitlines())
        production = 0 if test_file else sum(bool(line.strip()) for line in product.splitlines())
        counts[crate][0] += production
        counts[crate][1] += code - production
    counts["TOTAL"] = list(map(sum, zip(*counts.values()))) if counts else [0, 0]
    return dict(counts)


def read_revision(ref):
    sha = subprocess.check_output(
        ("git", "rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}"), text=True
    ).strip()
    archive = BytesIO(subprocess.check_output(("git", "archive", sha, "crates")))
    with tarfile.open(fileobj=archive) as tree:
        files = {
            member.name: tree.extractfile(member).read()
            for member in tree
            if member.isfile() and re.fullmatch(r"crates/[^/]+/(src|tests)/.+\.rs", member.name)
        }
    return sha, totals(files)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("base", help="Git commit, branch or tag")
    cli.add_argument("head", nargs="?", help="optional comparison revision")
    args = cli.parse_args()
    base, before = read_revision(args.base)
    print(f"Base: {base}")
    if args.head:
        head, after = read_revision(args.head)
        print(f"Head: {head}")
    else:
        after = before
    print(f"{'Crate':<20} {'Product':>8} {'Tests':>8}" +
          (f" {'ΔProduct':>9} {'ΔTests':>8}" if args.head else ""))
    for name in sorted((before.keys() | after.keys()) - {"TOTAL"}) + ["TOTAL"]:
        a, b = before.get(name, [0, 0])
        c, d = after.get(name, [0, 0])
        print(f"{name:<20} {c:>8,d} {d:>8,d}" +
              (f" {c-a:>+9,d} {d-b:>+8,d}" if args.head else ""))


if __name__ == "__main__":
    main()
