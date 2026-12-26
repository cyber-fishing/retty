# Remote Daemon & Protocol 18

Persistent sessions in Retty are powered by **`retty-daemon`** (currently **Protocol 18**). Local desktop sessions run `retty --daemon` in the background; remote Linux hosts receive an embedded static musl binary installed atomically at `~/.retty/remote/daemon`.

---

## Zero-Config Remote Deployment

macOS and Linux desktop builds bundle both `x86_64` and `aarch64` Linux static musl `retty-daemon` binaries. On SSH connect:

1. Retty probes the remote architecture and `~/.retty/remote/` status over the existing SSH connection.
2. Upload happens only when the daemon is missing or its cross-arch `build_id` fingerprint (protocol version + daemon source/lockfile hash) has changed.
3. The binary is verified with SHA-256, atomically installed, and started on a private Unix socket—no root, no `systemd`, no open TCP ports, and no modifications to shell rc files.

---

## Live Upgrade State Matrix

Because `retty-daemon` splits the **control core** from **`pty-holder` child processes**, most upgrades apply live without terminating active shells:

| Remote state | Retty behavior |
| --- | --- |
| Missing or stale socket | Upload matching static musl daemon, verify SHA-256, install atomically, and start |
| Current build running | Reuse directly with zero upload |
| Older build idle (no active terminals/transfers) | Atomically replace and switch cleanly |
| Protocol 7–17 build with active terminals, idle transfers | Retire and replace the control core immediately; **new tabs use the new PTY holder while existing tabs stay alive on their original `pty-holder`** |
| Incompatible protocol with active tasks | Keep the running daemon and warn rather than killing user tasks |

After every upgrade or route switch, `HostLifecycleCore` advances `HostGeneration` and forces a clean subscription restart for Inbox and Scratchpad watchers.

---

## Disconnect Recovery & Sleep Skew Detection

- **Window-close persistence**: closing Retty or sleeping your machine leaves local and remote shells running. Reopening reattaches saved session IDs, restoring current screen state and 4,000-line scrollback without replaying init commands.
- **Backoff & auth circuit breaker (`RecoveryCore`)**:
  - Transport drops retry with `1 / 2 / 5 / 10 / 30 / 60s` backoff;
  - Wake-from-sleep clock skew or network changes trigger generation-guarded probes (`probe_id`) so stale callbacks never tear down healthy connections;
  - Explicit disconnects, SSH auth failures, and host-key mismatches halt retries immediately.

---

## Tiered Post-Reboot Recovery (Tier 1 / Tier 2)

When a local computer or remote server actually reboots, OS processes and PTYs are gone. Retty recovers workspaces safely in two tiers without blindly replaying arbitrary shell history:

- **Tier 1 (safe by default)**:
  - Persists each tab's last working directory (`session_cwds`): local tabs recreate in their exact last directory after a reboot (falling back to the page root if deleted).
  - Remote tabs reported as `Missing` after a server reboot rebuild **in place**—preserving tab order, split group slot, custom title/pin state, and last directory—via the bottom **Rebuild** button (or automatically when you opt into **Auto-rebuild remote sessions after reboot** in **Settings → Behavior**).
- **Tier 2 (explicit, opt-in process resume)**:
  - **Per-tab reboot command**: right-click a tab → **Rename tab** to set an optional single-line **Reboot resume command** (e.g. `tmux attach || tmux`, ≤512 bytes, control characters rejected).
  - **Agent self-reported `resume_cmd`**: Protocol 16/17 agents can report a single-line resume command via `retty register --resume-cmd` or canonical `resume_cmd` / `resumeCommand` hook payloads.
  - **Manual one-click by default**: after reboot recreation, Retty displays a non-intrusive bottom **Resume / Dismiss** pill. Enable **Auto-run saved resume commands** in **Settings → Behavior** if you prefer automatic launch.

### Agent-First Graceful Freeze & One-Click Thaw

Before shutting down your workstation or rebooting a remote server for maintenance, trigger **Freeze** to snapshot live Agent environments and stop processes cleanly:

- **How to trigger**:
  - **Desktop UI**: open `⌘K` / `Ctrl K` → **Freeze workspace before shutdown**, or right-click any local/remote machine in the sidebar → **Freeze machine before reboot**;
  - **CLI**: run `retty freeze [--timeout 8] [--force]` before reboot and `retty thaw [--no-resume] [--json]` afterward;
  - **OS shutdown fallback**: on Linux desktops, Retty listens to `systemd-logind`'s `PrepareForShutdown` signal to commit an emergency `freeze.json` if you forget to freeze manually.
- **Accurate env/PATH capture with strict secret redaction**:
  - Because `retty hook` / `retty register` executes as a child of the running Agent, it captures the Agent's real `cwd` and non-sensitive runtime env delta (`path_prepend` such as `.venv/bin`, `VIRTUAL_ENV`, `CONDA_PREFIX`, `KUBECONFIG`, plus optional hook payload `"env": {...}`);
  - Credential-like keys (`*KEY*`, `*TOKEN*`, `*SECRET*`, `*PASS*`, `*AUTH*`, `*CREDENTIAL*`, `*PRIVATE*`, `*COOKIE*`, `JWT`, `BEARER`, `DATABASE_URL`), `RETTY_*` internals, ephemeral proxy ports, and session-transient vars are **never written to disk**.
- **Graceful stop without silent `SIGKILL`**:
  - The Freeze sheet highlights any `Working`/`Blocked` Agents so you can wait or skip them; confirming sends `SIGTERM` to Agents and `SIGHUP` to idle shells. If a process does not exit within the grace period, Retty prompts (**Wait +8s / Save snapshot now / Cancel**) instead of force-killing.
- **One-click Thaw**:
  - **Agent tabs**: recreate in place, inject restored env vars & `PATH` entries, launch `resume_cmd`, and automatically reconnect Protocol 16 Scratchpad timelines & drafts;
  - **Plain tabs**: recreate at saved `cwd` and display a clean **Restored from freeze** notice pill (dismisses on click or typing) without guessing or replaying arbitrary commands.

---

## Read-Only Session Observation

Inspect any running managed session from another terminal or device without injecting input or resizing the active PTY:

```bash
retty sessions
retty observe <SESSION_ID>
```

Observation uses Protocol 16 credit-paced frame streaming (at most 2 frames in flight), ensuring slow observers never backpressure the active shell.

---

## Protocol 18 Highlights

Control frames use a `1-byte version + 4-byte big-endian length + payload` envelope (version `1` for UTF-8 JSON with a 300 KiB max request; version `0x82` for binary `Input` frames carrying a 16-byte `SessionId` plus up to 64 KiB of raw bytes; 16 MiB max response):

- **Adaptive frame coalescing**: initial `attach` sends a full snapshot; subsequent updates coalesce at `16 ms` in foreground and throttle up to `5 s` in background tabs.
- **Incremental diffs & zero-copy passthrough**: Protocol 18 adds `observe { id, delta: true }` incremental row-diff VT frames (eliding unchanged OSC 52 `clipboard` payloads), binary `Input` frames (`0x82`), and zero-copy `pty-holder` forwarding while remaining backward-compatible with older protocol peers.
- **Structured frame metadata**: carries formatted VT state, scrollback depth, title, cwd (`OSC 7` / process cwd), `OSC 8` hyperlinks, `OSC 133` command blocks, `OSC 52` clipboard sequence numbers, `OSC 7501` program signals, and inline bitmaps deduplicated by serial.
- **Conversation leases**: Protocol 16 adds `agent_session_id` and daemon-issued `binding_id` tokens for cross-terminal Scratchpad recovery and paginated note history.
