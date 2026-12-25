# Install, Update & Quick Start

Retty ships native installers and portable archives for **macOS (`arm64` / `x86_64`)**, **Linux (`x86_64` / `arm64`)**, and **Windows (`x86_64`)**, each accompanied by individual `.sha256` sidecars and a release `SHA256SUMS.txt`.

| Platform | Architecture | Installer | Portable | Support scope |
| --- | --- | --- | --- | --- |
| **macOS** | `arm64` / `x86_64` | `Retty-<ver>-<arch>.dmg` | `retty-macos-<arch>.tar.gz` | Full feature set (local & remote daemons, Scratchpad, Inbox, forwarding/sharing, Mesh) |
| **Linux** | `x86_64` / `arm64` | `retty_<ver>_<amd64\|arm64>.deb` | `retty-linux-<arch>.tar.gz` | Full feature set + optional `retty-net-helper` Linux cgroup v2 eBPF bridge |
| **Windows** | `x86_64` | `Retty-<ver>-windows-x86_64.msi` | `Retty-<ver>-windows-x86_64.zip` | Native ConPTY (PowerShell / `cmd.exe`) + system OpenSSH; managed daemon, Inbox, and reverse sharing are Unix desktop only |

---

## macOS (Homebrew Recommended / One-Line Script)

macOS releases currently use ad-hoc local signing (unnotarized). Downloading a `.dmg` in a browser attaches `com.apple.quarantine` and triggers Gatekeeper warnings.

### Option 1: Homebrew Cask (Recommended)

