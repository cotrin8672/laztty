"""Extract only verified executable and ConPTY runtime files from pinned CI packages."""
from pathlib import Path
from hashlib import sha256
from io import BytesIO
import json
import os
import subprocess
import sys
import zipfile

def main():
    p = Path(sys.argv[1])
    p.mkdir(parents=True, exist_ok=True)
    versions = json.loads(Path("orzma-a-provenance-pins.json").read_text(encoding="utf-8"))
    files = {"laztty.exe": "exe", "conpty.dll": "conpty", "OpenConsole.exe": "console"}
    for label, v in versions.items():
        outer = p / f"{label}-artifact"
        raw = (outer / "laztty-windows-x64.zip").read_bytes()
        manifest = json.loads((outer / "laztty.json").read_text(encoding="utf-8-sig"))
        assert sha256(raw).hexdigest() == v["zip_sha"] == manifest["architecture"]["64bit"]["hash"]
        path = p / label
        path.mkdir(exist_ok=True)
        with zipfile.ZipFile(BytesIO(raw)) as package:
            for filename, key in files.items():
                data = package.read(filename)
                assert sha256(data).hexdigest() == v[key], (label, filename)
                (path / filename).write_bytes(data)
    assert versions["before"]["exe"] != versions["after"]["exe"]
    assert all(versions["before"][key] == versions["after"][key] for key in ("conpty", "console"))
    def ps(cmd):
        return json.loads(subprocess.check_output(["pwsh", "-NoProfile", "-Command", cmd], text=True))
    info = dict(
        before=versions["before"]["sha"], after=versions["after"]["sha"],
        cpu=ps("Get-CimInstance Win32_Processor | Select-Object Name,NumberOfCores,NumberOfLogicalProcessors | ConvertTo-Json -Compress"),
        os=ps("Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,BuildNumber | ConvertTo-Json -Compress"),
        runner_image=os.environ.get("ImageVersion"),
        rust="both distributions rustc 1.100.1 (20ddd0171), Windows MSVC Cargo release",
        profile="independently built unsigned combined release ZIPs, same locked runtime libraries",
        versions=versions, workload_sha256=sha256(Path("tools/bench_windows.py").read_bytes()).hexdigest(),
    )
    (p / "provenance.json").write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(info, indent=2))
if __name__ == "__main__":
    main()
