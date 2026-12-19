"""Summarize a single shared WebView probe without changing its failure."""

import re

MILESTONES = (
    "cli_registered",
    "cli_apc_written",
    "terminal_mounted",
    "server_mount_accepted",
    "gui_controller_requested",
    "gui_ready_sent",
    "server_ready_received",
    "server_composited",
    "cli_compositing_received",
)
_LINE = re.compile(
    r'^(\S+)\s+DEBUG\s+laztty::webview_bootstrap: WebView startup '
    r'stage="([a-z_]+)" instance=([a-f0-9]{32})(?:\s|$)'
)


def summarize(path):
    instances = {}
    try:
        with path.open(encoding="utf-8", errors="replace") as stream:
            for line in stream:
                match = _LINE.match(line)
                if match:
                    time, stage, instance = match.groups()
                    if stage in MILESTONES:
                        instances.setdefault(instance, {}).setdefault(stage, time)
    except OSError as error:
        return {"instance": None, "stages": {}, "first_missing": MILESTONES[0],
                "trace_error": str(error)}
    # Events are written by different threads/processes. A downstream trace
    # may appear before the producer has logged its successful send.
    instance = next((i for i, s in instances.items() if MILESTONES[0] in s), next(iter(instances), None))
    stages = instances.get(instance, {})
    return {
        "instance": instance,
        "stages": {step: stages[step] for step in MILESTONES if step in stages},
        "first_missing": next((step for step in MILESTONES if step not in stages), None),
    }


def verify_bootstrap(run, path, record):
    try:
        run()
    finally:
        progress = summarize(path)
        record("WebView startup trace", **progress)
    # On a good run, make sure the logs we depend on for failures exist.
    if progress["first_missing"] is not None:
        raise RuntimeError(f"Missing WebView startup trace: {progress['first_missing']}")
