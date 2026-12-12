#!/usr/bin/env python3
"""Render the quality summary page that GitHub Pages serves under /quality/.

The page keeps its own history: each build reads history.json from the published
site, adds the new summary and publishes the result. No branch is written to.
"""

import argparse
import json
from pathlib import Path
import sys
import tomllib
import urllib.error
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quality_summary import COMPLEXITY_LIMITS, COVERAGE_LABELS, mutation_totals, percent  # noqa: E402


HISTORY_LIMIT = 400
ROOT = Path(__file__).resolve().parents[1]


def history_point(summary):
    metrics = summary.get("metrics", {})
    point = {"sha": summary["sha"], "date": summary.get("created_at"), "coverage": {}, "complexity": {}}
    for scope in COVERAGE_LABELS:
        value = metrics.get(f"coverage.{scope}")
        if value:
            point["coverage"][scope] = round(percent(value["lines_covered"], value["lines_total"]), 2)
    complexity = metrics.get("complexity")
    if complexity:
        point["complexity"] = {key: complexity[key] for key in
                               ("functions", "max", *[f"over_{limit}" for limit in COMPLEXITY_LIMITS])}
    totals = mutation_totals(summary)
    if totals:
        point["mutation"] = {"caught": totals["caught"], "missed": totals["missed"]}
    return point


def site_url():
    config = tomllib.loads((ROOT / "guide" / "zensical.toml").read_text(encoding="utf-8"))
    url = config["project"]["site_url"] if "project" in config else config["site_url"]
    return url.rstrip("/") + "/"


def published_history(url):
    """The history list on the live site; empty before the first publish."""
    try:
        with urllib.request.urlopen(url, timeout=30) as response:
            data = json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as error:
        if error.code == 404:
            print(f"No published history at {url}; starting a new one")
            return []
        raise
    if not isinstance(data, list):
        raise ValueError(f"{url} is not a history list")
    return data


def keep_published(base_url, output):
    """Copy the live page as it is, so a publish without a new summary keeps the history."""
    output.mkdir(parents=True, exist_ok=True)
    for name in ("index.html", "history.json", "latest.json"):
        try:
            with urllib.request.urlopen(base_url + name, timeout=30) as response:
                (output / name).write_bytes(response.read())
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
            print(f"{base_url + name} is not published yet")


def merge_history(history, summary):
    point = history_point(summary)
    entries = [entry for entry in history if entry.get("sha") != point["sha"]]
    entries.append(point)
    return entries[-HISTORY_LIMIT:]


def embed(value):
    # Function names contain `<`, so keep `</script>` out of the inline JSON.
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).replace("<", "\\u003c")


def render(summary, history, repo, preview):
    template = (Path(__file__).resolve().parent / "quality_page.html").read_text(encoding="utf-8")
    page_summary = {key: value for key, value in summary.items() if key != "complexity_functions"}
    data = {"summary": page_summary, "history": history, "repo": repo, "preview": preview}
    return template.replace("/*QUALITY_DATA*/null", embed(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("summary", type=Path, help="Summary to publish; if missing, keep the live page")
    parser.add_argument("output", type=Path, help="Directory to write index.html, history.json and latest.json")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--history", type=Path, help="Read history from a file instead of the live site")
    parser.add_argument("--preview", action="store_true",
                        help="Mark the page as a preview; an unreachable live history then starts empty")
    args = parser.parse_args()

    base_url = site_url() + "quality/"
    if not args.summary.is_file():
        print(f"::warning::No quality summary at {args.summary}; keeping the published page")
        keep_published(base_url, args.output)
        return
    summary = json.loads(args.summary.read_text(encoding="utf-8"))
    if args.history:
        history = json.loads(args.history.read_text(encoding="utf-8")) if args.history.is_file() else []
    else:
        try:
            history = published_history(base_url + "history.json")
        except (OSError, ValueError) as error:
            if not args.preview:
                raise
            print(f"::warning::Published history unavailable for the preview: {error}")
            history = []
    history = merge_history(history, summary)

    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "index.html").write_text(render(summary, history, args.repo, args.preview), encoding="utf-8")
    (args.output / "history.json").write_text(json.dumps(history, separators=(",", ":")) + "\n", encoding="utf-8")
    latest = {key: value for key, value in summary.items() if key != "complexity_functions"}
    (args.output / "latest.json").write_text(json.dumps(latest, ensure_ascii=False, indent=1) + "\n",
                                             encoding="utf-8")
    print(f"Wrote {args.output / 'index.html'} with {len(history)} history entries")


if __name__ == "__main__":
    main()
