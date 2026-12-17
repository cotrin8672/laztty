"""Prove each staged Windows image independently, never via --workspace."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

TARGET = "x86_64-pc-windows-msvc"
CLIENT = {"laztty-render", "webview2-com", "winit", "rune", "wgpu", "embed-resource", "embed-manifest"}
SERVER = {"laztty-core", "laztty-ghostty", "libghostty-vt", "libghostty-vt-sys", "portable-pty"}
SHARED = {"laztty", "laztty-wire", "laztty-terminal-api", "laztty-session", "laztty-win-ipc"}
ROLES = {
    "client": ("laztty", {"client"}, [("__session-server",)]),
    "server-bin": ("laztty-server", {"server-bin", "server"},
                   [(), ("session",), ("__resume-job", "unknown"), ("__session-server", "--bad")]),
}


def check_graph(role, packages):
    required, forbidden = (CLIENT, SERVER) if role == "client" else (SERVER, CLIENT)
    missing = (required | SHARED) - packages
    wrong = packages & forbidden
    if missing or wrong:
        raise ValueError(f"{role}: missing {sorted(missing)}, forbidden {sorted(wrong)}")


def check_imports(role, output):
    dlls = set(re.findall(r"(?im)^\s*([\w.-]+\.dll)\s*$", output.lower()))
    forbidden = ("ghostty", "conpty") if role == "client" else ("webview2", "d3d", "dxgi", "dcomp")
    wrong = sorted(name for name in dlls if any(part in name for part in forbidden))
    if not dlls or wrong:
        raise ValueError(f"{role}: empty or forbidden direct imports: {wrong}")
    return sorted(dlls)


def output(*args):
    return subprocess.check_output(args, encoding="utf-8", errors="replace")


def dumpbin():
    installer = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    paths = output(installer, "-utf8", "-latest", "-products", "*", "-find",
                   r"VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe").splitlines()
    return max(Path(path) for path in paths if Path(path).is_file())


def build(role, options):
    name, expected, rejected = ROLES[role]
    if f"host: {TARGET}" not in output("rustc", "-vV") or os.getenv("CARGO_BUILD_TARGET", TARGET) != TARGET:
        raise ValueError(f"requires a native {TARGET} compiler")
    result = output("cargo", "build", *options, "--release", "--bin", name,
                    "--message-format=json-render-diagnostics")
    artifact, = (item for item in map(json.loads, result.splitlines()) if item.get("executable"))
    image = Path(artifact["executable"])
    if image.name != name + ".exe" or set(artifact["features"]) != expected or artifact["profile"]["test"]:
        raise ValueError(f"{role}: wrong image or features: {image.name} {artifact['features']}")
    imports = check_imports(role, output(dumpbin(), "/NOLOGO", "/DEPENDENTS", image))
    for args in rejected:
        if subprocess.run([image, *args], check=False).returncode != 1:
            raise ValueError(f"{name}: incorrect exit for {args}")
    with image.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return dict(image=image.name, features=sorted(expected), sha256=digest, imports=imports, rejected=rejected)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--graph-only", action="store_true")
    parser.add_argument("--out", type=Path, default=Path("target/split-evidence"))
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    for role in ROLES:
        options = ["--locked", "-p", "laztty", "--no-default-features", "--features", role]
        tree = output("cargo", "tree", *options, "--target", TARGET, "--edges", "normal,build",
                      "--prefix", "none", "--format", "{p}")
        packages = set(re.findall(r"(?m)^([\w-]+) v\d", tree))
        check_graph(role, packages)
        print(f"{role}: {len(packages)} production and build dependency names including the root", flush=True)
        report = {"target": TARGET, "packages": sorted(packages)}
        if not args.graph_only:
            report.update(build(role, options))
        (args.out / f"{role}.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
