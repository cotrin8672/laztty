#!/usr/bin/env bash
# Run only on a fresh GitHub-owned Ubuntu VM, never on a developer's machine.
set -euo pipefail

if [[ "${RUNNER_ENVIRONMENT:-}" != github-hosted || "${RUNNER_OS:-}" != Linux ]]; then
  echo "The loopback SSH fixture requires a GitHub-hosted Linux VM." >&2
  exit 1
fi

out="$RUNNER_TEMP/orzma-transport"
mkdir -p "$out"
work=$(mktemp -d "$RUNNER_TEMP/orzma-loopback.XXXXXX")
chmod 700 "$work"
cleanup() {
  local pid
  if [[ -s "$work/sshd.pid" ]]; then
    read -r pid < "$work/sshd.pid"
    if [[ "$pid" =~ ^[1-9][0-9]*$ ]]; then
      sudo -n kill -TERM "$pid" || true
    fi
  fi
  if [[ -f "$work/sshd.log" ]]; then
    sudo -n cat "$work/sshd.log" > "$out/sshd.log" || true
  fi
  rm -rf -- "$work"
}
trap cleanup EXIT
# The Ubuntu image's ssh package already supplies the standard OpenSSH daemon.
test -x /usr/sbin/sshd
# This is OpenSSH's volatile runtime directory, not an sshd configuration.
if [[ ! -d /run/sshd ]]; then
  sudo -n install -d -o root -g root -m 0755 /run/sshd
fi

runner=$(id -un)
port=$(python3 - <<'PYPORT'
import socket
with socket.socket() as endpoint:
    endpoint.bind(("127.0.0.1", 0))
    print(endpoint.getsockname()[1])
PYPORT
)
ssh-keygen -q -t ed25519 -N '' -f "$work/host"
ssh-keygen -q -t ed25519 -N '' -f "$work/client"
awk -v port="$port" '{print "[127.0.0.1]:" port, $1, $2}' "$work/host.pub" > "$work/known_hosts"
cat > "$work/sshd_config" <<EOF
AddressFamily inet
ListenAddress 127.0.0.1
Port $port
HostKey $work/host
PidFile $work/sshd.pid
AuthorizedKeysFile $work/client.pub
AllowUsers $runner
PermitRootLogin no
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
PubkeyAuthentication yes
UsePAM yes
PermitTTY yes
StrictModes yes
DisableForwarding yes
PermitTunnel no
PermitUserEnvironment no
PermitUserRC no
EOF
cat > "$work/ssh_config" <<EOF
Host orzma-probe
    HostName 127.0.0.1
    Port $port
    User $runner
    IdentityFile $work/client
    IdentitiesOnly yes
    IdentityAgent none
    UserKnownHostsFile $work/known_hosts
    GlobalKnownHostsFile /dev/null
    StrictHostKeyChecking yes
    ForwardAgent no
    ControlMaster no
    ConnectTimeout 2
EOF

sudo -n /usr/sbin/sshd -t -f "$work/sshd_config"
sudo -n /usr/sbin/sshd -E "$work/sshd.log" -f "$work/sshd_config"
ssh -V
tmux -V
# Confirm host-key verification, fixture-key authentication and a real remote PTY
# before running the protocol. An infrastructure failure is not "APC filtered".
for (( attempt=1; ; attempt++ )); do
  if ssh -tt -F "$work/ssh_config" -o BatchMode=yes orzma-probe 'test -t 0 && test -t 1'; then
    break
  fi
  if (( attempt == 5 )); then
    echo "Loopback OpenSSH did not start an authenticated remote PTY." >&2
    exit 1
  fi
  sleep 0.2
done
for mode in local ssh-pipe ssh tmux tmux-passthrough ssh-tmux ssh-tmux-passthrough; do
  python3 tools/orzma_transport_probe.py --mode "$mode" --ssh-config "$work/ssh_config" |
    tee "$out/$mode.json"
done
PYTHONPATH=tools python3 - "$out" <<'PYREPORT'
import json
import sys
from pathlib import Path

from orzma_transport_probe import hosted_transport_failures

report = Path(sys.argv[1])
observations = [json.loads(source.read_text()) for source in sorted(report.glob("*.json"))]
if failures := hosted_transport_failures(observations):
    raise SystemExit("\n".join(failures))
PYREPORT
