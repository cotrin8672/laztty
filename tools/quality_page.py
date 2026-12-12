#!/usr/bin/env python3
"""Render the quality summary page that GitHub Pages serves under /quality/.

The page shows the state of one summary in detail: coverage per crate and the least
covered files, complexity per crate and the most complex functions, mutation results
with the mutants that survived, and a short plain-language assessment. It keeps no
history. When no summary is available, the live page is published again as it is.
"""

import argparse
import json
from pathlib import Path
import sys
import tomllib
import urllib.error
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_line_coverage import FLOORS  # noqa: E402
from quality_summary import COMPLEXITY_LIMITS, mutation_totals, percent  # noqa: E402


ROOT = Path(__file__).resolve().parents[1]
COVERAGE_GOAL = 80.0
WEAK_CRATE = 50.0
WEAK_FILE_MIN_LINES = 50


def site_url():
    config = tomllib.loads((ROOT / "guide" / "zensical.toml").read_text(encoding="utf-8"))
    url = config["project"]["site_url"] if "project" in config else config["site_url"]
    return url.rstrip("/") + "/"


def keep_published(base_url, output):
    """Copy the live page as it is, for a publish that has no new summary."""
    output.mkdir(parents=True, exist_ok=True)
    for name in ("index.html", "latest.json"):
        try:
            with urllib.request.urlopen(base_url + name, timeout=30) as response:
                (output / name).write_bytes(response.read())
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
            print(f"{base_url + name} is not published yet")


def short_path(path):
    return path.removeprefix("crates/")


