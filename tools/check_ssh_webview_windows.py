# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6"]
# ///
"""Exercise the real --via-ssh client and __session-bridge on a private desktop.

A fixture-local ssh.exe runs only this test's bridge. No sshd, keys, network,
or installed configuration are involved. This does not test OpenSSH itself.
"""

import argparse
import ctypes
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import time
import traceback
from tempfile import TemporaryDirectory

import psutil

from check_kitty_keyboard_windows import private_desktop
from check_session_server_windows import start_managed_server, USER, Client, DesktopProcess, isolated_check
from check_shared_webview_windows import click, marker
from distribution_desktop.fixture import Console, connect_control, cup, mark
from distribution_desktop.window import private_webviews
from ssh_webview_evidence import NAMES_PREFIX, UIA_PREFIX, probe_consent, publish_rpc, verify_click
from win32_harness import ROOT, key, wait_until

# rustc emits this executable only in the private fixture directory.
SHIM = r"""
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(args.ends_with(&["--".into(), "fixture.invalid".into(),
            "cmd.exe /d /c laztty.exe __session-bridge".into()]));
    let exe=std::env::current_exe().unwrap().with_file_name("laztty.exe");
    let mut bridge=std::process::Command::new(&exe).arg("__session-bridge").spawn().unwrap();
    std::fs::write(exe.with_file_name(format!("bridge-{}",bridge.id())), b"started").unwrap();
    std::process::exit(bridge.wait().unwrap().code().unwrap_or(1));
}
"""

PAGE = """<!doctype html><meta charset="utf-8">
<style>body{margin:0;background:#944323}</style>
<script src="./assets/script.js"></script>"""
SCRIPT = """
(async function () {
    const id = crypto.getRandomValues(new Uint32Array(4)).join('-');
    const prior = localStorage.getItem('fixture');
    localStorage.setItem('fixture',id);
    const answer = await window.orzma.call('roundtrip', {id, prior});
    if (answer !== id) throw new Error('misdelivered reply');
    const events = [];
    let clicked = false, settle;
    for (const kind of ['mouseover','mousedown','mouseleave','mouseup','mousemove','pointercancel']) {
        window.addEventListener(kind, e => {
            events.push([kind, e.clientX, e.clientY]);
            if (events.length > 32) events.shift();
            clearTimeout(settle);
            // Report an incomplete gesture only after input settles. Do not
            // interleave extra RPCs with a normal press/release.
            if (!clicked) settle = setTimeout(() => {
                if (!clicked) window.orzma.call('pointerTrace', {id, events}).catch(() => {});
            }, 300);
        });
    }
    window.onclick = async e => {
        clicked = true;
        clearTimeout(settle);
        const color = await window.orzma.call('clicked',{id, x:e.clientX, y:e.clientY, events});
        document.documentElement.style.background = color;
    };
    document.documentElement.style.background = '#257bc9';
    await window.orzma.call('ack', {id});
})();
"""
TERMINAL = (168, 62, 176)
LOADED = (37, 123, 201)
CLICKED = (54, 185, 124)


def fixture():
    try:
        console = Console()
        console.send(mark(1, 2, TERMINAL, 14) + cup(5, 2))
        with connect_control() as control, control.makefile("rb") as lines:
            control.settimeout(240)

            def send(**msg):
                control.sendall(json.dumps(msg).encode() + b"\n")

            send(op="hello", token=os.environ["ORZMA_TOKEN"])
            send(op="register", kind="dir", root=str(Path.cwd()), entry="page.html")
            for line in lines:
                reply = json.loads(line)
                if "ok" in reply:
                    break
            assert reply["ok"], reply
            send(op="laztty.mount", instance=reply["instance"], viewport=dict(row=5, col=2),
                 zindex=4, cols=24, rows=6, reqId="mount")
            console.send(cup(13, 2))
            for line in lines:
                event = json.loads(line)
                if event.get("op") != "call":
                    continue
                params = event["params"]
                ident = params["id"]
                assert params.get("prior") is None, params
                if event["method"] == "pointerTrace":
                    publish_rpc(Path("pointer.json"), params)
                    send(op="reply", reqId=event["reqId"], ok=True, value=ident)
                    continue
                if event["method"] == "clicked":
                    # The reply can make the click marker visible immediately.
                    # Publish its evidence first, never the preceding guest's.
                    publish_rpc(Path("click.json"), params)
                    send(op="reply", reqId=event["reqId"], ok=True, value="#36b97c")
                    continue
                assert event["method"] in ("roundtrip", "ack"), event
                send(op="reply", reqId=event["reqId"], ok=True, value=ident)
                if event["method"] == "ack":
                    with Path("acks").open("a", encoding="utf-8") as log:
                        print(ident, file=log)
    except Exception:
        Path("stderr").write_text(traceback.format_exc())
        Path("status").write_text("1")
        raise


