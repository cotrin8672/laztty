"""Temporary: loop the kitty GPU tests to catch the access violation with a stack."""
import json, os, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT = Path(os.environ.get("RUNNER_TEMP", ".")) / "repro-out"
OUT.mkdir(parents=True, exist_ok=True)
DUMPS = Path(os.environ.get("RUNNER_TEMP", ".")) / "dumps"
TESTS = [
    "pane_cards::tests::single_card_corners_alpha_and_explicit_cells",
    "pane_cards::tests::layered_split_cards_keep_tight_two_dip_gutters_and_dual_outlines",
    "pane_cards::tests::material::acrylic_layers_transmit_patterned_backplates_below_chrome",
    "images::tests::kitty_layers_and_clipped_source_pixels",
    "images::tests::kitty_filter_preserves_native_pixels_and_tile_edges",
    "images::tests::kitty_texture_cache_reuses_generations_within_limits",
]


def binary():
    out = subprocess.check_output(["cargo", "test", "--locked", "-p", "laztty-render", "--lib", "--features",
                                   "gpu-audit", "--no-run", "--message-format=json"], cwd=ROOT, encoding="utf-8")
    for item in map(json.loads, out.splitlines()):
        if item.get("executable") and item["profile"]["test"] and item["target"]["name"] == "laztty_render":
            return item["executable"]
    raise SystemExit("no binary")


def cdb():
    for base in (r"C:\Program Files (x86)\Windows Kits\10\Debuggers\x64", r"C:\Program Files\Windows Kits\10\Debuggers\x64"):
        p = Path(base) / "cdb.exe"
        if p.exists():
            return str(p)
    return None


def loop(exe, iterations, deadline):
    crashes = 0
    for i in range(iterations):
        if time.time() > deadline:
            break
        r = subprocess.run([exe, "--ignored", "--exact", "--test-threads=1", "--color=never", *TESTS], cwd=ROOT,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8", errors="replace", timeout=300)
        status = r.returncode & 0xFFFFFFFF
        print(f"iteration {i}: exit 0x{status:08x}", flush=True)
        if status != 0:
            crashes += 1
            (OUT / f"loop-{i}.txt").write_text(r.stdout, encoding="utf-8")
            print(r.stdout[-3000:], flush=True)
    print(f"crashes: {crashes}", flush=True)


def under_cdb(exe, iterations, deadline):
    debugger = cdb()
    if not debugger:
        print("cdb not found", flush=True)
        return
    script = OUT / "cdb.txt"
    script.write_text(
        "sxd av\n"
        "sxe -c2 \".echo ==SECOND_CHANCE_AV==; .ecxr; r; kn 80; .echo ==ALL_THREADS==; ~*kn 40; .echo ==ANALYZE==; !analyze -v; q\" av\n"
        "g\nq\n", encoding="ascii")
    for i in range(iterations):
        if time.time() > deadline:
            break
        r = subprocess.run([debugger, "-lines", "-G", "-y", f"srv*{OUT / 'sym'}*https://msdl.microsoft.com/download/symbols;{Path(exe).parent}",
                            "-cf", str(script), exe, "--ignored", "--exact", "--test-threads=1", "--color=never", *TESTS],
                           cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8", errors="replace", timeout=900)
        hit = "==SECOND_CHANCE_AV==" in r.stdout
        print(f"cdb iteration {i}: av={hit}", flush=True)
        if hit:
            (OUT / f"cdb-{i}.txt").write_text(r.stdout, encoding="utf-8")
            print(r.stdout[r.stdout.find("==SECOND_CHANCE_AV=="):][:60000], flush=True)
            return


def dumps(exe):
    debugger = cdb()
    files = sorted(DUMPS.glob("*.dmp")) if DUMPS.exists() else []
    print(f"dumps: {[f.name for f in files]}", flush=True)
    if not debugger:
        return
    for f in files[:3]:
        r = subprocess.run([debugger, "-lines", "-z", str(f), "-y",
                            f"srv*{OUT / 'sym'}*https://msdl.microsoft.com/download/symbols;{Path(exe).parent}",
                            "-c", ".ecxr; r; kn 80; .echo ==ALL_THREADS==; ~*kn 40; .echo ==ANALYZE==; !analyze -v; q"],
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8", errors="replace", timeout=900)
        (OUT / f"{f.stem}.txt").write_text(r.stdout, encoding="utf-8")
        print(r.stdout[:60000], flush=True)


if __name__ == "__main__":
    exe = binary()
    print(exe, flush=True)
    mode = sys.argv[1]
    if mode == "loop":
        loop(exe, 150, time.time() + 20 * 60)
    elif mode == "cdb":
        under_cdb(exe, 40, time.time() + 15 * 60)
    else:
        dumps(exe)
