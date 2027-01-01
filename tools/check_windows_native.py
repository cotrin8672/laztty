"""Run the Windows-only readback, host and optional external ConPTY checks."""
import argparse
from contextlib import contextmanager, redirect_stdout
from hashlib import sha256
from io import BytesIO, StringIO
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
import traceback
from urllib.error import HTTPError, URLError
from urllib.request import urlopen
from zipfile import ZipFile

from build_windows import ROOT, stage_conpty
from check_resume_receiver_windows import TEST as RESUME_RECEIVER_TEST, conpty_directory
from e2e_retry import retry_timeout


GPU_TESTS = (
    "test_support::the_warp_device_uses_the_pinned_warp",
    "pane_cards::tests::single_card_corners_alpha_and_explicit_cells",
    "pane_cards::tests::layered_split_cards_keep_tight_two_dip_gutters_and_dual_outlines",
    "pane_cards::tests::material::acrylic_layers_transmit_patterned_backplates_below_chrome",
    "images::tests::kitty_layers_and_clipped_source_pixels",
    "images::tests::kitty_filter_preserves_native_pixels_and_tile_edges",
    "images::tests::kitty_texture_cache_reuses_generations_within_limits",
)
NATIVE_GRIP_TEST = "host::dropped_files::tests::native_ole_routes_drops_to_the_release_pane"
HOST_TESTS = (
    RESUME_RECEIVER_TEST,
    "host::clipboard_test::private_station_unicode_copy_and_repeated_paste",
    NATIVE_GRIP_TEST,
)
EXTERNAL_TESTS = (
    "neovim_receives_alt_letter_and_control_space",
    "neovim_multiline_paste_preserves_crlf_content_and_indent",
    "edit_in_neovim",
    "interrupt_preserves_configured_nushell_through_path_launchers",
    "nushell_multiline_paste_keeps_the_prompt_and_waits_for_enter",
    "nushell_typed_and_pasted_symbols",
    "bat_color_policy_in_child_pty",
)

# GitHub release assets and their SHA-256 digests, extracted only for this run.
APPLICATIONS = {
    "nvim": ("neovim/neovim/releases/download/v0.11.5/nvim-win64.zip",
             "718e731326e7759cf17bbbb33f38975707a2ac85642614686b818ef5fde38f48"),
    "nu": ("nushell/nushell/releases/download/0.110.0/nu-0.110.0-x86_64-pc-windows-msvc.zip",
           "70ad9dbc5e6f82fc5bb1fafe6bc39ddd4e50c8fa1eb5450d5c4a1dc5456161be"),
    "bat": ("sharkdp/bat/releases/download/v0.26.1/bat-v0.26.1-x86_64-pc-windows-msvc.zip",
            "0f729b4b6f5f28d395c641eacc2e9ff68d0096b85aa0eec344aa62425144b69b"),
}
# Microsoft's redistributable WARP. The WARP in Windows Server 2025 (10.0.26100.33648) reads
# past a table while compiling the Kitty image pixel shader, which crashed the image tests now
# and then, and every time under full page heap. The GPU tests load this one instead.
WARP = ("https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.warp/1.0.23/"
        "microsoft.direct3d.warp.1.0.23.nupkg",
        "700769c2beeea43561f0a0e4337532fbd712be37db8a005ab72f17823f34f3f5")
WARP_DLL = "build/native/bin/x64/d3d10warp.dll"
IMAGE_OPTIONS = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options"


def download_asset(asset, attempts=4):
    return download(f"https://github.com/{asset}", attempts)


def download(url, attempts=4):
    for attempt in range(1, attempts + 1):
        try:
            with urlopen(url, timeout=60) as response:
                return response.read()
        except (HTTPError, URLError, TimeoutError) as error:
            transient = not isinstance(error, HTTPError) or error.code in (408, 429) or 500 <= error.code < 600
            if not transient or attempt == attempts:
                raise
            delay = 5 * attempt
            print(f"Download of {url} failed ({error}); retrying in {delay}s", flush=True)
            time.sleep(delay)


def stage_warp(directory):
    """Extract the pinned WARP outside the test binary's directory, as Microsoft asks."""
    url, digest = WARP
    print(f"Installing {url}", flush=True)
    data = download(url)
    if sha256(data).hexdigest() != digest:
        raise RuntimeError(f"SHA-256 mismatch for {url}")
    target = directory / "warp" / "d3d10warp.dll"
    target.parent.mkdir()
    with ZipFile(BytesIO(data)) as archive:
        target.write_bytes(archive.read(WARP_DLL))
    return target.resolve(strict=True)


@contextmanager
def full_page_heap(binary):
    """Put each heap block of `binary` against an unmapped page, so a read past it crashes at once."""
    import winreg

    key = f"{IMAGE_OPTIONS}\\{Path(binary).name}"
    with winreg.CreateKeyEx(winreg.HKEY_LOCAL_MACHINE, key, 0, winreg.KEY_SET_VALUE) as options:
        # What `gflags /p /enable <binary> /full` writes.
        winreg.SetValueEx(options, "GlobalFlag", 0, winreg.REG_DWORD, 0x02000000)
        winreg.SetValueEx(options, "PageHeapFlags", 0, winreg.REG_DWORD, 0x3)
    try:
        yield
    finally:
        winreg.DeleteKey(winreg.HKEY_LOCAL_MACHINE, key)