def consent_texts(check, desktop, hwnd, label):
    script = (
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;"
        "$ErrorActionPreference='Stop';"
        f"function Write-LazttyUiaStage($name) {{ [Console]::WriteLine('{UIA_PREFIX}'+$name); [Console]::Out.Flush() }};"
        "Write-LazttyUiaStage 'script_started';"
        "Add-Type -AssemblyName UIAutomationClient; Write-LazttyUiaStage 'client_loaded';"
        "Add-Type -AssemblyName UIAutomationTypes; Write-LazttyUiaStage 'types_loaded';"
        f"$root=[System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{int(hwnd)});"
        "Write-LazttyUiaStage 'element_resolved';"
        "$children=$root.FindAll([System.Windows.Automation.TreeScope]::Descendants,"
        "[System.Windows.Automation.Condition]::TrueCondition); Write-LazttyUiaStage 'descendants_found';"
        "$names=@($children | ForEach-Object { $_.Current.Name }); Write-LazttyUiaStage 'names_read';"
        f"[Console]::WriteLine('{NAMES_PREFIX}'+(ConvertTo-Json -InputObject $names -Compress));"
        "Write-LazttyUiaStage 'names_written'"
    )
    log = check.root / f"consent-uia-{secrets.token_hex(4)}.log"
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    return probe_consent(
        lambda: DesktopProcess(
            desktop, str(powershell),
            ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script],
            check.root, dict(os.environ), log,
        ),
        log, lambda stage, **data: check.record(stage, label=label, **data),
    )


def ack_ids(check):
    path = check.cwd / "acks"
    if not path.exists():
        return []
    # The fixture appends one newline-terminated ID per page.
    ids = path.read_text(encoding="utf-8").split("\n")[:-1]
    assert all(ids) and len(ids) == len(set(ids)), ids
    return ids


def count_acks(check):
    return len(ack_ids(check))


def wait_ack(check, client, label, expected, seconds):
    def ready():
        if (check.cwd / "status").exists():
            raise RuntimeError((check.cwd / "stderr").read_text(errors="replace"))
        if client.process.poll() is not None:
            raise RuntimeError(f"{label} exited {client.process.returncode} before RPC acknowledgement")
        count = count_acks(check)
        assert count <= expected, (label, expected, count)
        return count == expected

    wait_until(ready, seconds, f"{label} RPC acknowledgement", interval=.05)
    check.record("directory RPC acknowledged", label=label, count=expected)


