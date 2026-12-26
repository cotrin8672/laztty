"""Install the staged ZIP from a test bucket on an isolated CI runner."""
import argparse
import hashlib
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("artifacts", type=Path)
    parser.add_argument("scoop", type=Path, help="CI checkout of Scoop's bin/scoop.ps1")
    args = parser.parse_args()
    # CI checks out Scoop under target. A user-installed shim has a different
    # path depth and must never determine the install root.
    scoop_root = Path(__file__).resolve().parents[1] / "target" / "scoop"
    script = scoop_root / "apps/scoop/current/bin/scoop.ps1"
    if not script.is_file() or args.scoop.resolve() != script or script.resolve() != script:
        parser.error(f"expected the isolated Scoop checkout at {script}")
    artifacts = args.artifacts.resolve()
    manifest = json.loads((artifacts / "laztty.json").read_text(encoding="utf-8"))
    handler = partial(SimpleHTTPRequestHandler, directory=str(artifacts))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server, TemporaryDirectory() as tmp:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            arch = manifest["architecture"]["64bit"]
            archive = arch["url"].rsplit("/", 1)[1]
            arch["url"] = f"http://127.0.0.1:{server.server_port}/{archive}"
            repo = Path(tmp)
            local = repo / "bucket" / "laztty.json"
            local.parent.mkdir()
            local.write_text(json.dumps(manifest), encoding="utf-8")
            subprocess.run(["git", "init", "--initial-branch=main", str(repo)], check=True, timeout=30)
            subprocess.run(["git", "-C", str(repo), "add", "bucket/laztty.json"], check=True, timeout=30)
            subprocess.run(
                ["git", "-C", str(repo), "-c", "user.name=Scoop test", "-c",
                 "user.email=scoop-test@example.invalid", "commit", "-m", "Add test manifest"],
                check=True, timeout=30,
            )
            # CI checks out Scoop directly, bypassing its normal root initialization.
            for directory in ("shims", "buckets"):
                (scoop_root / directory).mkdir(exist_ok=True)
            env = dict(os.environ, SCOOP=str(scoop_root),
                       SCOOP_GLOBAL=str(scoop_root / "global"), SCOOP_CACHE=str(scoop_root / "cache"),
                       XDG_CONFIG_HOME=str(scoop_root / "config"))
            # SCOOP alone does not isolate the user's PATH or Start menu.
            launcher = Path(__file__).with_name("run_isolated_scoop.ps1")
            scoop = ["pwsh", "-NoProfile", "-File", str(launcher), str(script)]
            subprocess.run([*scoop, "bucket", "add", "laztty", repo.as_uri()],
                           env=env, check=True, timeout=60)
            subprocess.run([*scoop, "install", "--no-update-scoop", "laztty/laztty"],
                           env=env, check=True, timeout=240)
            installed = scoop_root / "apps" / "laztty" / "current"
            for name in ("conpty.dll", "OpenConsole.exe", "Noto-Emoji-LICENSE.txt", *manifest["bin"],
                         "Psychoscript-LICENSE.txt", "Oxc-LICENSE.txt",
                         "types/laztty.d.ts", "types/defaults.tsx", "types/tsconfig.json",
                         "integrations/neovim/README.md", "integrations/neovim/lua/laztty/smart_splits.lua", "integrations/neovim/lua/laztty/resume.lua"):
                assert (installed / name).is_file(), name
            assert (scoop_root / "start-menu" / "laztty.lnk").is_file()
            cli = scoop_root / "shims" / "laztty.exe"
            runtime = json.loads((installed / "laztty-runtime.json").read_text(encoding="utf-8"))
            assert not (installed / "laztty-view.exe").exists()
            assert not cli.with_name("laztty-view.exe").exists()
            for name in ("laztty.exe", "conpty.dll", "OpenConsole.exe"):
                with (installed / name).open("rb") as stream:
                    assert hashlib.file_digest(stream, "sha256").hexdigest() == runtime[name], name
            for command in ([], ["test"]):
                result = subprocess.run([str(cli), *command, "--help"], stdout=subprocess.PIPE,
                                        check=True, timeout=30)
                assert b"--help" in result.stdout, result.stdout
                assert " ".join(["laztty", *command]).encode() in result.stdout, result.stdout
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
