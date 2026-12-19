"""Retry a Windows probe once after a readiness timeout, keeping diagnostics."""

import os
from pathlib import Path
import shutil
import tempfile
import traceback
from typing import Callable, TypeVar

from win32_harness import ProbeTimeout

T = TypeVar("T")


def _publish(source, output):
    for path in source.rglob("*"):
        if path.is_file():
            destination = output / path.relative_to(source)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, destination)


def retry_timeout(
    output: Path,
    run: Callable[[Path], T],
    *,
    retry_on=(ProbeTimeout,),
) -> T:
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    attempt = 1
    while True:
        directory = Path(tempfile.mkdtemp(prefix=f"attempt-{attempt}-", dir=output))
        try:
            result = run(directory)
        except Exception as error:
            (directory / "traceback.txt").write_text(traceback.format_exc(), encoding="utf-8")
            if attempt > 1 or not isinstance(error, retry_on):
                raise
            attempt += 1
            continue
        _publish(directory, output)
        if attempt > 1:
            message = "FLAKY (passed on retry)"
            print(message, flush=True)
            summary = os.environ.get("GITHUB_STEP_SUMMARY")
            if summary:
                try:
                    with open(summary, "a", encoding="utf-8") as stream:
                        stream.write(message + "\n")
                except OSError:
                    pass
        return result