def guest(check, desktop, name, label, allow):
    args = ["session", "attach", name, "--via-ssh", "fixture.invalid",
            "--config-file", check.profile]
    proc = DesktopProcess(desktop, check.binary, args, check.root, check.env,
                          check.output / f"{label}-stderr.txt")
    check.launches.append(Client(proc, 0))

    def window(kind):
        if proc.poll() is not None:
            raise RuntimeError(f"{label} exited {proc.returncode} before {kind}")
        found = []
        @ctypes.WINFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_ssize_t)
        def enum(hwnd, _):
            pid = ctypes.c_ulong()
            USER.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            if pid.value == proc.pid:
                name = ctypes.create_unicode_buffer(256)
                USER.GetClassNameW(hwnd, name, len(name))
                if name.value == kind and USER.IsWindowVisible(hwnd):
                    found.append(hwnd)
            return True
        USER.EnumWindows(enum, 0)
        return found[0] if found else None

    prompt = wait_until(lambda: window("#32770"), 30, f"{label} visible execution consent", interval=.2)
    owner = window("LazttyWindow")
    assert owner and USER.GetWindow(prompt, 4) == owner, "consent must belong to the attached window"
    check.record("consent dialog visible", label=label, pid=proc.pid)
    texts = wait_until(lambda: consent_texts(check, desktop, prompt, label) or None, 8,
                       f"{label} consent UI Automation contents", interval=.2)
    text = "\n".join(texts)
    assert "shared SSH session" in text and "JavaScript" in text, "missing SSH consent disclosures"
    from distribution_desktop.window import capture_client
    def painted():
        image = capture_client(prompt)
        return image if image.getbbox() else None

    wait_until(painted, 8, "consent paint", interval=.05).save(check.output / f"{label}-prompt.png")
    assert list(check.root.glob("bridge-*")), "test-local SSH adapter was not executed"
    started = time.monotonic()
    if allow:
        assert USER.PostMessageW(prompt, 0x0466, 6, 0)  # TDM_CLICK_BUTTON, IDYES
    else:
        # Accept the default button with Enter; it must be No.
        key(prompt, 0x0D)
    wait_until(lambda: not USER.IsWindow(prompt), 8, "consent dialog dismissed")
    client = Client(proc, wait_until(lambda: window("LazttyWindow"), 15, label))
    check.launches[-1] = client
    marker(check, client, TERMINAL, label + "-terminal")
    check.record("execution consent", label=label, allowed=allow, default="No", pid=proc.pid)
    return client, started


