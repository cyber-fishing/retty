#!/bin/sh
# Privileged Linux regression script for `retty-net-helper` (#36, #37, #38, #33).
# Exercises real `clang -target bpf`, `bpftool prog loadall`, cgroup v2 attach/detach
# for all 7 hooks (connect4, sock_ops, sendmsg4, recvmsg4, connect6, sendmsg6, recvmsg6),
# and live `retty-net-helper serve` + `status --json` without modifying global routing
# or `/usr/local/bin`.
set -eu

if [ "$(id -u)" -ne 0 ]; then
    echo "test-net-helper-privileged.sh must be run as root (with cgroup v2 + bpffs + clang + bpftool)" >&2
    exit 1
fi

BIN="${RETTY_NET_HELPER_BIN:-target/release/retty-net-helper}"
if [ ! -x "$BIN" ]; then
    echo "missing executable $BIN (build with: cargo build --release -p retty-net-helper --locked)" >&2
    exit 1
fi

TMP_DIR="$(mktemp -d /tmp/retty-helper-priv.XXXXXX)"
CG_ROOT="/sys/fs/cgroup/retty-priv-test-$$"
PIN_DIR="/sys/fs/bpf/retty_priv_test_$$"
SOCK="$TMP_DIR/helper.sock"
OBJ="$TMP_DIR/retty_cgroup_redirect.o"
PID=""

cleanup() {
    if [ -n "$PID" ]; then
        kill "$PID" 2>/dev/null || true
        wait "$PID" 2>/dev/null || true
    fi
    rm -rf "$PIN_DIR" "$TMP_DIR"
    rmdir "$CG_ROOT" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

clang -O2 -g -target bpf -Wall -Werror \
    -I/usr/include/x86_64-linux-gnu -I/usr/include/aarch64-linux-gnu \
    -c net-helper/bpf/retty_cgroup_redirect.c -o "$OBJ"

# Verify ELF sections (#36)
readelf -SW "$OBJ" | grep -q "sockops"
if readelf -SW "$OBJ" | grep -q "cgroup/sock_ops"; then
    echo "FAIL: invalid section cgroup/sock_ops present" >&2
    exit 1
fi

"$BIN" serve --socket "$SOCK" --cgroup-root "$CG_ROOT" --bpf-obj "$OBJ" --pin-dir "$PIN_DIR" &
PID="$!"

ready=0
for _ in $(seq 1 40); do
    if STATUS="$("$BIN" status --json --socket "$SOCK" 2>/dev/null)"; then
        if printf '%s' "$STATUS" | grep -q '"ebpf_ready":true'; then
            ready=1
            echo "PASS privileged eBPF load+attach: $STATUS"
            break
        fi
    fi
    sleep 0.1
done

if [ "$ready" -ne 1 ]; then
    echo "FAIL: retty-net-helper did not reach ebpf_ready=true" >&2
    exit 1
fi
