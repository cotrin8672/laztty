# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Compare command-line edits and the keys Neovim receives from each Windows terminal."""

import argparse
import ctypes
import json
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from bench_windows import ROOT, activate, executable, find_window, wait_until
from check_daily_windows import chord
from check_windows import wait_file

CTRL, ALT = 0x11, 0x12
LEFT, RIGHT, BACK, DELETE = 0x25, 0x27, 8, 0x2E
CHORDS = {
    "Ctrl+Left": (CTRL, LEFT),
    "Ctrl+Right": (CTRL, RIGHT),
    "Ctrl+Backspace": (CTRL, BACK),
    "Ctrl+Delete": (CTRL, DELETE),
    "Alt+Left": (ALT, LEFT),
    "Alt+Right": (ALT, RIGHT),
    "Alt+Backspace": (ALT, BACK),
    "Alt+Delete": (ALT, DELETE),
    "Alt+B": (ALT, ord("B")),
    "Alt+F": (ALT, ord("F")),
    "Alt+D": (ALT, ord("D")),
    "Ctrl+W": (CTRL, ord("W")),
    "Ctrl+H": (CTRL, ord("H")),
    "Backspace": (BACK,),
    "Delete": (DELETE,),
}
CONSOLE_CHORDS = {
    **CHORDS,
    "Ctrl+I": (CTRL, ord("I")),
    "Tab": (9,),
    "Ctrl+M": (CTRL, ord("M")),
    "Enter": (13,),
    "Ctrl+J": (CTRL, ord("J")),
    "Ctrl+Shift+H": (CTRL, 0x10, ord("H")),
}


def type_words(hwnd, text):
    for char in text:
        chord(hwnd, ord(char.upper()), settle=0.015)


@contextmanager
def window(host, binary, directory, child):
    cls = "LazttyEditKeys" if host == "wezterm" else "LazttyWindow"
    args = (
        [
            executable("wezterm-gui"),
            "start",
            "--always-new-process",
            "--class",
            cls,
            "--cwd",
            str(directory),
        ]
        if host == "wezterm"
        else [binary]
    )
    user = ctypes.windll.user32
    previous = user.GetForegroundWindow()
    proc = subprocess.Popen([*args, "--", *child], cwd=directory)
    try:
        hwnd, _ = wait_until(lambda: find_window(proc.pid, cls), 12, cls)
        activate(hwnd)
        yield hwnd
        proc.wait(8)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(5)
        if previous and user.IsWindow(previous):
            user.SetForegroundWindow(previous)


def shell_edits(host, binary, directory):
    ready = directory / "ready"
    value = directory / "value"
    (directory / "probe.nu").write_text(
        "def probe [...words: string] { $words | str join ' ' | save -f value }\n"
        "'ok' | save -f ready\n",
        encoding="utf-8",
    )
    nu = subprocess.check_output(
        [executable("nu"), "-n", "-c", "$nu.current-exe"], encoding="utf-8"
    ).strip()
    results = {}
    with window(
        host, binary, directory, [nu, "--no-history", "-e", "source probe.nu"]
    ) as hwnd:
        wait_file(ready, "ok")
        time.sleep(0.5)
        for name, keys in CHORDS.items():
            type_words(hwnd, "probe alpha beta gamma")
            if keys[-1] in (RIGHT, DELETE, ord("F"), ord("D")):
                # Start immediately before "beta gamma", independent of word-navigation bindings.
                for _ in "beta gamma":
                    chord(hwnd, LEFT, settle=0.015)
            chord(hwnd, *keys)
            type_words(hwnd, "x")
            chord(hwnd, 13)
            results[name] = wait_file(value)
            value.unlink()
            print(host, name, repr(results[name]), flush=True)
        type_words(hwnd, "exit")
        chord(hwnd, 13)
    return results


def editor_keys(host, binary, directory):
    fixture = directory / "keys.vim"
    fixture.write_text(
        "function! RecordKeys(timer)\n"
        "  call writefile(['ok'], 'ready')\n"
        "  let keys = []\n"
        "  while 1\n"
        "    let key = keytrans(getcharstr())\n"
        "    if key ==# '<F7>' | break | endif\n"
        "    if key ==# '<F6>'\n"
        "      call writefile([json_encode(keys)], 'keys', 'a')\n"
        "      let keys = []\n"
        "    else\n"
        "      call add(keys, key)\n"
        "    endif\n"
        "  endwhile\n"
        "  quitall!\n"
        "endfunction\n"
        "autocmd VimEnter * call timer_start(50, 'RecordKeys')\n",
        encoding="utf-8",
    )
    with window(
        host, binary, directory, [executable("nvim"), "-n", "-i", "NONE", "-S", fixture]
    ) as hwnd:
        wait_file(directory / "ready", "ok")
        for keys in CHORDS.values():
            chord(hwnd, *keys)
            chord(hwnd, 0x75)  # F6 delimits the events each chord generated
        chord(hwnd, 0x76)
    rows = [json.loads(line) for line in (directory / "keys").read_text().splitlines()]
    return dict(zip(CHORDS, rows, strict=True))


def console_keys(host, binary, directory):
    fixture = directory / "keys.ps1"
    fixture.write_text(
        "'ok' | Set-Content ready\n"
        "while ($true) {\n"
        "    $event = [Console]::ReadKey($true)\n"
        "    if ($event.Key -eq 'F7') { break }\n"
        "    '{0} {1} {2}' -f $event.Key, $event.Modifiers, [int]$event.KeyChar | Add-Content keys\n"
        "}\n",
        encoding="utf-8",
    )
    with window(
        host, binary, directory, [executable("pwsh"), "-NoProfile", "-File", fixture]
    ) as hwnd:
        wait_file(directory / "ready", "ok")
        for keys in CONSOLE_CHORDS.values():
            chord(hwnd, *keys)
            chord(hwnd, 0x75)
        chord(hwnd, 0x76)
    records = (directory / "keys").read_text().splitlines()
    groups = []
    events = []
    for record in records:
        if record.startswith("F6 "):
            groups.append(events)
            events = []
        else:
            events.append(record)
    assert not events
    return dict(zip(CONSOLE_CHORDS, groups, strict=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=ROOT / "target/windows-x64/daily/laztty.exe"
    )
    args = parser.parse_args()
    results = {}
    for host in ("wezterm", "laztty"):
        results[host] = {}
        for name, check in [
            ("Nushell", shell_edits),
            ("Neovim", editor_keys),
            ("Console", console_keys),
        ]:
            with tempfile.TemporaryDirectory(prefix="laztty-edit-keys-") as tmp:
                results[host][name] = check(host, args.binary.resolve(), Path(tmp))
            print(host, name, results[host][name], flush=True)
    for app in ("Nushell", "Neovim"):
        assert results["laztty"][app] == results["wezterm"][app], app
    assert results["laztty"]["Nushell"]["Ctrl+H"] == "alpha beta gammx"
    assert results["laztty"]["Nushell"]["Ctrl+Backspace"] == "alpha beta x"
    for key, events in results["laztty"]["Console"].items():
        reference = results["wezterm"]["Console"][key]
        if key in ("Alt+Left", "Alt+Right"):
            # .NET ReadKey can filter Alt+arrow records that lack ENHANCED_KEY.
            # Dedicated arrows in laztty retain this flag and must reach the app.
            arrow = "LeftArrow" if key == "Alt+Left" else "RightArrow"
            assert events == [f"{arrow} Alt 0"] and reference in (events, []), key
        else:
            assert events == reference and len(events) == 1, (key, events, reference)
