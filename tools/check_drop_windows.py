# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Drag real OLE file lists into the foreground terminal and inspect the receiving app."""

import argparse
import ctypes
import json
import subprocess
import tempfile
import time
from ctypes import wintypes
from pathlib import Path

from bench_windows import ROOT, activate, executable
from check_daily_windows import chord
from check_edit_keys_windows import type_words, window
from check_windows import wait_file

user = ctypes.windll.user32
SOURCE = r"""
Add-Type -AssemblyName System.Windows.Forms
$files = [Collections.Specialized.StringCollection]::new()
$names = Get-Content -Raw -Encoding utf8 paths.json | ConvertFrom-Json
foreach ($name in $names) { [void]$files.Add($name) }
$data = [Windows.Forms.DataObject]::new()
$data.SetFileDropList($files)
$form = [Windows.Forms.Form]::new()
$form.StartPosition = 'Manual'
$form.Location = [Drawing.Point]::new(80, 100)
$form.Size = [Drawing.Size]::new(180, 110)
$form.TopMost = $true
$form.Text = 'File drop test'
$form.Add_Shown({ [IO.File]::WriteAllText((Join-Path $pwd 'source'), $form.Handle.ToString()) })
$form.Add_MouseDown({
    $effect = $form.DoDragDrop($data, [Windows.Forms.DragDropEffects]::Copy)
    [IO.File]::WriteAllText((Join-Path $pwd 'effect'), $effect.ToString())
    $form.Close()
})
[Windows.Forms.Application]::Run($form)
"""


def screen_point(hwnd, x, y):
    p = wintypes.POINT(x, y)
    user.ClientToScreen(hwnd, ctypes.byref(p))
    return p


def drag(hwnd, paths, cwd):
    (cwd / "paths.json").write_text(
        json.dumps([str(p) for p in paths]), encoding="utf-8"
    )
    (cwd / "source.ps1").write_text(SOURCE, encoding="utf-8-sig")
    for name in ("effect", "source"):
        (cwd / name).unlink(missing_ok=True)
    proc = subprocess.Popen(
        ["powershell.exe", "-NoProfile", "-Sta", "-File", "source.ps1"],
        cwd=cwd,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    original = wintypes.POINT()
    user.GetCursorPos(ctypes.byref(original))
    held = False
    try:
        source = int(wait_file(cwd / "source"))
        start, end = screen_point(source, 35, 30), screen_point(hwnd, 470, 325)
        assert user.GetAncestor(user.WindowFromPoint(start), 2) == source
        assert user.GetAncestor(user.WindowFromPoint(end), 2) == hwnd
        assert not user.GetAsyncKeyState(1) & 0x8000
        user.SetCursorPos(start.x, start.y)
        user.mouse_event(2, 0, 0, 0, 0)
        held = True
        for point in ((start.x + 20, start.y + 4), (end.x - 12, end.y), (end.x, end.y)):
            time.sleep(0.18)
            user.SetCursorPos(*point)
        time.sleep(0.25)
        assert user.GetAncestor(user.WindowFromPoint(end), 2) == hwnd
        user.mouse_event(4, 0, 0, 0, 0)
        held = False
        result = wait_file(cwd / "effect")
        proc.wait(5)
        activate(hwnd)
        return result
    finally:
        if held:
            user.mouse_event(4, 0, 0, 0, 0)
        user.SetCursorPos(original.x, original.y)
        if proc.poll() is None:
            proc.terminate()
            proc.wait(5)


def check(host, binary, cwd):
    paths = [cwd / "one.txt", cwd / "日本語 work.txt", cwd / "folder"]
    for path in paths[:-1]:
        path.touch()
    paths[-1].mkdir()
    fixture = cwd / "edit.vim"
    fixture.write_text("autocmd VimEnter * call writefile(['ok'], 'ready')\n")
    with window(
        host,
        binary,
        cwd,
        [executable("nvim"), "--clean", "-n", "-i", "NONE", "-S", fixture, "edit.txt"],
    ) as hwnd:
        wait_file(cwd / "ready", "ok")
        type_words(hwnd, "iprefix ")
        effect = drag(hwnd, paths, cwd)
        type_words(hwnd, "suffix")
        chord(hwnd, 27)
        chord(hwnd, 0x10, ord("Z"))
        chord(hwnd, 0x10, ord("Z"))
    text = (cwd / "edit.txt").read_text(encoding="utf-8").rstrip("\r\n")
    print(host, effect, repr(text), flush=True)
    expected = f"prefix {subprocess.list2cmdline(list(map(str, paths)))} suffix"
    assert text == expected
    (cwd / "ready").unlink()
    (cwd / "probe.nu").write_text(
        "def probe [...items: string] { $items | to json | save -f args.json }; 'ok' | save -f ready"
    )
    special = cwd / "桜's $name; test.txt"
    special.touch()
    shell_paths = [paths[0], paths[-1]] if host == "wezterm" else [*paths, special]
    with window(
        host, binary, cwd, [executable("nu"), "--no-history", "-e", "source probe.nu"]
    ) as hwnd:
        wait_file(cwd / "ready", "ok")
        time.sleep(0.4)
        type_words(hwnd, "pr")
        if host == "laztty":
            for key in ("F", "P"):
                chord(hwnd, 0x11, 0x10, ord(key))
                assert drag(hwnd, [paths[1]], cwd) == "Copy"
                chord(hwnd, 27)
        type_words(hwnd, "obe ")
        effect = drag(hwnd, shell_paths, cwd)
        assert not (cwd / "args.json").exists()
        type_words(hwnd, "suffix")
        chord(hwnd, 13)
        try:
            args = json.loads(wait_file(cwd / "args.json"))
            print(host, "Nu", effect, args, flush=True)
            assert args == [*map(str, shell_paths), "suffix"]
        finally:
            type_words(hwnd, "exit")
            chord(hwnd, 13)
    if host == "laztty":
        (cwd / "args.json").unlink()
        (cwd / "ready").unlink()
        script = cwd / "probe.ps1"
        script.write_text(
            "function global:probe { ConvertTo-Json -InputObject $args | Set-Content -Encoding utf8 args.json }; "
            "'ok' | Set-Content ready"
        )
        with window(
            host,
            binary,
            cwd,
            [executable("pwsh"), "-NoProfile", "-NoExit", "-File", script],
        ) as hwnd:
            wait_file(cwd / "ready", "ok")
            time.sleep(0.4)
            type_words(hwnd, "probe ")
            assert drag(hwnd, shell_paths, cwd) == "Copy"
            assert not (cwd / "args.json").exists()
            type_words(hwnd, "suffix")
            chord(hwnd, 13)
            assert json.loads(wait_file(cwd / "args.json")) == [
                *map(str, shell_paths),
                "suffix",
            ]
            type_words(hwnd, "exit")
            chord(hwnd, 13)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=ROOT / "target/windows-x64/daily/laztty.exe"
    )
    parser.add_argument(
        "--hosts",
        nargs="+",
        choices=["wezterm", "laztty"],
        default=["wezterm", "laztty"],
    )
    args = parser.parse_args()
    user.SetProcessDpiAwarenessContext(-4)
    for host in args.hosts:
        with tempfile.TemporaryDirectory(prefix="laztty-drop-") as tmp:
            check(host, args.binary.resolve(), Path(tmp))
