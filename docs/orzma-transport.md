# Orzma APC v2: transport observations

This page records observations, not a list of supported platforms. The probe
uses a private POSIX terminal and a fixed widget; it does not start WebView2
or send page events. The "reply" is a fixed, correlated reply from the *test
driver*, not a claim that a remote laztty authenticates an application.

This measures APC passing through a terminal's SSH or tmux transport. It
does not test `laztty session attach --via-ssh`: the shared session server
interprets APC in its pane, then sends placements and document bytes to the
authenticated GUI over the session connection. See the
[separate Windows test criteria](validation.md#orzma-v2-の検証).

The [GitHub-hosted Ubuntu 24.04 run](https://github.com/cotrin8672/laztty/actions/runs/50527859661) measured OpenSSH 9.6p1 and tmux 3.4. All seven child processes completed.

| Path | APC query / registration out | Synthetic query reply back | Marker + combining marks | Foreground / underline |
| --- | --- | --- | --- | --- |
| Direct POSIX PTY | both observed | observed | preserved | 42 / 7 |
| OpenSSH, no remote PTY (`-T`) | both observed | observed | preserved | 42 / 7 |
| OpenSSH, interactive PTY (`-tt`) | both observed | observed | preserved | 42 / 7 |
| tmux, passthrough off | neither observed | not observed | preserved | 42 / not observed |
| tmux, passthrough on | both observed | observed | preserved | 42 / not observed |
| Interactive OpenSSH + tmux, passthrough off | neither observed | not observed | preserved | 42 / not observed |
| Interactive OpenSSH + tmux, passthrough on | both observed | observed | preserved | 42 / not observed |

No DCS wrapper remained in the observed output. Both tmux settings used the
same DCS-wrapped APC bytes. Enabling passthrough restored APC and the reply in
this fixture, but did not preserve underline color. That color carries the
placement ID used by the probe's marker encoding, so these results do not
establish end-to-end virtual placement through tmux.

The native Linux Ghostty conformance suite independently checks that the
marker cells project the expected Orzma rectangle. A
[separate Windows smoke test](https://github.com/cotrin8672/laztty/actions/runs/50520472746)
confirmed that a virtual placement displayed and disappeared on delete with
packaged ConPTY and WebView2. That used an earlier Windows development build, not a GUI
test over SSH or tmux.

## GitHub-hosted transport check

The transport-only workflow uses the standard Ubuntu 24.04 VM, a one-shot
OpenSSH instance bound to IPv4 loopback, and new host and client keys for that
job. It does not change the system SSH configuration or use account keys from
elsewhere. The fixture requires successful authentication and a real remote
PTY before it measures the protocol. The output artifact contains the seven
JSON observations and the test server log, not the temporary keys.

Direct and SSH runs must preserve both directions, the Unicode marker bytes
and the foreground/underline indices 42 and 7. For tmux, both passthrough
settings must complete the fixture; the report records success or loss of each
APC, the reply, any retained DCS wrapper, and the two color indices separately.
A completed tmux row is not a promise that its APC, reply or style survived.

## Reproduce on a permitted Linux runner

```sh
python3 tools/orzma_transport_probe.py --mode local
python3 tools/orzma_transport_probe.py --mode tmux
python3 tools/orzma_transport_probe.py --mode tmux-passthrough
```

The tmux cases need tmux with `allow-passthrough` support and a permitted UNIX socket. Each uses
a private one-shot server, with no user config loaded, and deletes it afterward.
One case sets `allow-passthrough off` and the other sets it to `on`. Both send
the same DCS-wrapped APC, so only the tmux option changes. Results distinguish a
completed fixture with no APC from a fixture that never started. Do not read
missing booleans in an incomplete row as proof that tmux dropped bytes.

For an isolated, host-key-verified OpenSSH server already bound to loopback,
prepare a separate OpenSSH client config for alias `orzma-probe`. Keep public-key
authentication and strict host-key verification enabled, and point to that
fixture's verified known-hosts file. The observer forces loopback and disables
proxying. The same script, Python executable, and (for the tmux modes) tmux
executable/configuration path must be reachable in that loopback fixture.

```sh
python3 tools/orzma_transport_probe.py --mode ssh-pipe --ssh-config /path/to/fixture-config
python3 tools/orzma_transport_probe.py --mode ssh --ssh-config /path/to/fixture-config
python3 tools/orzma_transport_probe.py --mode ssh-tmux --ssh-config /path/to/fixture-config
python3 tools/orzma_transport_probe.py --mode ssh-tmux-passthrough --ssh-config /path/to/fixture-config
```

## Not in this change

- **`t=f`:** Direct transfer (`t=d`) is enough here. Being able to carry APC over
  a transport does not authorize the host to open filenames from that transport.
  Keep `t=f` unsupported until there is per-file, local, explicit user approval
  and an independently verified local ownership path. Do not advertise it
  based on an environment variable, a filename, or successful tunneled APC.
- **Application events (`a=e`, PR4):** Receiving a query response on PTY input
  proves only that bytes reached a shared stream; it does not identify which
  application receives them. No tested transport provides an app-exclusive,
  authenticated recipient over ordinary PTY input. The existing authenticated
  socket bridge remains separate and unchanged, without automatic fallback. A
  future implementation must first establish a dedicated, user-approved app
  receive path that can bind ownership and page generation and revoke it on
  closure or disconnect. Reusing framing or parsing alone is not authorization.
- No TUI-specific code, bindings or dependencies are required by the fixture
  or the product.
