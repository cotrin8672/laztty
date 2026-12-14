"""Local Python imports shared by CI routing and circular dependency tests."""

import ast
import collections
from pathlib import Path


def tool_imports(*, top_level_only=False):
    tools_dir = Path(__file__).resolve().parent
    py_files = sorted(tools_dir.rglob("*.py"))
    mod_names = {
        p: ".".join(p.relative_to(tools_dir).with_suffix("").parts) for p in py_files
    }
    all_mods = set(mod_names.values())
    top_mods = {m.split(".")[0] for m in all_mods}
    graph = collections.defaultdict(set)

    for path in py_files:
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
        mod = mod_names[path]
        for node in tree.body if top_level_only else ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    base = alias.name.split(".")[0]
                    if base in top_mods or alias.name.startswith("tools."):
                        graph[mod].add(alias.name.removeprefix("tools."))
            elif isinstance(node, ast.ImportFrom):
                target_mod = node.module or ""
                if node.level > 0:
                    pkg = mod.rsplit(".", 1)[0] if "." in mod else ""
                    target = f"{pkg}.{target_mod}" if pkg and target_mod else (pkg or target_mod)
                    graph[mod].add(target)
                else:
                    base = target_mod.split(".")[0]
                    if base in top_mods or target_mod.startswith("tools"):
                        graph[mod].add(target_mod.removeprefix("tools."))

    return all_mods, graph
