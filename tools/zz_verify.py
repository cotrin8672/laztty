"""Temporary: run the GPU group of check_windows_native.py with and without the pinned WARP."""
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from check_windows_native import GPU_TESTS, full_page_heap, select_binary, stage_warp, test_binaries

gpu = test_binaries("-p", "laztty-render", "-p", "laztty", "--lib", "--features", "laztty-render/gpu-audit")
renderer = select_binary(gpu, "lib", "laztty_render")


def run(label, env):
    start = time.monotonic()
    result = subprocess.run([renderer, "--ignored", "--exact", "--test-threads=1", "--color=never", *GPU_TESTS],
                            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8",
                            errors="replace", timeout=600)
    lines = [line for line in result.stdout.splitlines() if line.startswith("test ") or "panicked" in line]
    print(f"== {label}: exit {result.returncode & 0xffffffff:#010x} in {time.monotonic() - start:.0f}s", flush=True)
    print("\n".join(lines[-12:]), flush=True)


with tempfile.TemporaryDirectory() as directory:
    warp = stage_warp(Path(directory))
    with full_page_heap(renderer):
        for i in range(3):
            run(f"pinned WARP {i}", dict(os.environ, LAZTTY_TEST_WARP=str(warp)))
        base = dict(os.environ)
        base.pop("LAZTTY_TEST_WARP", None)
        run("system WARP", base)
    run("pinned WARP without page heap", dict(os.environ, LAZTTY_TEST_WARP=str(warp)))
