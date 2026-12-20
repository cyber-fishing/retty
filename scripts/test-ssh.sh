#!/bin/sh
# Run as a regular Linux user. Never uses the user's keys, known_hosts or remote directory.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d /tmp/retty-test.XXXXXXXX)
trap 'if [ -n "${server:-}" ]; then kill "$server" 2>/dev/null || :; wait "$server" || :; fi; rm -rf "$tmp"' EXIT
port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
ssh-keygen -q -N '' -t ed25519 -f "$tmp/host"
ssh-keygen -q -N '' -t ed25519 -f "$tmp/key"
echo "[127.0.0.1]:$port $(cat "$tmp/host.pub")" > "$tmp/known_hosts"
cat > "$tmp/client" <<EOF
Host retty-test retty-transfer
    HostName 127.0.0.1
    Port $port
    User $(id -un)
    IdentityFile $tmp/key
    IdentitiesOnly yes
    UserKnownHostsFile $tmp/known_hosts
    GlobalKnownHostsFile /dev/null
    StrictHostKeyChecking yes
EOF
filter=loopback_ssh
cp scripts/test-ssh-link.py "$tmp/link.py"
if test "${RETTY_TEST_SLOW_LINK:-0}" = 1 || test "${RETTY_TEST_COMPRESSION:-0}" = 1; then
    printf '    ProxyCommand python3 -u %s/link.py %s\n' "$tmp" "$port" >> "$tmp/client"
    filter=loopback_ssh_interrupted_transfer
else
    # Keep the interruption test's 64 MiB transfer in flight through the UI
    # actions on fast loopback links. Other tests still use the direct path.
    cat >> "$tmp/client" <<EOF
Host retty-transfer
    ProxyCommand env RETTY_TEST_DELAY_MS=0 RETTY_TEST_DOWNLOAD_BPS=8388608 python3 -u $tmp/link.py $port
EOF
fi
mkdir -m 700 "$tmp/home"
cat > "$tmp/sshd" <<EOF
Port $port
SetEnv HOME=$tmp/home SHELL=/bin/sh
ListenAddress 127.0.0.1
AllowUsers $(id -un)
HostKey $tmp/host
AuthorizedKeysFile $tmp/key.pub
StrictModes no
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
PermitRootLogin no
AllowTcpForwarding yes
AllowStreamLocalForwarding yes
Subsystem sftp internal-sftp
PidFile $tmp/sshd.pid
EOF
/usr/sbin/sshd -D -e -f "$tmp/sshd" > "$tmp/log" 2>&1 &
server=$!
for i in $(seq 1 40); do
    test -f "$tmp/sshd.pid" && break
    sleep .05
done
ssh -F "$tmp/client" -o BatchMode=yes retty-test true || { cat "$tmp/log";exit 1; }
export RETTY_TEST_SSH_CONFIG=$tmp/client RETTY_TEST_REMOTE_DIR="$tmp/remote dir"
if test "${RETTY_TEST_COMPRESSION:-0}" = 1; then
    python3 -u scripts/test-ssh-compression.py
    exit
fi
if test "${RETTY_TEST_NATIVE_SSH:-0}" = 1; then
    # A production desktop infers the install path from the SSH account's
    # home. Verify the test-only value first, before launching the client.
    if test "$(ssh -F "$tmp/client" -o BatchMode=yes retty-test 'printf "%s" "$HOME"')" != "$tmp/home"; then
        echo "sshd did not apply the temporary HOME" >&2
        exit 1
    fi
    RETTY_TEST_SSH_HOME=$tmp/home scripts/test-desktop.py
fi
profile=debug
set --
if test "${RETTY_PERF_MODE:-}" = ssh; then
    filter=terminal_output_performance_budget
    if test "${RETTY_PERF_RELEASE:-0}" = 1; then
        set -- --release
        profile=release
    fi
fi
cargo build -p retty-daemon -p retty-net-helper --locked "$@"
export RETTY_TEST_RELAY_BIN="$(pwd)/${CARGO_TARGET_DIR:-target}/$profile/retty-daemon"
export RETTY_TEST_REAL_HELPER_BIN="$(pwd)/${CARGO_TARGET_DIR:-target}/$profile/retty-net-helper"
# A release from an older checkout can be present in target/release. Default
# the isolated fixture to the just-built native server unless testing a package.
if test -z "${RETTY_DAEMON_DIR:-}"; then
    mkdir "$tmp/current"
    payload="$tmp/current/retty-daemon-linux-$(uname -m)"
    cp "$RETTY_TEST_RELAY_BIN" "$payload"
    # Each new host hashes and uploads its own copy before the shell can
    # start. Omit debug sections only from this disposable deployment copy.
    if test "$profile" = debug && command -v strip >/dev/null; then
        strip --strip-debug "$payload"
        test "$("$payload" --version)" = "$("$RETTY_TEST_RELAY_BIN" --version)"
    fi
    export RETTY_DAEMON_DIR="$tmp/current"
fi
# Simulate a previous build without maintaining a second source tree. Only the
# embedded, fixed-length build fingerprint changes; the daemon stays compatible.
# An explicit older binary still takes precedence for cross-protocol testing.
if test -z "${RETTY_TEST_DAEMON_PREVIOUS:-}" && test -z "${RETTY_TEST_DAEMON_V4:-}"; then
    daemon_bin=${CARGO_TARGET_DIR:-target}/$profile/retty-daemon
    build=$("$daemon_bin" --version)
    cp "$daemon_bin" "$tmp/previous-daemon"
    python3 - "$tmp/previous-daemon" "$build" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
build = sys.argv[2].encode()
previous = build[:-1] + (b"0" if build[-1:] != b"0" else b"1")
data = path.read_bytes()
if data.count(build) < 1:
    raise SystemExit("could not locate the daemon build fingerprint")
path.write_bytes(data.replace(build, previous))
PY
    test "$("$tmp/previous-daemon" --version)" != "$build"
    export RETTY_TEST_DAEMON_PREVIOUS="$tmp/previous-daemon"
fi
cargo test --locked -p retty "$@" "$filter" -- --ignored --nocapture --test-threads=1 || { cat "$tmp/log";exit 1; }
