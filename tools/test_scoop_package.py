"""Install the generated manifest on an isolated CI runner, using the staged ZIP."""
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
            local = Path(tmp) / "laztty.json"
            local.write_text(json.dumps(manifest), encoding="utf-8")
            # CI checks out Scoop directly, bypassing its normal root initialization.
            for directory in ("shims", "buckets"):
                (scoop_root / directory).mkdir(exist_ok=True)
            env = dict(os.environ, SCOOP=str(scoop_root))
            subprocess.run(["pwsh", "-NoProfile", "-File", str(script), "install", str(local)],
                           env=env, check=True, timeout=240)
            installed = scoop_root / "apps" / "laztty" / "current"
            for name in ("conpty.dll", "OpenConsole.exe", *manifest["bin"],
                         "integrations/neovim/README.md", "integrations/neovim/lua/laztty/smart_splits.lua"):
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
