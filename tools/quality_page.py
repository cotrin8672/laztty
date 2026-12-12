#!/usr/bin/env python3
"""Render the quality summary page that GitHub Pages serves under /quality/.

The page shows one summary as statistics: key figures with a status, coverage per
crate and the least covered files, the complexity distribution and the most complex
functions, mutation results and the CI checks. It keeps no history. When no summary
is available, the live page is published again as it is.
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


ROOT = Path(__file__).resolve().parents[1]
COVERAGE_GOAL = 80.0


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


def embed(value):
    # Function names contain `<`, so keep `</script>` out of the inline JSON.
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).replace("<", "\\u003c")


def page_summary(summary):
    return {key: value for key, value in summary.items() if key != "complexity_functions"}


def render(summary, repo, preview):
    template = (Path(__file__).resolve().parent / "quality_page.html").read_text(encoding="utf-8")
    data = {"summary": page_summary(summary), "goal": COVERAGE_GOAL, "repo": repo, "preview": preview,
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
