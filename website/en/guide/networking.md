# Port Forwarding, Sharing & Mesh

Retty's networking layer combines `#![forbid(unsafe_code)]` crate `retty-net` with the optional, isolated Linux cgroup v2 eBPF helper `retty-net-helper`, covering local port forwarding, per-machine network sharing, and cross-machine peer mesh without manual tunnel scripts.

---

## On-Demand & Manual Port Forwarding

When remote output prints `http://localhost:3000`, `http://127.0.0.1:8080`, `http://0.0.0.0:5173`, `http://[::1]:8000`, or an `OSC 8` hyperlink targeting loopback:

1. Click the link (or `⌘/Ctrl + Click` when configured) and Retty classifies the loopback target automatically.
2. Retty binds exclusively on desktop `127.0.0.1`, preferring the same remote port and falling back to an OS-assigned port if busy—without probing whatever local service already owns that port.
3. Traffic tunnels over a dedicated network OpenSSH ControlMaster (separated from interactive terminal and file channels) via `ssh -W`, opening your browser to the rewritten URL while preserving path, query string, fragment, and optionally `localhost` hostname for TLS certificates and cookies.

### Manual Port Forwarding (Databases, RPC & Non-HTTP Services)

For services that never print a clickable URL—such as PostgreSQL (`5432`), Redis (`6379`), gRPC, or internal hosts—open **Activity → Connections → Port forwarding → + Add forward**:

- Enter a remote `<port>` or `<host>:<port>` (e.g. `5432` or `10.0.0.8:6379`) plus an optional pinned local port (leave blank for auto).
- Manual forwards start **pinned** automatically so they stay open across idle periods, and enforce strict self-loop guards against forwarding a local listener back onto itself.

### Auto-Reap Lease Policy

| Parameter | Default | Behavior |
| --- | --- | --- |
| Idle lease | `15 min` | Unpinned tunnels with zero active connections close automatically after idle expiry |
| Reap interval | `5 s` | Low-overhead background sweep |
| Half-close grace | `30 s` | After one side sends EOF, the peer gets at most 30 s before cleanup |

- Long-lived WebSocket, SSE, and HTTP keep-alive connections keep their tunnel alive continuously.
- Pin frequently used tunnels in the forwarding drawer so they never expire.
- New SSH connections enable lossless OpenSSH compression by default (set `RETTY_SSH_COMPRESSION=0` to disable).

---

## Per-Machine Local Network Sharing

Enable **Share Local Network** per machine to let remote tools reach the internet through your desktop's network via SSH `-R` reverse mixed proxy (deterministic per-machine remote port in `127.0.0.1:20000..30000`, warnings only on failure—never drops the shell).

Driver selection is governed by zero-I/O state machine `NetworkModeCore`:

| Driver | Mechanism | Privileges | Best for |
| --- | --- | --- | --- |
| **`Env` (default unprivileged fallback)** | Injects `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` (`socks5h://127.0.0.1:<port>`) and `NO_PROXY` into managed sessions | None | Standard Linux/macOS hosts running `curl`, Git, Go, Python, Node, etc. |
| **`eBPF` (optional Linux transparent bridge)** | Uses `retty-net-helper` to attach per-session cgroup BPF redirection + Fake-IP DNS (`198.18.0.0/15`) | Explicit one-time `sudo retty-net-helper install` | Binaries or build tools that ignore proxy env vars, without affecting non-Retty processes |

::: warning Why `Auto` never silently falls back to global TUN
Under `Auto`, `NetworkModeCore` upgrades to session-scoped `eBPF` only when an installed `retty-net-helper` probes healthy, and otherwise degrades cleanly to unprivileged `Env`. It never silently activates global TUN so `sudo`, host `127.0.0.1` semantics, and existing VPNs/proxies (such as Tailscale or `dae`) remain intact.
:::

### Isolation Guarantees (`retty-net-helper`)

- Separate Linux binary, completely decoupled from `retty-daemon`; enabled only via explicit `sudo retty-net-helper install` (never invokes a distro package manager).
- **Never modifies global `iptables`, `nftables`, or `/etc/resolv.conf`**.
- Scopes all BPF hooks strictly to `/sys/fs/cgroup/retty.slice/session-<uid>-<id>`, bypassing loopback (`127.0.0.0/8`, `::1`), RFC1918 private ranges, link-local, and multicast by default.
- Authorizes every RPC via kernel `SO_PEERCRED` and `/proc/<pid>` UID verification.

#### Prerequisites

`sudo retty-net-helper install` verifies these 6 Linux prerequisites before modifying anything and exits with a diagnostic if any are missing:

| Prerequisite | Checked Path / Requirement | Purpose |
| --- | --- | --- |
| **cgroup v2** | `/sys/fs/cgroup/cgroup.controllers` | Unified cgroup v2 hierarchy (default on modern systemd distros) |
| **bpffs** | `/sys/fs/bpf` | Mounted BPF filesystem directory |
| **`clang`** | `/usr/bin/clang` or `/usr/local/bin/clang` | Compiles the session cgroup eBPF object at install time |
| **`bpftool`** | `/usr/sbin/bpftool`, `/sbin/bpftool`, `/usr/bin/bpftool`, or `/usr/local/{sbin,bin}/bpftool` | Loads, attaches, and detaches cgroup BPF programs (`bpftool v5.15+`) |
| **Linux UAPI headers** | `/usr/include/linux/bpf.h` | Provides kernel BPF structs and constants |
| **systemd** | `/usr/bin/systemctl` or `/bin/systemctl` | Manages the `retty-net-helper` systemd unit |

Install the toolchain per distribution:

```bash
# Ubuntu (install linux-tools-$(uname -r) too; linux-tools-common alone only installs a kernel-matched wrapper)
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev linux-tools-common "linux-tools-$(uname -r)"

# Debian 12+
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev bpftool

# Fedora / RHEL / Rocky / Alma
sudo dnf install -y clang kernel-headers bpftool

# Arch Linux
sudo pacman -S clang linux-api-headers bpf
```

Verify `bpftool` runs and install (or uninstall anytime):

```bash
bpftool --version
sudo retty-net-helper install

# Remove the systemd service and pinned BPF maps/programs
sudo retty-net-helper uninstall
```

::: tip Custom `bpftool` paths & custom Ubuntu kernels
- `retty-net-helper` checks `/usr/sbin`, `/sbin`, `/usr/bin`, `/usr/local/sbin`, and `/usr/local/bin` for `bpftool` (not arbitrary `PATH` entries). If your `bpftool` lives elsewhere, symlink it first: `sudo ln -sf "$(command -v bpftool)" /usr/local/bin/bpftool`.
- On Ubuntu with custom/cloud kernels where no exact `linux-tools-$(uname -r)` package exists, install `linux-tools-generic`, symlink `/usr/lib/linux-tools/*/bpftool` to `/usr/sbin/bpftool`, and confirm `bpftool --version` succeeds.
:::

---

## Cross-Machine Peer Mesh

When multiple managed servers connect to Retty (or via Mesh Relay), inspect peers, run remote commands, or transfer files peer-to-peer without configuring server-to-server SSH keys:

```bash
retty peers --json
retty exec <node> -- nvidia-smi
retty send --to <node> -- ./checkpoint.pt
```
