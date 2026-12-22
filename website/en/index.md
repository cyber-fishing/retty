---
layout: home

hero:
  name: Retty
  text: Native terminal workspace for local and remote machines
  tagline: Built with Rust and Rune — zero-config static musl daemon deployment, persistent sessions across disconnects, on-demand port forwarding, and an open Agent workspace.
  image:
    src: /retty.svg
    alt: Retty
  actions:
    - theme: brand
      text: Install & Quick Start
      link: /en/getting-started
    - theme: alt
      text: Design Philosophy
      link: /en/philosophy
    - theme: alt
      text: GitHub Releases
      link: https://github.com/cyber-fishing/retty/releases/latest

features:
  - title: Zero-config remote daemon, persistent sessions
    details: Embeds Linux x86_64 and aarch64 static musl retty-daemon (Protocol 16). First SSH connect verifies SHA-256 and installs atomically with no remote Rust, root, or systemd; reconnects restore shells, cwd, and 4000-line scrollback without replaying init commands.
  - title: Machines, pages, dynamic splits & overview
    details: Open ad-hoc terminals immediately or organize long-running projects under Machine → Page → Terminal. Combine any existing tabs into horizontal, vertical, or tiled splits without killing processes; inspect every page live with ⌘K / Ctrl Shift K.
  - title: On-demand forwarding, sharing & peer mesh
    details: Click localhost or OSC 8 links in remote output to open auto-reaped local tunnels; share your local network per machine over reverse mixed proxy (plus optional isolated Linux cgroup v2 eBPF), and bridge nodes with retty peers / exec / send --to.
  - title: Vendor-neutral Agent Scratchpad & Inbox
    details: Connect any CLI agent through the shared retty hook runtime and standard OSC 7501 / 9;4 signals. Read Markdown, LaTeX, Mermaid, and local images in a tab-scoped Scratchpad, sync live PREFS.md rules, and transfer files via retty send / inbox.
---

<div class="retty-install-strip">
  <div class="retty-install-label">macOS install & upgrade (Homebrew Cask recommended, or zero-dep installer script · SHA-256 verified, no Gatekeeper prompt)</div>
  <pre><code>brew install --cask cyber-fishing/tap/retty
# Or without Homebrew (install or update in place):
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash</code></pre>
</div>

<div class="vp-doc" style="max-width: 1152px; margin: 0 auto; padding: 0 24px 64px;">

<RettyShot
  src="/images/pages.png"
  alt="Retty page overview and sidebar"
  caption="Page overview (⌘K / Ctrl Shift K): preview live terminal snapshots across machines and project pages."
/>

<div class="retty-shot-grid">
  <RettyShot
    src="/images/transfers.png"
    alt="Retty bidirectional file inbox"
    caption="Bidirectional Inbox (⌘⇧I / Ctrl Shift I): offline queuing, SHA-256 checks, and resumable transfers."
  />
  <RettyShot
    src="/images/toast.png"
    alt="Retty status indicators and toast"
    caption="Restrained desktop feedback: background reconnects, status signals, and non-focus-stealing notices."
  />
</div>

## Why Retty

Working across local shells and multiple cloud servers usually means stitching together four separate tools: `tmux` for persistence, manual `ssh -L` tunnels for web services, `scp`/`rsync` for plots and logs, and squinting at hundreds of raw lines of terminal output to read structured reports from CLI agents.

Retty consolidates the highest-frequency 80% of that workflow into a native Rust + Rune GPU terminal backed by a single-file Protocol 16 static daemon:

| Dimension | Retty's approach | Practical outcome |
|---|---|---|
| **Desktop UI** | Native Rust + Rune GPU, zero Electron or WebView | Fast startup, ~50–60 MiB RSS, ~5–18 ms p95 input latency under load |
| **Persistence** | Embedded dual-arch static musl `retty-daemon` (Protocol 16) | Zero remote prerequisites, root, or systemd; live core upgrades preserve running shells |
| **Networking** | Dedicated OpenSSH ControlMaster + `#![forbid(unsafe_code)]` `retty-net` | One-click auto-reaped port forwards; per-machine reverse proxy without polluting system config |
| **AI Agents** | Agent-agnostic `retty hook` trait + Scratchpad + Inbox | Zero vendor hardcoding; works with Claude Code, Codex, Antigravity, OpenCode, or any CLI |

## Where to start

- Core thesis and explicit non-goals → [Design Philosophy & Non-Goals](/en/philosophy)
- Install on macOS, Linux, or Windows and learn keybindings → [Install, Update & Quick Start](/en/getting-started)
- Machines, pages, dynamic split panes, and notification center → [Machines, Pages, Splits & Alerts](/en/guide/workspace)
- Zero-config deployment, live daemon upgrades, and read-only observe → [Remote Daemon & Protocol 16](/en/guide/remote-daemon)
- Connect CLI agents to Scratchpad, `PREFS.md`, and Inbox → [Agent Scratchpad, Hooks & Inbox](/en/agents/)

</div>