Install from the official tap [cyber-fishing/homebrew-tap](https://github.com/cyber-fishing/homebrew-tap). Homebrew verifies the pinned dual-arch SHA-256, installs `/Applications/Retty.app`, links the `retty` CLI onto your `PATH`, and clears quarantine after verification:

```bash
brew install --cask cyber-fishing/tap/retty

# Upgrade later
brew upgrade --cask retty

# Uninstall (leaves settings, scratchpads, and background daemons untouched)
brew uninstall --cask retty
```

### Option 2: Zero-Dependency Installer Script

If you do not use Homebrew, install or update in place with the public script:

```bash
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash
```

Source: [scripts/install-macos.sh](https://github.com/cyber-fishing/retty/blob/main/scripts/install-macos.sh). The script:

1. Detects `arm64` vs `x86_64` and queries the official `cyber-fishing/retty` latest stable release over HTTPS (rejecting drafts and prereleases).
2. Skips work if `/Applications/Retty.app` already matches the latest version.
3. Downloads `.dmg` and `.sha256`, verifying both the SHA-256 sidecar and the GitHub API digest.
4. Verifies the desktop GUI window is closed (**background `retty --daemon` processes and persistent shells remain untouched**), runs `codesign --verify --deep --strict`, and atomically swaps `Retty.app` with rollback on failure.
5. Symlinks `Retty.app/Contents/MacOS/retty` to `/usr/local/bin/retty` (falling back to `~/.local/bin/retty`).

### Useful options

```bash
# Preview version, URLs, and target paths without writing anything
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash -s -- --dry-run

# Pin a specific stable tag
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash -s -- --version v1.7.0

# Remove Retty.app and CLI symlink (never touches settings, scratchpads, or running daemons)
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash -s -- --uninstall
```

### Manual DMG install

Download the matching `.dmg` and `.sha256` from [GitHub Releases](https://github.com/cyber-fishing/retty/releases/latest), verify the checksum, copy `Retty.app` to `/Applications`, and clear quarantine if prompted:

```bash
shasum -a 256 -c Retty-*-arm64.dmg.sha256
xattr -dr com.apple.quarantine /Applications/Retty.app
```

---

## Linux (DEB & Portable Archive)

Download from [GitHub Releases](https://github.com/cyber-fishing/retty/releases/latest) (the `.deb` includes `/usr/bin/retty`, `/usr/bin/retty-daemon`, `/usr/bin/retty-net-helper`, and desktop integration):

```bash
# Debian / Ubuntu
sha256sum -c retty_1.7.0_amd64.deb.sha256
sudo apt install ./retty_1.7.0_amd64.deb

# Generic Linux tarball
sha256sum -c retty-linux-x86_64.tar.gz.sha256
tar -xzf retty-linux-x86_64.tar.gz
```

---

## Windows (MSI & Portable ZIP)

Download `Retty-<version>-windows-x86_64.msi` (per-user installer with clean upgrade/uninstall) or `Retty-<version>-windows-x86_64.zip` from [GitHub Releases](https://github.com/cyber-fishing/retty/releases/latest):

```powershell
Get-FileHash .\Retty-1.7.0-windows-x86_64.msi -Algorithm SHA256
```

::: info Built-in updater
Retty checks GitHub Releases in the background by default (configurable under **Settings → Behavior**) and verifies SHA-256 digests, versions, and signatures before applying updates. You can also run:
```bash
retty --check-update
retty --update
```
:::

---

## Building from Source

Requires a recent stable Rust toolchain (`--locked` against `Cargo.lock`). macOS needs Xcode Command Line Tools; Linux DEB packaging needs `dpkg-dev` and `desktop-file-utils`; Windows MSI packaging needs Rust MSVC, Windows SDK, and WiX 3.

```bash
git clone https://github.com/cyber-fishing/retty.git
cd retty

# Build and launch immediately (macOS / Linux)
./run.sh

# Build installers and SHA-256 checksums only
./scripts/build-macos.sh --dmg
./scripts/build-linux.sh
./scripts/build-windows.ps1
```

---

## Essential Shortcuts

All shortcuts can be searched, rebound, and conflict-checked in **Settings → Shortcuts** (core shell control chords such as bare `Ctrl+C`, `Ctrl+D`, and `Ctrl+Z` remain protected).

| Action | macOS | Linux / Windows |
| --- | --- | --- |
| Settings | `⌘ ,` | `Ctrl ,` |
| Page overview & command palette | `⌘ K` | `Ctrl Shift K` |
| Clear terminal scrollback | `⇧ ⌘ K` | `Ctrl Alt K` |
| New page | `⌘ N` | `Ctrl Shift N` |
| New / close terminal | `⌘ T` / `⌘ W` | `Ctrl Shift T` / `W` |
| Switch tabs | `⌘ [` / `]` | `Ctrl Shift [` / `]` |
| Direct split right / split down | `⌘ \` / `⇧ ⌘ \` | `Ctrl Shift \` / `Ctrl Alt \` |
| Combine or adjust split panes | `⌘ D` | `Ctrl Shift D` |
| Move pane focus / resize divider | `⌘ Shift Arrows` / `⌘ Shift ⌥ Arrows` | `Ctrl Shift Arrows` / `Ctrl Shift Alt Arrows` |
| Toggle sidebar / activity drawer | `⌘ B` / `⇧ ⌘ B` | `Ctrl Shift B` / `Ctrl Alt B` |
| Notifications / jump to next attention | `⇧ ⌘ M` / `⇧ ⌘ U` | `Ctrl Shift M` / `Ctrl Shift U` |
| Paste text, screenshot, or file | `⌘ V` | `Ctrl Shift V` |
| Find / next & previous match | `⌘ F` · `⌘ G` / `⇧ ⌘ G` | `Ctrl Shift F` · `Ctrl Shift G` / `Ctrl Alt G` |
| Full Scratchpad / side-by-side Dock | `⇧ ⌘ E` / `⌥ ⌘ E` | `Ctrl Shift E` / `Ctrl Alt E` |
| Scratchpad primary / alternate submit (safe unbound default) | `⌘ Enter` / `⇧ ⌘ Enter` | `Ctrl Enter` / `Ctrl Shift Enter` |
| Open Transfers / Inbox (Unix) | `⇧ ⌘ I` | `Ctrl Shift I` |
| Command blocks: jump / copy command or output | `⌘ ↑/↓` · `⇧⌥⌘ C/O` | `Ctrl Alt ↑/↓` · `Ctrl Shift Alt C/O` |
