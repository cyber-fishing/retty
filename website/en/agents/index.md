# Agent Scratchpad, Hooks & Inbox

Retty gives CLI agents an **open, low-token, vendor-neutral** workspace protocol: structured Markdown replies and diagrams land in the tab Scratchpad, downloadable artifacts flow through the bidirectional Inbox, runtime states feed non-focus-stealing alerts, and live `PREFS.md` governs response style.

---

## Terminal, Side-by-Side Dock & Full Scratchpad

Every running terminal tab switches seamlessly across three views:

- **Terminal**: full-width live PTY and TUI focus.
- **Side-by-side Dock (`⌥ ⌘ E` / `Ctrl Alt E` or **Split** in the tab bar)**: keeps the live terminal on the left beside Scratchpad on the right with a draggable divider (double-click to reset).
- **Full Scratchpad (`⇧ ⌘ E` / `Ctrl Shift E` or **Scratchpad** in the tab bar)**: full-canvas reading and drafting for long reports, math, and diagrams. When an agent first registers on an idle, focused terminal, Scratchpad opens automatically (toggleable under **Settings → Agent**).

- **Rich causal timeline**: renders GFM tables, LaTeX math (`$...$` / `$$...$$`), vector Mermaid diagrams, and local images (with zoomable lightbox) natively on the GPU. Consecutive AI notes within the same turn automatically merge into one timeline step.
- **Safe unbound defaults & empty-state onboarding (`TargetGuard`)**:
  - When no Agent is bound to the tab, the empty Scratchpad exposes direct **Inject setup prompt** / **Copy prompt** actions, and `⌘ Enter` / `Ctrl Enter` safely defaults to **Insert only** (leaving `⇧ ⌘ Enter` / `Ctrl Shift Enter` for **Insert & run**) so prose drafts never execute unexpectedly in a raw shell.
  - Once an Agent is bound, `⌘ Enter` / `Ctrl Enter` sends and submits (**Send to Agent**) while `⇧ ⌘ Enter` / `Ctrl Shift Enter` stays **Insert only**.
  - Drafts exceeding `2,048` UTF-8 bytes—or multiline drafts when bracketed paste is disabled—automatically save to a temporary Markdown file and paste its path instead.
  - Remote staging and delayed Enter are guarded by immutable `TargetGuard` tokens: switching tabs, typing, or resetting the shell cancels delayed Enter silently so input never leaks to the wrong target.
- **Cross-terminal conversation recovery (Protocol 16)**: when an agent provides a stable `agent_session_id`, resuming that conversation on the same host brings back its draft, history, pinned items, and attachment refs (archived per `sha256(host \0 conversation)`; anonymous PTYs never touch disk).

---

## Vendor-Neutral Wiring: `retty hook`

Retty **never edits third-party agent configs and contains zero vendor-specific heuristics in `retty-daemon`**. Any CLI agent can bootstrap itself once inside a Retty terminal:

```bash
# Slim runtime Skill for daily use
retty skill

# One-time Self-Bootstrap & Agent Trait guide
retty skill --setup

# End-to-end binding, prefs, and delivery check
retty verify --json
```

### Shared 4-Phase Hook Runtime

Agents with lifecycle hooks wire directly to `retty hook <start|turn|stop|end>`—with **zero client-side binding cache files**:

| Phase | Command | Daemon-enforced invariants |
| --- | --- | --- |
| **Session start** | `retty hook start --id <slug> --name <Name>` | `if_unbound` protection, sets `run_state=idle`, `<1 ms` fail-open no-op outside Retty |
| **Turn start** | `retty hook turn --id <slug> --name <Name> --prefs-format <fmt>` | Self-heals `binding_id` after daemon restart/resume, debounces intra-turn `invocationNum > 0`, sets `working`, injects live `$RETTY_PREFS` |
| **Approval wait (optional)** | `retty hook turn --prefs-format none --state blocked` | Returns `{}` in `<50 ms`, immediately pushes a `Blocked` HUD alert |
| **Turn end** | `retty hook stop --id <slug> --name <Name>` | Skips subagents (`is_subagent` / `parent_conversation_id` / `root_conversation_id`), validates authoritative `binding_id`, captures final Markdown + bundled images with zero extra tokens |
| **Session end** | `retty hook end --id <slug> --name <Name>` | Releases the exact `(session_id, id, conversation_id)` lease without disturbing newer threads |

Supported `--prefs-format` schemas: `auto`, `inject-steps`, `additional-context`, `plain`, and `none`. Agents without lifecycle hooks fall back cleanly to `retty register --ensure` and `retty note`.

- **Reboot resume & graceful freeze (optional)**: Protocol 17 accepts `resume_cmd` / `resumeCommand` (single-line ≤512 bytes, control chars rejected) plus optional `"env": {...}` extras in `retty hook` payloads (or `retty register --resume-cmd "<cmd>"`), and automatically captures sanitized `cwd` and `PATH`/toolchain env deltas directly from the Agent process (credential keys are always redacted). Run `retty freeze` (or **Freeze workspace** in Desktop) before reboot, then one-click **Thaw workspace** afterward to restore env, relaunch the Agent, and reconnect its Scratchpad timeline.

---

## Live Reply Preferences (`PREFS.md`) & Dedicated Agent Settings

Manage auto-open Scratchpad, Agent Skill setup, global reply preferences, and registered Agents together under **Settings → Agent**. Editing your preferred response style and review checklist atomically syncs `$RETTY_PREFS` to every managed host via `PrefsStore`:

- Agents wired to `retty hook turn` receive updated preferences immediately on the next turn without restarting.
- Scripts or manual workflows can read it anytime via `retty prefs`.

---

## Bidirectional File Inbox (`retty send` / `retty inbox`)

<RettyShot
  src="/images/transfers.png"
  alt="Retty bidirectional file inbox"
  caption="Open Inbox (⌘⇧I / Ctrl Shift I) to inspect files sent from remote agents or push local files to a server."
/>

```bash
# Send files from a remote host or agent to Desktop Inbox (offline queue + SHA-256 resume)
retty send ./report.pdf
retty send --json -- "results 01.csv" ./chart.png

# Inspect or withdraw queued outgoing items
retty outbox --json
retty cancel <TRANSFER_ID>

# List files sent from Desktop to this host (stored in ~/.retty/inbox/)
retty inbox --json
```

- **Desktop to remote & GUI path fetch**: choose a machine and files under **Activity → Transfers** (`rsync` preferred, falling back to `scp` and direct SSH stream; `4 GiB` per-file cap; received files are never auto-opened or executed). Click **Fetch path** at the top of Transfers to pull any remote or local file path directly into Inbox without typing `retty send`.
- **Flow control**: file downloads run on a paced data channel separate from interactive terminal I/O.

---

## Program Status Signals (OSC 7501)

Any script or CLI tool can report status directly to Retty's tab badges and HUD using standard [OSC 7501](https://control-codes.page/osc/program-status/):

```bash
printf '\033]7501;state=blocked:kind=question\007'
printf '\033]7501;state=clear\007'
```
