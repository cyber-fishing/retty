# Remote Daemon & Protocol 16

Persistent sessions in Retty are powered by **`retty-daemon`** (currently **Protocol 16**). Local desktop sessions run `retty --daemon` in the background; remote Linux hosts receive an embedded static musl binary installed atomically at `~/.retty/remote/daemon`.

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
| Protocol 7–16 build with active terminals, idle transfers | Retire and replace the control core immediately; **new tabs use the new PTY holder while existing tabs stay alive on their original `pty-holder`** |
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
  - **Agent self-reported `resume_cmd`**: Protocol 16 agents can report a single-line resume command via `retty register --resume-cmd` or canonical `resume_cmd` / `resumeCommand` hook payloads.
  - **Manual one-click by default**: after reboot recreation, Retty displays a non-intrusive bottom **Resume / Dismiss** pill. Enable **Auto-run saved resume commands** in **Settings → Behavior** if you prefer automatic launch.

---

## Read-Only Session Observation

Inspect any running managed session from another terminal or device without injecting input or resizing the active PTY:

```bash
retty sessions
retty observe <SESSION_ID>
```

Observation uses Protocol 16 credit-paced frame streaming (at most 2 frames in flight), ensuring slow observers never backpressure the active shell.

---

## Protocol 16 Highlights

Control frames use a `1-byte version + 4-byte big-endian length + UTF-8 JSON` envelope (300 KiB max request, 16 MiB max response, 64 KiB max input chunk):

- **Adaptive frame coalescing**: initial `attach` sends a full snapshot; subsequent updates coalesce at `16 ms` in foreground and throttle up to `5 s` in background tabs.
- **Structured frame metadata**: carries formatted VT state, scrollback depth, title, cwd (`OSC 7` / process cwd), `OSC 8` hyperlinks, `OSC 133` command blocks, `OSC 52` clipboard sequence numbers, `OSC 7501` program signals, and inline bitmaps deduplicated by serial.
- **Conversation leases**: Protocol 16 adds `agent_session_id` and daemon-issued `binding_id` tokens for cross-terminal Scratchpad recovery and paginated note history.
