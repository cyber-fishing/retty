# FAQ & Troubleshooting

## Installation & Platforms

### macOS says Retty is "damaged" or from an unidentified developer

macOS releases currently use ad-hoc local signing (unnotarized). Downloading a `.dmg` in a browser attaches `com.apple.quarantine`, causing Gatekeeper to block launch.

Install or update via Homebrew Cask or the one-line terminal script (both verify SHA-256 strictly before clearing quarantine):

```bash
brew install --cask cyber-fishing/tap/retty
# Or without Homebrew:
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash
```

If you already downloaded and dragged `/Applications/Retty.app` manually, verify its `.sha256` file and clear quarantine:

```bash
xattr -dr com.apple.quarantine /Applications/Retty.app
```

### How does the Windows build differ from macOS and Linux?

Windows supports native ConPTY (PowerShell / `cmd.exe`), system OpenSSH sessions, pages, split panes, custom shortcuts, modern terminal protocols, and auto-updates. Because `retty-daemon`, Unix domain sockets, and OpenSSH ControlMaster rely on Unix primitives, **managed daemons, bidirectional Inbox, and reverse network sharing are currently Unix desktop only**.

### Does updating Retty terminate my background shells?

No. Closing the desktop window to update `Retty.app` or the Linux `.deb` leaves `retty --daemon` and remote `~/.retty/remote/daemon` running. When the new version reconnects to a Protocol 7–16 daemon with active terminals, Retty retires and upgrades the control core while existing `pty-holder` processes keep your shells intact.

---

## Remote SSH & Managed Daemon

### Does my remote server need Rust, root, or systemd?

No. macOS and Linux desktop packages embed static musl Linux `retty-daemon` binaries (`x86_64` and `aarch64`). On first SSH connect, Retty detects the remote architecture, verifies SHA-256, and installs atomically under `~/.retty/remote/` without touching system directories or shell rc files.

### Why did a server stop reconnecting automatically?

`RecoveryCore` retries transport drops with `1 / 2 / 5 / 10 / 30 / 60s` backoff, but intentionally stops retrying when:
1. You explicitly disconnected the host;
2. SSH authentication failed (missing key, passphrase, or 2FA prompt);
3. Host key verification failed.

Reconnect manually after resolving authentication or confirming `ssh <host>` works cleanly.

### Can I disable SSH compression on fast links or pre-compressed data?

Yes. New SSH sessions enable lossless OpenSSH compression by default; launch Retty with `RETTY_SSH_COMPRESSION=0` to disable it.

---

## Port Forwarding & Network Sharing

### Clicking `localhost:8080` did not open a tunnel

Check two requirements:
1. Include a URL scheme (`http://localhost:8080` or `https://127.0.0.1:8443`); bare `localhost:8080` text is not matched as a URL.
2. Ensure the remote service is actually listening; refused connections report their diagnostic error in the forwarding drawer.

### Why do some remote tools ignore "Share Local Network"?

The default unprivileged `Env` driver works via `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY=socks5h://...` (requiring `AllowTcpForwarding` in remote `sshd_config`), so tools that ignore proxy env vars bypass it.

On Linux servers, you can opt in to session-scoped cgroup v2 eBPF transparent bridging:

```bash
sudo retty-net-helper install
```

It never modifies global `iptables` or `/etc/resolv.conf`, and can be removed anytime with `sudo retty-net-helper uninstall` (or disabled via `sudo systemctl disable --now retty-net-helper`).

### `sudo retty-net-helper install` fails with `missing prerequisites for eBPF helper: bpftool`

`retty-net-helper` never invokes system package managers automatically. Install the eBPF toolchain on the target Linux host and retry:

```bash
# Ubuntu (include linux-tools-$(uname -r) alongside linux-tools-common)
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev linux-tools-common "linux-tools-$(uname -r)"

# Debian 12+
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev bpftool

# Fedora / RHEL / Rocky / Alma
sudo dnf install -y clang kernel-headers bpftool

# Arch Linux
sudo pacman -S clang linux-api-headers bpf
```

If `bpftool` is installed outside `/usr/{sbin,bin}` and `/usr/local/{sbin,bin}`, symlink it first: `sudo ln -sf "$(command -v bpftool)" /usr/local/bin/bpftool`. See [Prerequisites](/en/guide/networking#prerequisites) for all 6 checks and custom Ubuntu kernel tips.

---

## Agent Scratchpad & Diagnostics

### My agent replies are not appearing in Scratchpad

Run diagnostics inside the affected Retty terminal:

```bash
retty context --json
retty verify --json
```

Verify that:
- The shell inherits `RETTY_SOCKET`, `RETTY_CLI`, and `RETTY_SESSION_ID`;
- Your agent wired `retty hook stop` per `retty skill --setup` (or falls back to `retty note`);
- Subagent invocations are intentionally skipped by the daemon so they cannot overwrite the parent conversation Scratchpad.

### Where are caches and configs stored?

- **Paste/file cache**: `~/.retty/cache/` (`8 GiB` cap, 24-hour auto-expiry), safe to clear manually.
- **Desktop config**: `~/.config/retty` (macOS/Linux) or `%LOCALAPPDATA%\Retty` (Windows); set `RETTY_CONFIG_DIR` for an isolated test profile.
- File bugs with `retty --version`, OS version, and reproduction steps at [GitHub Issues](https://github.com/cyber-fishing/retty/issues).
