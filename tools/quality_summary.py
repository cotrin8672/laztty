#!/usr/bin/env python3
"""Collect laztty's quality numbers into one summary and compare two summaries.

Commands:
  fetch   Download the newest `quality-summary` artifact for a branch.
  build   Gather coverage, mutation and complexity results of one CI run.
  report  Write the Markdown comparison used for the job summary and the PR comment.

CI runs only the checks that a change can affect, so a run often has no fresh coverage
or mutation results. `build` then carries those numbers over from the previous summary
and records the commit they were measured at.
"""

import argparse
import datetime as dt
import io
import json
from pathlib import Path
import re
import subprocess
import sys
import zipfile

from check_changed_coverage import MIN_LINES, display
from check_line_coverage import CORE, HOST
from quality_complexity import COMPLEXITY_LIMITS, moved_functions
from quality_methods import kani_metric, miri_metric, proptest_metric


SCHEMA = 1
ARTIFACT = "quality-summary"
COMMENT_MARKER = "<!-- laztty-quality-summary -->"
WORST_COUNT = 30
SURVIVOR_LIMIT = 50
# Upper bounds of the cognitive complexity bands shown per crate; the last band is open.
COMPLEXITY_BANDS = (5, 10, 15, 25)
CHANGED_LIMIT = 20

# Same package scopes as tools/check_line_coverage.py.
COVERAGE_SCOPES = {
    "core": CORE,
    "host": HOST,
    "workspace": None,
}
COVERAGE_LABELS = {
    "core": "コア行カバレッジ (Linux)",
    "host": "ホスト行カバレッジ (Windows)",
    "workspace": "ワークスペース行カバレッジ (Windows)",
}


# ---------------------------------------------------------------------------
# Measurements


def coverage_counts(report, scope):
    """Line and function counts of an llvm-cov JSON summary for one scope.

    Besides the totals, `crates` holds the same counts per crate and `files` holds
    [covered, total] lines per source file, keyed by its path from the repository root.
    """
    packages = COVERAGE_SCOPES[scope]
    entries = report["data"]
    if len(entries) != 1:
        raise ValueError("expected one merged llvm-cov report")
    fields = ("lines_covered", "lines_total", "functions_covered", "functions_total")
    totals = dict.fromkeys(fields, 0)
    crates, files = {}, {}
    for entry in entries[0]["files"]:
        source = re.search(r"(?:^|/)(crates/([^/]+)/src/.+)$", entry["filename"].replace("\\", "/"))
        if not source or (packages is not None and source[2] not in packages):
            continue
        summary = entry["summary"]
        counts = (summary["lines"]["covered"], summary["lines"]["count"],
                  summary["functions"]["covered"], summary["functions"]["count"])
        crate = crates.setdefault(source[2], dict.fromkeys(fields, 0))
        for field, value in zip(fields, counts):
            totals[field] += value
            crate[field] += value
        if counts[1]:
            files[source[1]] = [counts[0], counts[1]]
    if not totals["lines_total"]:
        raise ValueError(f"no measured lines for {scope}")
    return {**totals, "crates": dict(sorted(crates.items())), "files": dict(sorted(files.items()))}


