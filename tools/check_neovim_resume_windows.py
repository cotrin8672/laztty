# /// script
# requires-python = ">=3.11"
# dependencies = ["pywinpty==3.1.2", "psutil==7.2.2"]
# ///
"""Run isolated real Neovim TUIs on Windows ConPTY without a desktop window.

uv run --script tools/check_neovim_resume_windows.py [--nvim path/to/nvim.exe]
"""

import argparse
import base64
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import tempfile
import threading
import time

import psutil
from winpty import Backend, PtyProcess

PLUGIN = Path(__file__).resolve().parents[1] / "integrations/neovim"
OSC = re.compile(r"\x1b]7577;([^\x07\x1b]+)(?:\x07|\x1b\\)")
INIT = r"""
vim.opt.runtimepath:prepend(vim.env.TEST_PLUGIN)
vim.o.shadafile = 'NONE'
vim.o.swapfile = false
local options = vim.o.sessionoptions
require('laztty.resume').setup()
vim.api.nvim_create_autocmd('VimEnter', { callback = function()
  local child = vim.system({vim.env.ComSpec, '/d', '/c', 'if defined OSC7577_TOKEN exit 1'}):wait()
  local info = {
    pid = vim.fn.getpid(),
    version = tostring(vim.version()),
    clean = vim.env.OSC7577_TOKEN == nil and child.code == 0,
    options = options == vim.o.sessionoptions,
    buffers = vim.tbl_map(function(b) return b.name end, vim.fn.getbufinfo({buflisted = 1})),
    session = vim.v.this_session,
  }
  vim.fn.writefile({vim.json.encode(info)}, vim.env.TEST_READY)
end })
"""


def wait_for(check, message):
    deadline = time.monotonic() + 20
    while not (value := check()):
        if time.monotonic() >= deadline:
            raise RuntimeError(message)
        time.sleep(0.02)
    return value


def decode(value):
    return base64.b64decode(value, validate=True).decode("utf-8")


class Editor:
    def __init__(self, nvim, home, cwd, args, token=True):
        self.key = secrets.token_urlsafe(24) if token else None
        self.ready = home / (secrets.token_hex(8) + ".json")
        env = {k: v for k, v in os.environ.items()
               if not k.upper().startswith(("NVIM", "VIM", "XDG_", "OSC7577_"))}
        for name in ("APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME", "TEMP", "TMP"):
            env[name] = str(home)
        env.update(TEST_PLUGIN=str(PLUGIN), TEST_READY=str(self.ready))
        if self.key:
            env["OSC7577_TOKEN"] = self.key
        self.process = PtyProcess.spawn([str(nvim), *args], cwd=str(cwd), env=env,
                                        dimensions=(36, 180), backend=Backend.ConPTY)
        self.output = ""
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        try:
            while True:
                self.output += self.process.read()
        except (EOFError, ConnectionAbortedError):
            pass

    def info(self):
        wait_for(lambda: self.ready.is_file() and self.ready.stat().st_size, "VimEnter did not run")
        info = json.loads(self.ready.read_text(encoding="utf-8"))
        assert info["clean"] and info["options"]
        return info

    def frames(self):
        reports = []
        for packet in OSC.findall(self.output):
            unsigned, mac = packet.rsplit(":mac=", 1)
            assert self.key and self.key not in self.output
            assert hashlib.sha256(f"{unsigned}:{self.key}".encode()).hexdigest() == mac
            fields = dict(pair.split("=", 1) for pair in unsigned.split(":"))
            assert int(fields["pid"]) == self.info()["pid"]
            assert abs(time.time() - int(fields["time"])) <= 60
            reports.append(fields)
        return reports

    def report(self, cwd):
        def match():
            for report in reversed(self.frames()):
                if "argv" in report and Path(decode(report["cwd"])) == cwd:
                    return report

        report = wait_for(match, "missing authenticated report for the current directory")
        argv = list(map(decode, report["argv"].split(",")))
        assert argv[:2] == ["nvim", "-S"] and len(argv) == 3
        session = Path(argv[2])
        assert session.is_absolute() and session.is_relative_to(self.ready.parent)
        assert session.is_file() and self.key not in session.read_text(encoding="utf-8")
        return session

    def finish(self, command):
        if command is not None:
            self.process.write(command + "\r")
        else:
            # Terminate only this fixture's editor backend, not the caller's Neovim.
            pid = self.info()["pid"]
            host = psutil.Process(self.process.pid)
            assert pid in {p.pid for p in [host, *host.children(recursive=True)]}
            psutil.Process(pid).kill()
        self.reader.join(timeout=15)
        assert not self.reader.is_alive(), "Neovim did not exit"
        clears = [f for f in self.frames() if "clear" in f]
        if self.key and command == ":qa!":
            assert len(clears) == 1 and clears[0]["clear"] == "1"
        else:
            assert not clears

    def close(self):
        self.process.close(force=True)


def check(nvim, home):
    config = home / "nvim"
    config.mkdir()
    (config / "init.lua").write_text(INIT, encoding="utf-8")
    work = home / "日本語 work space"
    other = work / "next"
    other.mkdir(parents=True)
    first, second = work / "first.txt", work / "second.txt"
    first.write_text("first", encoding="utf-8")
    second.write_text("second", encoding="utf-8")
    with ExitStack() as stack:
        def start(*args, cwd=work, token=True):
            editor = Editor(nvim, home, cwd, list(map(str, args)), token)
            stack.callback(editor.close)
            editor.info()
            return editor

        off = start(first, token=False)
        off.finish(":qa!")
        storage = home / "nvim-data/laztty"
        assert not off.frames() and not storage.exists()
        storage.write_text("not a directory", encoding="utf-8")
        blocked = start(first)
        blocked.finish(":cq 5")
        assert not blocked.frames()
        storage.unlink()
        stale = storage / "resume/nvim-2147483646-ABCxyz"
        stale.mkdir(parents=True)
        (stale / "session.vim").write_text("old", encoding="utf-8")
        old = time.time() - 31 * 86400
        os.utime(stale, (old, old))
        a = start(first)
        one = a.report(work)
        assert not stale.exists()
        os.utime(one.parent, (old, old))
        b = start(second)
        two = b.report(work)
        assert one != two and one.is_file()
        b.finish(":qa!")
        assert not two.exists() and one.is_file()
        a.process.write(":silent edit second.txt\r:silent cd next\r")
        assert a.report(other) == one
        a.finish(None)
        assert one.is_file()
        restored = start("-S", one, cwd=other)
        info = restored.info()
        assert Path(info["session"]) == one
        assert {first, second} <= set(map(Path, info["buffers"]))
        three = restored.report(other)
        assert three != one
        restored.finish(":cq 5")
        assert three.is_file()
        print(f"Neovim {info['version']}: ConPTY OSC 7577, isolated instances, child environment, "
              "failed save, expiry, clear, interrupted exit, cwd and two restored buffers passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--nvim", default=shutil.which("nvim"))
    args = parser.parse_args()
    if not args.nvim:
        parser.error("provide --nvim or put Neovim on PATH")
    with tempfile.TemporaryDirectory(prefix="laztty nvim ") as directory:
        check(Path(args.nvim).resolve(), Path(directory).resolve())
