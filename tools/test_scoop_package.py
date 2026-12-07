"""Install the staged ZIP from a test bucket on an isolated CI runner."""
import argparse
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
            scoop_root = args.scoop.resolve().parents[4]
            env = dict(os.environ, SCOOP=str(scoop_root))
            scoop = ["pwsh", "-NoProfile", "-File", str(args.scoop)]
            subprocess.run([*scoop, "bucket", "add", "laztty", repo.as_uri()],
                           env=env, check=True, timeout=60)
            subprocess.run([*scoop, "install", "laztty/laztty"],
                           env=env, check=True, timeout=240)
            installed = scoop_root / "apps" / "laztty" / "current"
            for name in ("conpty.dll", "OpenConsole.exe", *manifest["bin"]):
                assert (installed / name).is_file(), name
            cli = scoop_root / "shims" / "laztty.exe"
            result = subprocess.run([str(cli), "--help"], stdout=subprocess.PIPE,
                                    check=True, timeout=30)
            assert b"--help" in result.stdout, result.stdout
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
