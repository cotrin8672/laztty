# Orzma APC v2: transport observations

This page records observations, not a list of supported platforms. The probe
uses a private POSIX terminal and a fixed widget; it does not start WebView2
or send page events. The "reply" is a fixed, correlated reply from the *test
driver*, not a claim that a remote laztty authenticates an application.

| Path | APC query / registration out | Query reply back | Placeholder, combining marks, palette 42 / underline 7 | Status |
| --- | --- | --- | --- | --- |
| POSIX direct PTY | both observed | observed | all observed | Verified in the Linux fixture |
| OpenSSH 10.0p2 loopback, no remote PTY (`-T`) | both observed | observed | all observed | Verified byte transport, **not** an interactive terminal test |
| OpenSSH 10.0p2 loopback, interactive PTY (`-tt`) | not measured | not measured | not measured | OpenSSH authenticated, but this unprivileged runner could not allocate a usable logged-in remote PTY |
| tmux 3.5a, default/off | not measured | not measured | not measured | The isolated runner denied the tmux socket before the child ran |
| tmux 3.5a, explicit passthrough/on | not measured | not measured | not measured | Same runner restriction; no bypass attempted |
| OpenSSH interactive PTY + tmux | not measured | not measured | not measured | Remote PTY did not start |
| Windows distribution / ConPTY / WebView2 | not measured by this driver | not measured | not measured | Separate real-binary and real-window validation required |

The direct and `-T` rows observed the same sequence in both directions. The
native Linux Ghostty conformance suite independently checks that the marker
cells actually project the expected Orzma rectangle. A green transport row
does not by itself validate a GUI, grant permission to render, or grant
the terminal program access to local assets or user input.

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
The results table above is not changed until an actual hosted run is available.

## Reproduce on a permitted Linux runner

```sh
python3 tools/orzma_transport_probe.py --mode local
python3 tools/orzma_transport_probe.py --mode tmux
python3 tools/orzma_transport_probe.py --mode tmux-passthrough
```

The tmux cases need tmux 3.5a or compatible and a permitted UNIX socket. Each uses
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