def external_environment(directory, names=APPLICATIONS):
    env = os.environ.copy()
    for name in names:
        asset, digest = APPLICATIONS[name]
        print(f"Installing {asset}", flush=True)
        data = download_asset(asset)
        if sha256(data).hexdigest() != digest:
            raise RuntimeError(f"SHA-256 mismatch for {asset}")
        with ZipFile(BytesIO(data)) as archive:
            archive.extractall(directory / name)
        executable, = (directory / name).rglob(f"{name}.exe")
        env["PATH"] = str(executable.parent) + os.pathsep + env["PATH"]
    env.pop("LAZTTY_TEST_NU_PATH", None)
    env.pop("LAZTTY_TEST_BAT_COLOR_SCENARIO", None)
    return env


def test_binaries(*args):
    # Match the CI workspace and feature selections exactly. Asking Cargo for a single
    # package here can change feature unification and rebuild the entire graphics stack.
    output = subprocess.check_output([
        "cargo", "test", "--locked", "--no-run", "--message-format=json-render-diagnostics", *args,
    ], cwd=ROOT, encoding="utf-8")
    return [item for item in map(json.loads, output.splitlines())
            if item.get("executable") and item["profile"]["test"]]


def select_binary(binaries, kind, name):
    matches = [Path(item["executable"]) for item in binaries
               if item["target"]["name"] == name and kind in item["target"]["kind"]]
    if len(matches) != 1:
        raise RuntimeError(f"Expected one {kind} test executable for {name}, got {matches}")
    return matches[0]


def run_tests(binary, names, env=None, timeout=180):
    result = subprocess.run([
        binary, "--ignored", "--exact", "--test-threads=1", "--color=never", *names,
    ], cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        encoding="utf-8", timeout=timeout)
    print(result.stdout, flush=True)
    result.check_returncode()
    lines = set(result.stdout.splitlines())
    missing = [name for name in names if f"test {name} ... ok" not in lines]
    if not names or missing:
        raise RuntimeError(f"{Path(binary).name} did not run all required tests: {missing}")


def host_environment(directory):
    # The hosted runner's TEMP may contain RUNNER~1. Explorer expands that alias
    # in CF_HDROP, but the fixture compares the exact URI of its original file.
    long_path = str(directory.resolve(strict=True))
    return dict(os.environ, TMP=long_path, TEMP=long_path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--external", action="store_true", help="also test pinned Neovim, Nushell and bat")
    parser.add_argument("--coverage-grips", type=Path, metavar="STAGE",
                        help="exercise real borrowed-model hit tests with the instrumented workspace host")
    args = parser.parse_args()
    if args.coverage_grips:
        # Reuse the staged runtime and already instrumented binary. This fixture checks
        # actual native dispatch, not a duplicate of the geometry calculation.
        host = select_binary(test_binaries("--workspace"), "lib", "laztty")
        with conpty_directory("laztty-grip-coverage-") as directory:
            for name in ("conpty.dll", "OpenConsole.exe"):
                shutil.copy2(args.coverage_grips / name, directory)
            run_tests(shutil.copy2(host, directory), (NATIVE_GRIP_TEST,), host_environment(directory))
        return
    gpu = test_binaries("-p", "laztty-render", "-p", "laztty", "--lib", "--features", "laztty-render/gpu-audit")
    workspace = test_binaries("--workspace")
    failures = []
    diagnostics = ROOT / "target" / "native-e2e"

    def verify(binary, names, env=None, label="tests", timeout=180):
        def attempt(directory):
            captured = StringIO()
            try:
                with redirect_stdout(captured):
                    run_tests(binary, names, env, timeout)
            except subprocess.TimeoutExpired as error:
                partial = getattr(error, "stdout", None) or getattr(error, "output", None) or ""
                if isinstance(partial, bytes):
                    partial = partial.decode("utf-8", errors="replace")
                if partial not in captured.getvalue():
                    captured.write(partial)
                raise
            finally:
                text = captured.getvalue()
                (directory / "stdout.txt").write_text(text, encoding="utf-8")
                if text:
                    print(text, end="" if text.endswith("\n") else "\n", flush=True)

        try:
            retry_timeout(diagnostics / label, attempt, retry_on=())
        except (subprocess.SubprocessError, RuntimeError):
            # Run independent groups even if one environment or assertion fails.
            failures.append(traceback.format_exc())
    # Keep the bundled runtime out of Cargo's deps directory and unrelated workspace tests.
    with conpty_directory("laztty-native-") as directory:
        stage_conpty(directory, "x64")
        host = select_binary(workspace, "lib", "laztty")
        verify(shutil.copy2(host, directory), HOST_TESTS, host_environment(directory), "host")
        renderer = select_binary(gpu, "lib", "laztty_render")
        warp = dict(os.environ, LAZTTY_TEST_WARP=str(stage_warp(directory)))
        with full_page_heap(renderer):
            # Page heap makes the readback tests about 15 times slower (117 s in a trial).
            verify(renderer, GPU_TESTS, warp, label="gpu", timeout=480)
        if args.external:
            conpty = select_binary(workspace, "test", "conpty")
            verify(shutil.copy2(conpty, directory), EXTERNAL_TESTS,
                   external_environment(directory), "external")
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    main()
