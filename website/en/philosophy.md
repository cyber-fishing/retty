# Design Philosophy & Non-Goals

Retty has a clear scope: **a cross-machine, persistent, native terminal workspace built for humans collaborating with any CLI agent**. Every feature is judged by whether it removes friction from high-frequency daily terminal work without turning the terminal into a bloated second IDE.

---

## Three Core Pillars

### 1. Persistent cross-machine transport with zero remote setup

The desktop client renders natively on the GPU with Rust and [Rune](https://github.com/anomalyco/rune)—no Electron, no WebView. When connecting over SSH, Retty reuses system OpenSSH and uploads an embedded static musl `retty-daemon` (`x86_64` or `aarch64`):

- **No remote prerequisites**: no Rust toolchain, no `root`, no `systemd` unit, and no edits to `.bashrc` or `.zshrc`.
- **Private attack surface**: the daemon listens only on a private Unix socket under `~/.retty/remote/` and never opens a public TCP port.
- **True session continuity**: closing windows, sleeping your laptop, or switching Wi-Fi leaves remote shells untouched. Reconnecting reattaches the exact PTY, working directory, and 4,000-line scrollback without replaying init commands or uncommitted input.

### 2. Human-friendly expression and lightweight organization

- **Ad-hoc first, structured when needed**: launch directly into a local terminal; organize long-running projects under **Machine → Page → Terminal** only when persistence and shared environment pay off.
- **Tab-scoped causal Scratchpad**: read long reports, LaTeX math, vector Mermaid diagrams, and local images alongside any live terminal. Multiple consecutive AI notes in the same turn merge automatically into one timeline step; `Esc` returns straight to the shell.
- **Non-focus-stealing awareness**: background tabs surface `Blocked`, `Done`, and `Error` transitions via floating HUD cards and subtle chimes without ever rendering untrusted terminal text into desktop alerts.

### 3. Open, vendor-neutral Agent protocol

Retty never hardcodes third-party agent environment variables, private paths, or transcript heuristics inside `retty-daemon`, and never mutates third-party agent config files. Integration uses a two-layer **Agent Trait**:

- **Daemon side (`retty hook`)**: owns `<1 ms` fail-open no-op outside Retty, canonical subagent filtering, authoritative `binding_id` leases, live `run_state` broadcasts, `PREFS.md` injection, and deduplicated reply capture.
- **Agent side**: `retty skill --setup` guides any CLI agent to inspect its own native docs/config and wire the lifecycle hooks it supports, degrading gracefully to manual `retty register` / `retty note` where hooks are unavailable.

---

## Object Model: Exactly Three Layers

```text
Machine A (local or SSH host)     ← shared SSH ControlMaster, daemon, and network settings
  ├─ Ungrouped terminals          ← ready immediately, no page required
  ├─ Page "Backend Dev"           ← shared cwd, env vars, tab order, and split layout
  └─ Page "Training"              ← switch, restore, or rebuild as a unit
```

- **Machine**: execution environment, SSH multiplexing, daemon lifecycle, port forwarding, and network sharing.
- **Page**: a persistent workspace on one machine sharing root directory, declarative env vars, tab ordering, and split geometry.
- **Terminal**: an independent PTY, shell, and process tree. A top-bar **Tab** represents either one terminal or a dynamically combined split group.

---

## Explicit Non-Goals (Anti-Rot Guardrails)

1. **No code editor, diff viewer, or PR review panel**: Retty does not maintain a second IDE or syntax-tree review surface.
2. **No Git worktree manager**: branch and worktree isolation stay in Git or the agent; Retty carries PTYs and directory context faithfully.
3. **No heavyweight multi-agent orchestrator CLI**: no task queues or scheduling trees—agents orchestrate themselves on top of Retty's terminal and protocol primitives.
4. **No built-in browser or WebView**: pure native Rust + Rune rendering keeps startup instant and RSS bounded.
5. **Zero vendor hardcoding or third-party config mutation**: all agent integrations go through canonical payload fields and open CLI / OSC contracts.