def read_json(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def coverage_metrics(core_report, windows_report, windows_unit_report=None):
    metrics = {}
    for scope, path in (("core", core_report), ("host", windows_report), ("workspace", windows_report)):
        if path and Path(path).is_file():
            try:
                metrics[f"coverage.{scope}"] = coverage_counts(read_json(path), scope)
            except (ValueError, KeyError) as error:
                print(f"::warning::Skipping {scope} coverage from {path}: {error}")
    workspace = metrics.get("coverage.workspace")
    if workspace and windows_unit_report and Path(windows_unit_report).is_file():
        # The historical unit_only field includes workspace integration tests, before both E2E runs.
        try:
            unit = coverage_counts(read_json(windows_unit_report), "workspace")
            workspace["unit_only"] = {
                "lines_covered": unit["lines_covered"], "lines_total": unit["lines_total"],
                "crates": {name: [c["lines_covered"], c["lines_total"]] for name, c in unit["crates"].items()},
            }
        except (ValueError, KeyError) as error:
            print(f"::warning::Skipping unit-only coverage from {windows_unit_report}: {error}")
    return metrics


ANSI = re.compile(r"\x1b\[[0-9;]*m")


def find_file(location, name):
    """The file itself, or the first file called name under a directory (artifacts keep their own layout)."""
    if not location:
        return None
    location = Path(location)
    if location.is_file():
        return location
    return next(iter(sorted(location.rglob(name))), None) if location.is_dir() else None


def dependency_metric(log):
    """Verdicts and diagnostic counts from the `cargo deny check` log of the dependency policy job."""
    path = find_file(log, "dependencies.log")
    if not path:
        return {}
    text = ANSI.sub("", path.read_text(encoding="utf-8", errors="replace"))
    verdicts = dict(re.findall(r"\b(advisories|bans|licenses|sources) (ok|FAILED)\b", text))
    if not verdicts:
        print(f"::warning::No cargo-deny verdict in {path}")
        return {}
    diagnostics = {}
    for level, code in re.findall(r"^(warning|error)\[([\w-]+)\]", text, re.MULTILINE):
        diagnostics.setdefault(level, {}).setdefault(code, 0)
        diagnostics[level][code] += 1
    return {"dependencies": {"checks": verdicts, "diagnostics": diagnostics}}


def timings_metric(log):
    """Build and test wall times printed by tools/bench_rust_tests.py in the timings job."""
    path = find_file(log, "core-test-timings.log")
    if not path:
        return {}
    text = ANSI.sub("", path.read_text(encoding="utf-8", errors="replace"))
    steps, trials = {}, {}
    for label, seconds in re.findall(r"^(Initial build|Warm build check) wall ([0-9.]+)s", text, re.MULTILINE):
        steps[label] = float(seconds)
    for label, seconds, runs in re.findall(r"^(.+?) wall median ([0-9.]+)s \(trials ([^)]*)\)", text, re.MULTILINE):
        steps[label] = float(seconds)
        trials[label] = len(runs.split(","))
    return {"timings": {"steps": steps, "trials": trials}} if steps else {}


def check_results(needs_json):
    """The result of each quality job in this run, from the summary job's `needs` context."""
    if not needs_json:
        return {}
    try:
        needs = json.loads(needs_json)
    except ValueError:
        return {}
    return {name: value.get("result", "") for name, value in sorted(needs.items()) if isinstance(value, dict)}


def surviving_mutants(data):
    """Mutants the tests did not catch (missed or timed out), from cargo-mutants' outcomes.json."""
    survivors = []
    for outcome in data.get("outcomes", []):
        summary = outcome.get("summary")
        scenario = outcome.get("scenario")
        if summary not in ("MissedMutant", "Timeout") or not isinstance(scenario, dict):
            continue
        mutant = scenario.get("Mutant") or {}
        function = mutant.get("function") or {}
        span = mutant.get("span") or {}
        survivors.append({
            "outcome": "missed" if summary == "MissedMutant" else "timeout",
            "file": mutant.get("file", ""),
            "line": (span.get("start") or {}).get("line"),
            "function": function.get("function_name", ""),
            "replacement": mutant.get("replacement", ""),
            "name": mutant.get("name", ""),
        })
    survivors.sort(key=lambda item: (item["file"], item["line"] or 0, item["name"]))
    return survivors[:SURVIVOR_LIMIT]


def mutation_metrics(directory):
    """One metric per cargo-mutants output found under directory."""
    metrics = {}
    if not directory or not Path(directory).is_dir():
        return metrics
    for outcomes in sorted(Path(directory).rglob("mutants.out/outcomes.json")):
        label = outcomes.parent.parent.name
        try:
            data = read_json(outcomes)
            metrics[f"mutation.{label}"] = {
                **{key: int(data[key]) for key in ("total_mutants", "caught", "missed", "unviable", "timeout")},
                "survivors": surviving_mutants(data),
            }
        except (ValueError, KeyError) as error:
            print(f"::warning::Skipping mutation outcomes {outcomes}: {error}")
    return metrics


def complexity_band(score):
    return next((index for index, limit in enumerate(COMPLEXITY_BANDS) if score <= limit), len(COMPLEXITY_BANDS))


def complexity_metric(functions):
    scores = [entry["cognitive"] for entry in functions.values()]
    worst = sorted(functions.items(), key=lambda item: (-item[1]["cognitive"], item[0]))[:WORST_COUNT]
    crates = {}
    for key, entry in functions.items():
        crate = re.match(r"crates/([^/]+)/", key)
        crate = crates.setdefault(crate[1] if crate else "other",
                                  {"functions": 0, "max": 0, "bands": [0] * (len(COMPLEXITY_BANDS) + 1)})
        crate["functions"] += 1
        crate["max"] = max(crate["max"], entry["cognitive"])
        crate["bands"][complexity_band(entry["cognitive"])] += 1
    metric = {
        "functions": len(scores),
        "max": max(scores, default=0),
        "total": sum(scores),
        "worst": [{"name": key, **entry} for key, entry in worst],
        "bands": list(COMPLEXITY_BANDS),
        "crates": dict(sorted(crates.items())),
    }
    for limit in COMPLEXITY_LIMITS:
        metric[f"over_{limit}"] = sum(score > limit for score in scores)
    return metric


def build(args):
    previous = read_json(args.previous) if args.previous and Path(args.previous).is_file() else None
    measured = {}
    measured.update(coverage_metrics(args.core_coverage, args.windows_coverage,
                                     getattr(args, "windows_unit_coverage", None)))
    checks = check_results(getattr(args, "checks", None))
    for job, scopes in (("coverage", ("core",)), ("host-coverage", ("host", "workspace"))):
        for scope in scopes:
            if checks.get(job) == "success" and f"coverage.{scope}" not in measured:
                raise ValueError(f"{job} succeeded but the current {scope} coverage report is missing or invalid")
    measured.update(mutation_metrics(args.mutations))
    measured.update(dependency_metric(getattr(args, "dependency_log", None)))
    measured.update(timings_metric(getattr(args, "timings_log", None)))
    for job, key, metric in (("kani", "kani", kani_metric), ("miri", "miri", miri_metric)):
        if job not in checks or checks[job] == "success":
            measured.update(metric(getattr(args, f"{key}_log", None)))
        if checks.get(job) == "success" and key not in measured:
            raise ValueError(f"{job} succeeded but its log has no result")
    if getattr(args, "source_root", None):
        measured.update(proptest_metric(args.source_root))
    functions = read_json(args.complexity)
    measured["complexity"] = complexity_metric(functions)
    changed = getattr(args, "changed_coverage", None)
    delta = read_json(changed) if changed and changed.is_file() else None
    if checks.get("changed-coverage") == "success" and not delta:
        raise ValueError("changed-coverage succeeded but its report is missing")
    if delta and delta["head"] != args.sha:
        raise ValueError("Changed coverage must refer to the measured commit")
    history = getattr(args, "history", None)

    metrics = {}
    for key, value in measured.items():
        metrics[key] = {**value, "sha": args.sha, "measured": True}
    if previous and previous.get("schema") == SCHEMA:
        for key, value in previous.get("metrics", {}).items():
            if key not in metrics:
                metrics[key] = {**value, "measured": False}

    return {
        "schema": SCHEMA,
        "sha": args.sha,
        "ref": args.ref,
        "event": args.event,
        "run_url": args.run_url,
        "created_at": dt.datetime.now(dt.timezone.utc).replace(microsecond=0).isoformat(),
        "previous_sha": previous.get("sha") if previous else None,
        "metrics": dict(sorted(metrics.items())),
        "complexity_functions": {key: entry["cognitive"] for key, entry in sorted(functions.items())},
        # Job results belong to this run only, so they are never carried over.
        "checks": checks,
        "changed_coverage": delta,
        "history": read_json(history) if history else {},
    }


# ---------------------------------------------------------------------------
# Comparison


def percent(covered, total):
    return 100.0 * covered / total if total else 0.0


def short(sha):
    return sha[:7] if sha else "?"


def mutation_totals(summary):
    totals = {"caught": 0, "missed": 0, "unviable": 0, "timeout": 0, "total_mutants": 0}
    found = False
    for key, value in summary.get("metrics", {}).items():
        if key.startswith("mutation."):
            found = True
            for field in totals:
                totals[field] += value.get(field, 0)
    return totals if found else None


def metric_rows(head, base):
    """Rows of (label, base text, head text, delta text, worse, carried)."""
    rows = []
    hm, bm = head.get("metrics", {}), (base or {}).get("metrics", {})
    for scope, label in COVERAGE_LABELS.items():
        key = f"coverage.{scope}"
        h, b = hm.get(key), bm.get(key)
        if not h and not b:
            continue
        hp = percent(h["lines_covered"], h["lines_total"]) if h else None
        bp = percent(b["lines_covered"], b["lines_total"]) if b else None
        delta = worse = None
        if hp is not None and bp is not None:
            delta = f"{hp - bp:+.2f}pt"
            worse = hp < bp - 0.005
        rows.append((label, f"{bp:.2f}%" if bp is not None else "—", f"{hp:.2f}%" if hp is not None else "—",
                     delta, worse, bool(h) and not h.get("measured")))

    h, b = hm.get("complexity"), bm.get("complexity")
    for limit in COMPLEXITY_LIMITS:
        field = f"over_{limit}"
        hv = h.get(field) if h else None
        bv = b.get(field) if b else None
        delta = worse = None
        if hv is not None and bv is not None:
            delta = f"{hv - bv:+d}"
            worse = hv > bv
        rows.append((f"認知的複雑度 {limit} 超の関数", "—" if bv is None else str(bv),
                     "—" if hv is None else str(hv), delta, worse, False))
    if h:
        bv = b.get("max") if b else None
        rows.append(("認知的複雑度の最大", "—" if bv is None else str(bv), str(h["max"]),
                     None if bv is None else f"{h['max'] - bv:+d}", None if bv is None else h["max"] > bv, False))

    ht, bt = mutation_totals(head), mutation_totals(base or {})
    if ht or bt:
        def text(t):
            return "—" if not t else f"{t['caught']} 捕捉 / {t['missed']} 生存"
        delta = worse = None
        if ht and bt:
            delta = f"生存 {ht['missed'] - bt['missed']:+d}"
            worse = ht["missed"] > bt["missed"]
        carried = any(not v.get("measured") for k, v in hm.items() if k.startswith("mutation."))
        rows.append(("変異テスト (cargo-mutants)", text(bt), text(ht), delta, worse, carried))

    for key, label, good, bad, unit in (("kani", "Kani の証明", "verified", "failed", "ハーネス"),
                                        ("miri", "Miri のテスト", "passed", "failed", "件")):
        h, b = hm.get(key), bm.get(key)
        if not h and not b:
            continue
        def text(m, g=good, f=bad):
            return "—" if not m else f"{m[g]} 成功 / {m[f]} 失敗"
        delta = worse = None
        if h and b:
            delta = f"{h[good] - b[good]:+d} {unit}"
            worse = h[bad] > b[bad] or h[good] < b[good]
        rows.append((label, text(b), text(h), delta, worse, bool(h) and not h.get("measured")))
    h, b = hm.get("proptest"), bm.get("proptest")
    if h:
        bv = b.get("properties") if b else None
        rows.append(("proptest の性質", "—" if bv is None else str(bv), str(h["properties"]),
                     None if bv is None else f"{h['properties'] - bv:+d}",
                     None if bv is None else h["properties"] < bv, False))
    return rows


def complexity_changes(head_functions, base_functions):
    rose, crossed, new_over = [], [], []
    moves = moved_functions(head_functions, base_functions)
    fell = 0
    limit = COMPLEXITY_LIMITS[0]
    for key, score in head_functions.items():
        before = base_functions.get(moves.get(key, key))
        if before is None:
            if score > limit:
                new_over.append((key, score))
            continue
        if score < before:
            fell += 1
        elif score > before:
            rose.append((key, before, score))
            if before <= limit < score:
                crossed.append((key, before, score))
    rose.sort(key=lambda item: (-(item[2] - item[1]), item[0]))
    new_over.sort(key=lambda item: (-item[1], item[0]))
    return rose, crossed, new_over, fell


def function_name(key):
    file, _, name = key.partition(".rs::")
    return f"`{name}` ({file.rsplit('/', 1)[-1]}.rs)"


def report(head, base, head_functions, base_functions, title, base_label, complexity_base_sha=None):
    lines = [COMMENT_MARKER, f"## {title}", ""]
    if base:
        lines.append(f"{base_label} (`{short(base.get('sha'))}`) と比べた結果です。"
                     f"この実行は `{short(head['sha'])}` を計測しました。")
        if complexity_base_sha and complexity_base_sha != base.get("sha"):
            lines.append(f"複雑度は比べる側の `{short(complexity_base_sha)}` もこの実行で計測しています。")
    else:
        lines.append(f"比べる {base_label} の記録が見つからなかったので、`{short(head['sha'])}` の値だけを載せています。")
    lines += ["", f"| 指標 | {base_label} | この変更 | 差 |", "| --- | ---: | ---: | --- |"]
    carried_any = False
    for label, base_text, head_text, delta, worse, carried in metric_rows(head, base):
        mark = "" if worse is None else (" ⚠️ 悪化" if worse else "")
        if carried:
            carried_any = True
            head_text += " ※"
        lines.append(f"| {label} | {base_text} | {head_text} | {delta or '—'}{mark} |")
    if carried_any:
        lines += ["", "※ この変更では計測が走らなかった指標です。前回の記録の値をそのまま載せています。"]

    if delta := head.get("changed_coverage"):
        lines += ["", f"### 変更行のカバレッジ（Windows、基準 `{short(delta['base'])}`）", ""]
        if delta["total"]:
            lines.append(f"計測できた実行可能行のうち **{display(delta)}** を通過しました。")
        else:
            lines.append({"no_changes": "対象の Rust ソースに追加・変更行はありません。",
                          "no_executable_lines": "変更行に計測対象の実行可能行はありません。"
                          }.get(delta["status"], "変更行のカバレッジは取得できませんでした。"))
        if moves := delta.get("moves"):
            count = sum(row["lines"] for row in moves.values())
            lines.append(f"別ファイルへ移った {len(moves)} 関数のうち、内容が変わらないソース {count} 行を除外しました。")
        if gate := delta.get("gate"):
            for crate, row in gate["crates"].items():
                policy = f"下限 {row['minimum']}%" if row["required"] else f"{MIN_LINES}行未満は報告のみ"
                lines.append(f"- `{crate}` {row['covered']}/{row['total']}行（{policy}）")
            lines.extend(f"- **不合格** {reason}" for reason in gate["failures"])
        missing = [row for row in delta["files"] if row["missed"] or row["status"] == "unmeasured"]
        for row in missing[:CHANGED_LIMIT]:
            numbers = ", ".join(row["missed"][:10]) or "未計測"
            if len(row["missed"]) > 10:
                numbers += " …"
            path = row["path"].replace("`", "&#96;")
            lines.append(f"- `{path}` の未通過行　{numbers}")
        if len(missing) > CHANGED_LIMIT:
            lines.append(f"- ほか {len(missing) - CHANGED_LIMIT} ファイル。全件は変更行カバレッジの成果物にあります。")

    if base_functions is not None:
        rose, crossed, new_over, fell = complexity_changes(head_functions, base_functions)
        limit = COMPLEXITY_LIMITS[0]
        lines += ["", "### 複雑度の変化", ""]
        if not rose and not new_over:
            lines.append(f"認知的複雑度が上がった関数はありません。下がった関数は {fell} 個です。")
        else:
            lines.append(f"上がった関数は {len(rose)} 個、下がった関数は {fell} 個です。"
                         f"新しく {limit} を超えたのは {len(crossed) + len(new_over)} 個です。")
            entries = [(key, str(before), str(after), after - before) for key, before, after in rose]
            entries += [(key, "新規", str(score), None) for key, score in new_over]
            lines += ["", "| 関数 | 前 | 後 |", "| --- | ---: | ---: |"]
            for key, before, after, _ in entries[:CHANGED_LIMIT]:
                flag = " ⚠️" if int(after) > limit and (before == "新規" or int(before) <= limit) else ""
                lines.append(f"| {function_name(key)} | {before} | {after}{flag} |")
            if len(entries) > CHANGED_LIMIT:
                lines.append(f"| ほか {len(entries) - CHANGED_LIMIT} 個 | | |")
        lines.append("")
        lines.append(f"⚠️ は新しく {limit} を超えた関数です。PR とマージキューでは、"
                     f"新規または増加した値が {COMPLEXITY_LIMITS[-1]} を超えると検査が失敗します。")

    if head.get("run_url"):
        lines += ["", f"[計測した実行]({head['run_url']})"]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# Artifact lookup


def gh(*args, binary=False):
    output = subprocess.run(["gh", "api", *args], check=True, stdout=subprocess.PIPE, timeout=60).stdout
    return output if binary else json.loads(output)


def merged_pr_branch(repo, sha):
    try:
        pulls = gh(f"repos/{repo}/commits/{sha}/pulls")
    except (subprocess.SubprocessError, ValueError):
        return None
    for pr in pulls:
        if pr.get("merged_at") and pr.get("merge_commit_sha") == sha and pr["head"]["repo"]["full_name"] == repo:
            return pr["head"]["ref"]
    return None


def fetch(args):
    wanted = []
    if args.merged_from:
        branch = merged_pr_branch(args.repo, args.merged_from)
        if branch:
            wanted.append(branch)
    wanted.append(args.branch)
    candidates = []
    for page in range(1, 4):
        listing = gh(f"repos/{args.repo}/actions/artifacts?name={ARTIFACT}&per_page=100&page={page}")
        candidates += listing.get("artifacts", [])
        if len(listing.get("artifacts", [])) < 100:
            break
    # Scheduled and manual runs report the default branch as head_branch whatever they
    # measured, so the summary's own `ref` decides which stream it belongs to.
    run_branches = set(wanted) | {args.default_branch}
    downloads = 0
    for branch in wanted:
        for artifact in candidates:
            run = artifact.get("workflow_run") or {}
            if artifact.get("expired") or run.get("head_branch") not in run_branches:
                continue
            if args.exclude_run and str(run.get("id")) == str(args.exclude_run):
                continue
            if downloads >= 12:
                break
            downloads += 1
            data = gh(f"repos/{args.repo}/actions/artifacts/{artifact['id']}/zip", binary=True)
            with zipfile.ZipFile(io.BytesIO(data)) as archive:
                summary = json.loads(archive.read("summary.json"))
            if summary.get("schema") != SCHEMA or summary.get("ref") != branch:
                continue
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(json.dumps(summary, ensure_ascii=False) + "\n", encoding="utf-8")
            print(f"Using {ARTIFACT} {artifact['id']} for {branch} at {short(summary.get('sha'))}")
            return 0
    print(f"No {ARTIFACT} artifact found for {', '.join(wanted)}")
    return 0


# ---------------------------------------------------------------------------


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)

    fetch_parser = commands.add_parser("fetch")
    fetch_parser.add_argument("--repo", required=True)
    fetch_parser.add_argument("--branch", required=True)
    fetch_parser.add_argument("--merged-from", help="Prefer the PR branch that this merge commit came from")
    fetch_parser.add_argument("--exclude-run")
    fetch_parser.add_argument("--default-branch", default="main")
    fetch_parser.add_argument("--output", type=Path, required=True)

    build_parser = commands.add_parser("build")
    build_parser.add_argument("--sha", required=True)
    build_parser.add_argument("--ref", default="")
    build_parser.add_argument("--event", default="")
    build_parser.add_argument("--run-url", default="")
    build_parser.add_argument("--complexity", type=Path, required=True)
    build_parser.add_argument("--core-coverage", type=Path)
    build_parser.add_argument("--windows-coverage", type=Path)
    build_parser.add_argument("--changed-coverage", type=Path)
    build_parser.add_argument("--history", type=Path)
    build_parser.add_argument("--mutations", type=Path)
    build_parser.add_argument("--windows-unit-coverage", type=Path,
                              help="Windows workspace tests before the session E2E run")
    build_parser.add_argument("--dependency-log", type=Path, help="cargo-deny log, or the artifact directory")
    build_parser.add_argument("--timings-log", type=Path, help="Timings log, or the artifact directory")
    build_parser.add_argument("--kani-log", type=Path, help="Directory of the Kani step logs")
    build_parser.add_argument("--miri-log", type=Path, help="Directory of the Miri step logs")
    build_parser.add_argument("--source-root", type=Path, help="Checkout to count proptest properties in")
    build_parser.add_argument("--checks", help="JSON of the summary job's needs context")
    build_parser.add_argument("--previous", type=Path)
    build_parser.add_argument("--output", type=Path, required=True)

    report_parser = commands.add_parser("report")
    report_parser.add_argument("summary", type=Path)
    report_parser.add_argument("--base", type=Path, help="Summary to compare against")
    report_parser.add_argument("--base-complexity", type=Path, help="Per-function complexity of the base commit")
    report_parser.add_argument("--base-sha", help="Commit of --base-complexity, used when no base summary exists")
    report_parser.add_argument("--base-label", default="前回")
    report_parser.add_argument("--title", default="品質サマリー")
    report_parser.add_argument("--output", type=Path, required=True)

    args = parser.parse_args()
    if args.command == "fetch":
        try:
            return fetch(args)
        except (subprocess.SubprocessError, OSError, ValueError, KeyError, zipfile.BadZipFile) as error:
            print(f"::warning::Previous quality summary unavailable: {error}")
            return 0
    if args.command == "build":
        summary = build(args)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(summary, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
        return 0

    head = read_json(args.summary)
    base = read_json(args.base) if args.base and args.base.is_file() else None
    if base and base.get("schema") != SCHEMA:
        base = None
    head_functions = head.get("complexity_functions", {})
    if args.base_complexity and args.base_complexity.is_file():
        measured = read_json(args.base_complexity)
        base_functions = {key: entry["cognitive"] for key, entry in measured.items()}
        # The base commit was measured in this run, so its complexity is exact.
        base = dict(base or {"schema": SCHEMA, "sha": args.base_sha})
        base["metrics"] = {**base.get("metrics", {}), "complexity": complexity_metric(measured)}
    elif base and base.get("complexity_functions") is not None:
        base_functions = base["complexity_functions"]
    else:
        base_functions = None
    complexity_base_sha = args.base_sha if args.base_complexity and args.base_complexity.is_file() else None
    text = report(head, base, head_functions, base_functions, args.title, args.base_label, complexity_base_sha)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(text, encoding="utf-8")
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