def scenario(check, desktop, recovery):
    name = "ssh-webview-" + secrets.token_hex(4)
    check.profile.write_text("return { font_size = 12 }", encoding="utf-8")
    (check.cwd / "page.html").write_text(PAGE)
    (check.cwd / "assets").mkdir()
    (check.cwd / "assets/script.js").write_text(SCRIPT)
    base = check.root / "LOCALAPPDATA/laztty/ssh-webviews"

    def profiles():
        return {p for p in base.glob("attach-*") if (p / "profile").is_dir()}

    check.env.pop("WEBVIEW2_USER_DATA_FOLDER", None)
    check.env["RUST_LOG"] = "warn,laztty::session_window=debug,laztty::webview_input=debug"
    check.env["LAZTTY_LOG_FILE"] = str(check.output / "window.log")
    check.env["PATH"] = str(check.root) + os.pathsep + check.env["PATH"]
    start_managed_server(check, desktop, "webview", ssh_share=True)
    owner = check.open("direct", ["session", "new", name, "--ssh-share",
                       "--config-file", check.profile, "--cwd", check.cwd, "--",
                       sys.executable, Path(__file__).resolve(), "--fixture"],
                       check.root, foreground=False, desktop=desktop)

    def click_guest(client, label):
        ids = ack_ids(check)
        check.record("directory click started", label=label, pid=client.process.pid)
        verify_click(
            lambda: click(check, client, LOADED, label, expected=(CLICKED, label + "-click")),
            check.cwd, ids[-1], lambda stage, **data: check.record(stage, label=label, **data),
        )
        assert ack_ids(check) == ids, f"{label}: unexpected page ACK during click"

    wait_ack(check, owner, "direct", 1, 25)
    click_guest(owner, "direct")
    assert not profiles()
    denied, _ = guest(check, desktop, name, "denied", False)
    assert not base.exists(), "denial created an SSH UDF"
    check.detach(denied)
    assert not profiles() and count_acks(check) == 1
    previous = set()

    def attach(label):
        expected = count_acks(check) + 1
        allowed, start = guest(check, desktop, name, label, True)
        # JS sets LOADED immediately before calling ack. Keep the same combined
        # budget, but don't synchronously PrintWindow while the bridge is loading.
        wait_ack(check, allowed, label, expected, 18)
        marker(check, allowed, LOADED, label + "-ready", seconds=10)
        elapsed = time.monotonic() - start
        fresh = profiles() - previous
        assert len(fresh) == 1, fresh
        token = next(iter(fresh))
        pids = [child.pid for child in private_webviews(token / "profile")]
        assert pids, "no WebView2 process used this attachment's UDF"
        previous.add(token)
        total = 0
        for entry in token.rglob("*"):
            try:
                if entry.is_file():
                    total += entry.stat().st_size
            except (FileNotFoundError, PermissionError):
                pass
        check.record("directory script and RPC", label=label, browser_pids=pids,
                     profile=token.name, milliseconds=round(elapsed * 1000),
                     bytes=total)
        click_guest(allowed, label)
        return allowed, token, pids

    def retire(allowed, token, label):
        begin = time.monotonic()
        check.detach(allowed)
        wait_until(lambda: not token.exists(), 10, "isolated UDF removed")
        check.record("profile retired", label=label, milliseconds=round((time.monotonic()-begin)*1000))
        marker(check, owner, CLICKED, label + "-direct-retained")
    accepted, live, _ = attach("accepted")
    if recovery:
        parallel, stale, pids = attach("parallel")
        assert profiles() == {live, stale}
        retained = psutil.Process(accepted.process.pid)
        group = [psutil.Process(pid) for pid in pids if psutil.pid_exists(pid)]
        # Only this DesktopProcess handle belongs to the sacrificial guest.
        # Leave WebView2 and the other GUI to shut down on their own.
        assert Path(psutil.Process(parallel.process.pid).exe()) == check.binary
        check.detach(parallel, force=True)
        wait_until(lambda: not any(p.is_running() for p in group), 20,
                   "forced guest's WebView2 processes exited", interval=.05)
        assert stale.is_dir(), "expected an abandoned profile after forced termination"
        replacement, fresh, _ = attach("replacement")
        wait_until(lambda: not stale.exists(), 12, "abandoned UDF retired", interval=.05)
        assert profiles() == {live, fresh} and retained.is_running()
        marker(check, accepted, CLICKED, "concurrent-guest-retained")
        check.record("forced guest recovered", abandoned=stale.name,
                     replacement=fresh.name, retained=live.name)
        retire(replacement, fresh, "replacement")
        assert profiles() == {live}
    retire(accepted, live, "accepted")
    assert not profiles()
    reattached, fresh, _ = attach("reattached")
    retire(reattached, fresh, "reattached")
    assert not profiles()
    check.detach(owner)
    check.cli("close", name, "--ssh-share")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/laztty.exe")
    parser.add_argument("--out", type=Path, default=ROOT / "target/measurements/ssh-webview")
    parser.add_argument("--recovery", action="store_true",
                        help="force-close a second guest and verify safe UDF recovery")
    parser.add_argument("--managed-server", action="store_true",
                        help="run the server in the current Windows job")
    args = parser.parse_args()
    USER.SetProcessDPIAware()
    with TemporaryDirectory(prefix="laztty-ssh-") as tmp:
        root = Path(tmp).resolve()
        subprocess.run(["rustc", "--edition=2024", "-", "-o", str(root / "ssh.exe")],
                       input=SHIM, check=True, text=True, cwd=root)
        with private_desktop() as (desktop, _):
            check = isolated_check(args.binary, root, args.out.resolve())
            check.report["managed_server"] = args.managed_server
            check.report.update(desktop=desktop, transport="local __session-bridge loopback")
            try:
                check.finish(lambda: scenario(check, desktop, args.recovery))
            finally:
                for process in psutil.process_iter(["exe"]):
                    if process.info["exe"] and Path(process.info["exe"]) == check.binary:
                        try:
                            if process.cmdline()[1:] == ["__session-server", "--ssh-share"]:
                                process.kill()
                                process.wait(10)
                        except psutil.NoSuchProcess:
                            pass
                wait_until(lambda: not any(str(root) in " ".join(p.info["cmdline"] or [])
                           for p in psutil.process_iter(["cmdline"])), 15, "fixture shutdown")


if __name__ == "__main__":
    if sys.argv[1:] == ["--fixture"]:
        fixture()
    else:
        main()