def assessment(summary):
    """A few plain sentences on where quality is weak, worst first within each topic."""
    metrics = summary.get("metrics", {})
    notes = []

    workspace = metrics.get("coverage.workspace")
    if workspace:
        overall = percent(workspace["lines_covered"], workspace["lines_total"])
        gap = "目標の 80% に届いていません" if overall < COVERAGE_GOAL else "目標の 80% を超えています"
        notes.append(f"ワークスペース全体の行カバレッジは {overall:.1f}% で、{gap}。")
        crates = workspace.get("crates", {})
        weak = sorted(((name, percent(c["lines_covered"], c["lines_total"]), c["lines_total"] - c["lines_covered"])
                       for name, c in crates.items() if c["lines_total"]), key=lambda item: -item[2])
        missing = sum(item[2] for item in weak)
        low = [item for item in weak if item[1] < WEAK_CRATE]
        if low:
            parts = "、".join(f"{name} ({pct:.1f}%)" for name, pct, _ in low)
            notes.append(f"行カバレッジが {WEAK_CRATE:.0f}% 未満のクレートは {parts} です。")
        if weak and missing:
            name, pct, lines = weak[0]
            notes.append(f"テストを通らない行の {100 * lines / missing:.0f}% ({lines} 行) が {name} にあり、"
                         "ここを増やすのが全体を上げる近道です。")
        unit = workspace.get("unit_only")
        if unit and unit["lines_total"]:
            gained = workspace["lines_covered"] - unit["lines_covered"]
            notes.append(f"Windows の単体テストだけだと {percent(unit['lines_covered'], unit['lines_total']):.1f}% で、"
                         f"セッションの E2E テストが {gained} 行を足しています。")
        files = sorted(((path, total - covered) for path, (covered, total) in workspace.get("files", {}).items()
                        if total >= WEAK_FILE_MIN_LINES and covered == 0), key=lambda item: -item[1])
        if files:
            names = "、".join(short_path(path) for path, _ in files[:3])
            notes.append(f"一度もテストを通らない {WEAK_FILE_MIN_LINES} 行以上のファイルが {len(files)} 個あります"
                         f" (多い順に {names} など)。")

    complexity = metrics.get("complexity")
    if complexity and complexity.get("functions"):
        over = complexity.get(f"over_{COMPLEXITY_LIMITS[0]}", 0)
        top = complexity["worst"][0] if complexity.get("worst") else None
        notes.append(f"テストを除く関数 {complexity['functions']} 個のうち、認知的複雑度が {COMPLEXITY_LIMITS[0]} を超えるのは"
                     f" {over} 個 ({100 * over / complexity['functions']:.1f}%) です。")
        crates = complexity.get("crates", {})
        if crates:
            name, crate = max(crates.items(), key=lambda item: (item[1]["bands"][-1], item[0]))
            if crate["bands"][-1]:
                notes.append(f"{COMPLEXITY_LIMITS[1]} を超える関数がいちばん多いのは {name} の {crate['bands'][-1]} 個です。")
        if top:
            file, _, name = top["name"].partition("::")
            notes.append(f"いちばん複雑なのは {short_path(file)} の {name} で、認知的複雑度は {top['cognitive']} です。")

    totals = mutation_totals(summary)
    if totals:
        tested = totals["caught"] + totals["missed"] + totals["timeout"]
        areas = sum(1 for key in metrics if key.startswith("mutation."))
        if totals["missed"] or totals["timeout"]:
            notes.append(f"変異テストでは {tested} 個の変更のうち {totals['missed'] + totals['timeout']} 個をテストが見逃しました。"
                         "下の表に場所を載せています。")
        else:
            notes.append(f"変異テストでは {tested} 個の変更をすべてテストが捕まえました。"
                         f"ただし対象は CI で選んだ {areas} 範囲だけで、コード全体ではありません。")

    dependencies = metrics.get("dependencies")
    if dependencies:
        failed = [name for name, verdict in dependencies["checks"].items() if verdict != "ok"]
        warnings = sum(dependencies.get("diagnostics", {}).get("warning", {}).values())
        if failed:
            notes.append(f"cargo-deny の {'、'.join(failed)} が失敗しています。")
        else:
            extra = f" (警告 {warnings} 件)" if warnings else ""
            notes.append(f"cargo-deny の脆弱性・ライセンス・取得元の検査は通っています{extra}。")

    failed_jobs = [name for name, result in summary.get("checks", {}).items() if result == "failure"]
    if failed_jobs:
        notes.append(f"この実行で失敗した品質ジョブがあります: {'、'.join(failed_jobs)}。")

    carried = sorted({value.get("sha") for value in metrics.values()
                      if not value.get("measured") and value.get("sha")})
    if carried:
        notes.append("一部の指標はこの実行では計測しておらず、前に計測したコミットの値です (下の「計測の出どころ」)。")
    return notes


def embed(value):
    # Function names contain `<`, so keep `</script>` out of the inline JSON.
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).replace("<", "\\u003c")


def page_summary(summary):
    return {key: value for key, value in summary.items() if key != "complexity_functions"}


def render(summary, repo, preview):
    template = (Path(__file__).resolve().parent / "quality_page.html").read_text(encoding="utf-8")
    data = {"summary": page_summary(summary), "assessment": assessment(summary), "repo": repo, "preview": preview,
            "floors": {scope: floor / 100 for scope, floor in FLOORS.items()}}
    return template.replace("/*QUALITY_DATA*/null", embed(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("summary", type=Path, help="Summary to publish; if missing, keep the live page")
    parser.add_argument("output", type=Path, help="Directory to write index.html and latest.json")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--preview", action="store_true", help="Mark the page as a preview")
    args = parser.parse_args()

    if not args.summary.is_file():
        print(f"::warning::No quality summary at {args.summary}; keeping the published page")
        keep_published(site_url() + "quality/", args.output)
        return
    summary = json.loads(args.summary.read_text(encoding="utf-8"))
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "index.html").write_text(render(summary, args.repo, args.preview), encoding="utf-8")
    (args.output / "latest.json").write_text(json.dumps(page_summary(summary), ensure_ascii=False, indent=1) + "\n",
                                             encoding="utf-8")
    print(f"Wrote {args.output / 'index.html'}")


if __name__ == "__main__":
    main()
