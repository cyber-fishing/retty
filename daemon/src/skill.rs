//! Built-in Retty Agent Skill, live bootstrap playbook, and environment contract.
//!
//! Retty follows a two-layer **Agent Trait + Daemon Common Hook Runtime** design with zero
//! per-agent hardcoding and never writes into third-party agent config directories:
//! - an ultra-slim runtime `SKILL.md` (`$RETTY_SKILL`, `retty skill`)
//! - live user Reply Preferences (`$RETTY_PREFS`, `retty prefs [--hook]`)
//! - an agent-agnostic lifecycle hook runtime (`retty hook <start|turn|stop|end>`)
//! - a Trait-based one-time Self-Bootstrap guide (`retty skill --setup`)
//! - an end-to-end diagnostic verifier (`retty verify --json`)
//! - a self-registration table (`retty register` / `retty agents`)

use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Software version bound into [`SKILL_MD`] and reported by `retty skill --json` / `retty context --json`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Canonical repository URL advertised in [`SKILL_MD`] frontmatter.
pub const REPOSITORY: &str = "https://github.com/cyber-fishing/retty";

/// Minimal capability tokens advertised when Retty runs in pure terminal mode (`RETTY_AGENT_INTEGRATION=0`).
pub const BASE_CAPABILITIES: &str = "osc-7501,osc-9-4,osc-notify,notify,send,inbox,mesh,freeze";

/// Full capability tokens advertised in `RETTY_CAPABILITIES` when Agent integration is enabled.
pub const CAPABILITIES: &str = "note,note-images,capture,hook,prefs,verify,register,conversation-binding,freeze,osc-7501,osc-9-4,osc-notify,notify,math,mermaid,send,inbox,mesh";

/// Returns lowercase hex SHA-256 of the built-in [`SKILL_MD`].
pub fn skill_sha256() -> String {
    let digest = Sha256::digest(SKILL_MD.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Parses `RETTY_AGENT_INTEGRATION`. Only explicit `"0"`, `"false"`, or `"off"` disable it;
/// unset or unknown values default to enabled for backwards compatibility with older daemons/tabs.
pub fn parse_agent_integration_env(val: Option<&str>) -> bool {
    let Some(raw) = val else {
        return true;
    };
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "off"
    )
}

/// Reads `RETTY_AGENT_INTEGRATION` from the current process environment.
pub fn agent_integration_enabled() -> bool {
    parse_agent_integration_env(std::env::var("RETTY_AGENT_INTEGRATION").ok().as_deref())
}

/// Evaluates the effective `RETTY_AGENT_INTEGRATION` setting from a PTY launch environment list.
pub fn env_enables_agent_integration(env: &[(String, String)]) -> bool {
    let val = env
        .iter()
        .rev()
        .find(|(k, _)| k == "RETTY_AGENT_INTEGRATION")
        .map(|(_, v)| v.as_str());
    parse_agent_integration_env(val)
}

/// Slim, low-token runtime Skill document synced to `$RETTY_SKILL` and `retty skill`.
pub const SKILL_MD: &str = concat!(
    r#"---
name: retty
version: ""#,
    env!("CARGO_PKG_VERSION"),
    r#""
retty_version: "="#,
    env!("CARGO_PKG_VERSION"),
    r#""
protocol: ""#,
    protocol_version!(),
    r#""
repository: https://github.com/cyber-fishing/retty
description: >
  Retty terminal workspace protocol (`TERM_PROGRAM=Retty` or `RETTY_SOCKET` set).
  Base file delivery (`retty send`/`inbox`) and cross-machine mesh (`retty peers`/`exec`)
  are always available inside Retty. Optional Agent/Scratchpad integration (`retty hook`,
  `$RETTY_PREFS`, `register`/`note`) is opt-in (off by default in Retty >= 1.7.0, enabled in
  Settings -> Agent). Skip completely outside Retty.
---

# Retty Workspace Protocol (v"#,
    env!("CARGO_PKG_VERSION"),
    r#", protocol "#,
    protocol_version!(),
    r#")

**Gate & Pure Terminal Mode**: Active ONLY when `TERM_PROGRAM=Retty` or `RETTY_SOCKET` is non-empty. Outside Retty, ignore completely.
- **Always available in Retty**: `retty send`, `retty inbox`, `retty peers`, `retty exec`, `retty freeze`/`thaw`, `retty context --json`.
- **Optional Agent & Scratchpad mode (off by default since v1.7.0)**: if `RETTY_AGENT_INTEGRATION=0`, `RETTY_SKILL` is absent, or `retty context --json` reports `"agent_integration": false`, Retty is running as a pure terminal. Skip `retty register`, `retty note`, Scratchpad delivery, and Reply Preferences completely and reply normally in the terminal (`retty hook` already returns `{}` in `<1 ms`).

## Session Binding & Lifecycle (Agent Mode Only)

- Require inherited `RETTY_SOCKET`, executable `RETTY_CLI`, and `RETTY_SESSION_ID` together. Never invent or borrow IDs, sockets, or executables across shells. Without a complete context, continue normally in chat without posting to a Scratchpad.
- **With lifecycle hooks wired (`"$RETTY_CLI" hook <start|turn|stop|end>`)**: `retty-daemon` automatically owns binding, subagent filtering, live run state (`idle`/`working`/`blocked`/`done`), Reply Preferences injection, turn-end capture, and cleanup—**zero client-side binding cache files** and zero extra tokens.
- **Without lifecycle hooks (manual fallback)**: once per terminal session, run `"$RETTY_CLI" register --ensure --name "YOUR_AGENT_NAME" --json` (adding `--agent-session-id "$THREAD"` on protocol 16+ when you have a stable native conversation ID, optionally `--resume-cmd "YOUR_RESUME_CMD"` for one-click post-reboot session recovery, and reusing the returned `--binding-id "$BINDING"` on manual `note` and `agents --delete`). Verify `session_id` matches `RETTY_SESSION_ID`. Repeating `--ensure` preserves existing checks.
- If registration fails, keep the answer in chat and inspect `"$RETTY_CLI" context --json`. Never claim delivery or silently edit harness configuration. Use `"$RETTY_CLI" skill --setup` only for one-time setup or repair.

## Live Reply Preferences & Pre-Reply Self-Review

- If `$RETTY_PREFS` exists and is non-empty (or via `"$RETTY_CLI" prefs`), treat it as the user's live reply style and structure contract. If no context-injection hook (`retty hook turn` / `retty prefs --hook`) injected it for this turn, read it once at session start.
- Before finalizing any substantive reply, organize your answer to match the user's preferences and run a quick self-review (cut fluff/flattery, keep conclusions clear and scannable).

## Output & Scratchpad Delivery

- Write concise, conclusion-first Markdown directly: GFM tables, LaTeX math (`$...$` / `$$...$$`), Mermaid (` ```mermaid `), and real local image paths (`![caption](./plot.png)`). Avoid throwaway HTML pages unless true custom interactivity is required.
- **With turn-end hook active (`retty hook stop` or `retty capture`)**: write your final Markdown reply **once** in your normal response. The hook syncs it (with bundled images, scoped to this conversation/PTY) into this tab's Scratchpad at **0 extra tokens**—do **not** duplicate your final reply with manual `retty note`.
- **Fallback (no turn-end hook configured)**: for structured reports, math, diagrams, or images (>15 lines), push via `"$RETTY_CLI" note --title "Title" <<'EOF' ... EOF`, then print a 2–3 line summary in the terminal.

## Notifications

- Retty applies a Herdr-style settle delay (`Done`/`Bell` 5 s default, `Blocked`/`Error` 1 s anti-jitter) and silently cancels pending alerts when `Working` resumes or the tab gains focus. Report accurate `working` / `blocked` / `done` states without adding custom throttling.

## Workspace Commands (On-Demand)

- Read live reply preferences: `"$RETTY_CLI" prefs`
- Manual / mid-turn note: `"$RETTY_CLI" note [--binding-id "$BINDING"] --title "Title" [--file ./doc.md]`
- Deliver downloadable files to desktop Inbox: `"$RETTY_CLI" send -- ./file1 ./file2` (list received: `"$RETTY_CLI" inbox --json`)
- Cross-machine peer mesh: `"$RETTY_CLI" peers --json` · `"$RETTY_CLI" exec <node> -- <cmd>` · `"$RETTY_CLI" send --to <node> -- <file>`
- Graceful reboot freeze / thaw: `"$RETTY_CLI" freeze [--timeout 8]` · `"$RETTY_CLI" thaw`
- Inspect / re-verify / re-bootstrap: `"$RETTY_CLI" context --json` · `"$RETTY_CLI" verify --json [--skill-path PATH]` · `"$RETTY_CLI" skill --setup`
"#
);

/// One-time Self-Bootstrap, Agent Trait Contract, Verification, and Registration playbook (`retty skill --setup`).
pub const SETUP_MD: &str = concat!(
    r####"# Retty Self-Bootstrap: Agent Trait & Common Hook Runtime (v"####,
    env!("CARGO_PKG_VERSION"),
    r####", protocol "####,
    protocol_version!(),
    r####")

Retty does **not** hardcode per-agent adapters and never edits third-party config files. Instead, integration follows a clean two-layer **Trait** boundary:

- **Opt-in pure terminal default**: Since Retty v1.7.0, Agent/Scratchpad integration is **off by default** (`Settings -> Agent`). When `RETTY_AGENT_INTEGRATION=0`, `RETTY_SKILL` and `RETTY_PREFS` are omitted and `retty hook` returns `{}` in `<1 ms`.
- **Your responsibility (Agent Trait implementation)**: inspect your own official documentation/config schema, decide which lifecycle capabilities your harness supports, wire them using your native config conventions (prefer global user config and **merge cleanly**—never overwrite existing hooks or rules), and degrade gracefully for unsupported hooks.
- **Retty Daemon's responsibility (`retty hook <start|turn|stop|end>`)**: centralizes every cross-agent invariant—`<1 ms` outside-Retty and pure-terminal fail-open no-op, canonical subagent filtering (`is_subagent` / `parent_conversation_id` / `root_conversation_id` + `if_unbound` protection on unverified `start`), synthetic `retty verify` probe isolation, daemon-authoritative `binding_id` resolution (**no local `.owner` or `binding-*.json` cache files!**), live `run_state` (`idle`/`working`/`blocked`/`done`), Reply Preferences formatting, turn-end Markdown + image capture + deduplication, and safe binding release.

---

## Step 0: Inspect Your Own Harness Docs & Capabilities

Before writing any configuration, inspect **your own harness's official docs, CLI help, and existing config files** to determine:
1. Where global skills and hook definitions live on this machine.
2. Which of the 4 Trait lifecycle methods your harness natively supports, their exact native event names, how payloads are delivered (**stdin JSON** vs **trailing CLI argument JSON**), and what stdout JSON schema your harness requires:
   - `on_session_start` *(optional)* → `retty hook start`
   - `on_turn_start` *(recommended)* → `retty hook turn`
   - `on_turn_end` *(recommended)* → `retty hook stop`
   - `on_session_end` *(optional)* → `retty hook end`
   - `on_blocked` *(optional, e.g. approval/permission wait)* → `retty hook turn --state blocked`
3. Whether your harness provides a **stable native conversation/session ID** across resume, and what native subagent fields or environment variables it emits.
4. How your harness signals **waiting for approval / blocked / user attention** so Retty's floating HUD and chimes can alert the user in unfocused tabs (Retty applies a Herdr-style settle delay—`Done`/`Bell` 5 s default, `Blocked`/`Error` 1 s anti-jitter, silently cancelling if `Working` resumes—so report accurate state transitions without ad-hoc throttling):
   - **Native permission / notification hook** → wire to `retty hook turn --prefs-format none --state blocked` (fast `<50 ms`, empty `{}` stdout so the native approval prompt proceeds normally with zero timeout risk).
   - **Native terminal status / notification sequences** — Retty natively understands **`OSC 7501`**, **`OSC 9;4`** (`1/3=working`, `4=blocked/paused`, `2=error`, `0=idle`), **`OSC 9`**, **`OSC 777`**, **`OSC 99`**, and **`BEL`** (automatically deduplicating simultaneous `OSC 9;4 + BEL` alerts). Check your own docs for native notification settings (or any opt-in config/env flag needed when `TERM_PROGRAM=Retty` is not in your harness's default terminal whitelist) and enable the strongest supported option via your harness's own config conventions.

Do **not** guess hook names, settings keys, or output schemas—verify them against your own docs/config first.

---

## Step 1: Install the Slim Persistent Skill

Install the runtime skill from `"$RETTY_SKILL"` (or `"$RETTY_CLI" skill`) into your harness's native global skill directory under the name `retty`.
- Keep it slim so ongoing turns pay minimal tokens.
- Keep the environment gate: active ONLY when `TERM_PROGRAM=Retty` or `RETTY_SOCKET` is set, and skip Agent/Scratchpad hooks when `RETTY_AGENT_INTEGRATION=0`.

---

## Step 2: Implement Supported Trait Hooks via `retty hook`

Wire every lifecycle event your harness supports directly to `"$RETTY_CLI" hook <start|turn|stop|end>` (recommended timeout `10` s). Replace `<slug>` (stable lowercase ID) and `<Display Name>` with your own identity, and pick `--prefs-format` to match your harness's strict stdout schema:
- `auto` — auto-detect schema from stdin JSON
- `inject-steps` — protojson `{"injectSteps":[{"systemMessage":{"systemMessage":...}}]}`
- `additional-context` — `{"hookSpecificOutput":{"hookEventName":...,"additionalContext":...}}`
- `plain` — plain stdout text
- `none` — suppress prefs output and print `{}`

### Standard One-Line Wiring (Stdin JSON Hooks)

- **Session start** *(binds empty PTY with `if_unbound` protection, sets `run_state=idle`; add `--prefs-format ...` only if your harness injects context at session start)*:
  ```sh
  [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook start --id "<slug>" --name "<Display Name>" || printf '{}\n'
  ```
- **Turn start** *(self-heals binding on daemon restart or resume, auto-debounces intra-turn `invocationNum > 0`, sets `run_state=working`, injects live `$RETTY_PREFS`)*:
  ```sh
  [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook turn --id "<slug>" --name "<Display Name>" --prefs-format "<auto|inject-steps|additional-context|plain|none>" || printf '{}\n'
  ```
- **Turn end / Stop** *(resolves daemon-authoritative `binding_id`, rejects subagents & superseded threads, captures reply + bundled images, deduplicates, sets `run_state=done` or `blocked`)*:
  ```sh
  [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook stop --id "<slug>" --name "<Display Name>" || printf '{}\n'
  ```
- **Session end** *(releases exact `(session_id, id, conversation_id)` binding without disturbing newer threads)*:
  ```sh
  [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook end --id "<slug>" --name "<Display Name>" || printf '{}\n'
  ```
- **Optional approval / waiting-for-input hook** *(signals `run_state=blocked` live to Retty)*:
  ```sh
  [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook turn --id "<slug>" --name "<Display Name>" --prefs-format none --state blocked || printf '{}\n'
  ```

### Trailing CLI Argument JSON Hooks (e.g. `notify` argv transport)

```sh
sh -c '[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook stop --id "<slug>" --name "<Display Name>" "$@" || printf "{}\n"' _
```

### Canonical Input JSON Schema (Optional Thin Mapper)

`retty hook` natively understands common field names across harnesses—if your harness already emits any of these keys, wire `retty hook` directly with **zero wrapper scripts**:

| Canonical key | Accepted aliases | Purpose |
|---|---|---|
| `conversation_id` | `conversationId`, `session_id`, `sessionId`, `thread_id`, `thread-id`, `threadId` | Stable Protocol 16+ conversation binding (never infer from cwd/PTY/timestamp) |
| `is_subagent` | `isSubagent`, `subagent`, `parent_conversation_id`, `parentConversationId`, `root_conversation_id`, `rootConversationId` | Guaranteed subagent skip across all 4 phases (harnesses with proprietary subagent env/transcript headers normalize to `"is_subagent": true` or skip invoking `retty hook`) |
| `state` | `run_state`, `runState`, `blocked`, `needs_input`, `awaiting_approval` | Optional runtime state override (`idle`, `working`, `blocked`, `done`) |
| `last_user_input` | `lastUserInput`, `prompt`, `user_prompt`, `input-messages` | Causal timeline prompt pairing |
| `last_assistant_message` | `last-assistant-message`, `prompt_response`, `response`, `message`, `content` | Direct turn-end reply capture |
| `transcript_path` | `transcriptPath` | Fallback JSONL transcript extractor (auto-prefers sibling `transcript_full.jsonl`) |
| `cwd` | `workspace_paths`, `workspacePaths` | Base directory for resolving relative Markdown image paths and post-reboot restore |
| `resume_cmd` | `resumeCommand`, `resume_command` | Optional single-line command (≤512 B, no control chars) Retty runs on post-reboot thaw |
| `env` | — | Optional non-sensitive `{ "KEY": "VALUE" }` extras merged into the Agent's sanitized freeze snapshot (`PATH`/virtualenv deltas are captured automatically; credential keys are always redacted) |
| `invocation_num` | `invocationNum` | Intra-turn re-invocation counter (`> 0` debounces automatically unless `state` is set) |

Only if your harness uses proprietary key names or private subagent env/transcript markers not listed above, write a minimal stdin→stdout JSON translator (or pre-check) that detects your harness's private subagent signal and either skips invoking `retty hook` or sets `"is_subagent": true` before piping into `"$RETTY_CLI" hook <phase> ...`. **Never maintain client-side binding cache files**—`retty-daemon` is the sole authority for `binding_id`.

### Graceful Fallbacks When a Trait Method Is Unsupported

- **No session-start or turn-start hook**: follow the slim `SKILL.md` to run `"$RETTY_CLI" register --ensure --name "<Display Name>" --json` once per terminal session (add `--agent-session-id "$THREAD"` only if a stable ID exists; low-level helpers `--hook-stdin`, `--if-unbound`, `--binding-id`, `retty capture`, and `retty prefs --hook` remain available for custom wrappers).
- **Approval / waiting-for-input alerts (pick the strongest channel(s) your harness natively supports)**:
  - **If your harness has a permission-prompt or notification hook**: wire it to `retty hook turn --id "<slug>" --name "<Display Name>" --prefs-format none --state blocked || printf '{}\n'` (registers `notify-hook`).
  - **If your harness supports native terminal `OSC 9;4`, `OSC 7501`, `OSC 9`/`777`/`99`, or `BEL` notifications**: enable them in your harness's own native settings (and note/configure any opt-in flag required for `TERM_PROGRAM=Retty`) so Retty receives exact `Blocked` / attention signals directly over the PTY (registers `notify-osc94`, `notify-osc`, and/or `notify-bell`).
- **No context-injection hook**: set `--prefs-mode skill-read`; read `"$RETTY_PREFS"` once at session start.
- **No turn-end hook**: set `--hook-mode manual-note`; use `"$RETTY_CLI" note` for rich structured outputs (>15 lines).

---

## Step 3: Run Full Diagnostic Verification (`retty verify`) & Self-Heal Loop

Run Retty's end-to-end diagnostic suite, passing the **exact** turn-end and prefs hook commands you configured (use the same shell for Steps 3 and 4):

```sh
report=$(mktemp) || exit 1
trap 'rm -f "$report"' EXIT
"$RETTY_CLI" verify --json \
  --skill-path "<installed SKILL.md path>" \
  --hook-cmd '[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook stop --id "<slug>" --name "<Display Name>" || printf "{}\n"' \
  --prefs-hook-cmd '[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" hook turn --id "<slug>" --name "<Display Name>" --prefs-format "<format>" || printf "{}\n"' \
  > "$report"
```

(Adjust flags to match what you actually configured: use `--hook-argv-cmd` for argv-based hooks, omit `--hook-cmd` or `--prefs-hook-cmd` if unsupported, and add `--transcript /path/to/transcript.jsonl` if your harness uses transcript extraction.)

Note: `retty verify` sends synthetic probes (`conversationId: "retty-verify"` for prefs and nameless `Stop` for capture). `retty hook` isolates both probes automatically so verification never pollutes named conversations or mutates live bindings.

**Inspect `"$report"` carefully**:
- Every check returns `{ "name", "status": "pass|warn|fail|skip", "detail", "fix_hint" }`.
- If **any** check reports `"fail"` (or an unexpected `"warn"`), read its `detail` and `fix_hint`, fix your configuration, and **re-run `retty verify --json`** until all supported features pass cleanly.

---

## Step 4: Self-Register Your Verified Agent Profile (`retty register`)

Publish your identity, modes, config paths, capabilities, and the exact verification report into Retty Daemon so Retty UI reflects your live health and run state with zero hardcoded per-agent logic:

```sh
"$RETTY_CLI" register \
  --id "<slug>" \
  --name "<Display Name>" \
  --hook-mode "<turn-end-hook|manual-note|none>" \
  --prefs-mode "<hook-inject|skill-read|none>" \
  --skill-path "<installed SKILL.md path>" \
  --hook-path "<installed hook config path, if any>" \
  --capabilities "skill,note,hook,capture,prefs,conversation-binding,notify-hook,send,mesh" \
  --verify-json "$report" \
  --json
rm -f "$report"
```

Include whichever notification capability tokens you actually configured (`notify-hook`, `notify-osc94`, `notify-osc`, `notify-bell`; omit if unsupported) so Retty Settings displays your verified alert channels transparently.

Finally, report concisely to the user (following `"$RETTY_PREFS"` if set):
1. Which Trait lifecycle hooks and notification channels (`notify-hook` / `notify-osc94` / `notify-osc` / `notify-bell`) your harness supports (and any intentional fallbacks),
2. Installed Skill, Hook, and notification config paths,
3. Full `retty verify` pass/warn/fail/skip breakdown,
4. Confirmation that `retty register` succeeded.
"####
);

/// Atomically writes Retty's authoritative `SKILL.md` beside `socket` and returns its path.
/// Only writes when missing or changed so mtime stays stable across restarts.
pub fn sync_skill_file(socket: &Path) -> io::Result<PathBuf> {
    let dir = socket
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no parent dir"))?;
    let target = dir.join("SKILL.md");
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_file()
        && fs::read_to_string(&target).is_ok_and(|existing| existing == SKILL_MD)
    {
        return Ok(target);
    }
    let tmp = dir.join(format!(".SKILL.md.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(SKILL_MD.as_bytes())?;
    file.sync_all()?;
    drop(file);
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_skill_file_writes_authoritative_document_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let path = sync_skill_file(&sock).unwrap();
        assert_eq!(path, dir.path().join("SKILL.md"));
        assert_eq!(fs::read_to_string(&path).unwrap(), SKILL_MD);
        // Second call is an idempotent no-op.
        let again = sync_skill_file(&sock).unwrap();
        assert_eq!(again, path);
        assert!(CAPABILITIES.contains("hook"));
        assert!(CAPABILITIES.contains("osc-9-4"));
        assert!(CAPABILITIES.contains("osc-notify"));
        assert!(!BASE_CAPABILITIES.contains("hook"));
        assert!(!BASE_CAPABILITIES.contains("note"));
        assert!(BASE_CAPABILITIES.contains("send"));
        assert!(BASE_CAPABILITIES.contains("mesh"));
        assert!(SKILL_MD.contains(&format!("version: \"{VERSION}\"")));
        assert!(SKILL_MD.contains(&format!("retty_version: \"={VERSION}\"")));
        assert!(SKILL_MD.contains(&format!("protocol: \"{}\"", crate::PROTOCOL_VERSION)));
        assert!(SKILL_MD.contains(&format!("repository: {REPOSITORY}")));
        assert!(SKILL_MD.contains("RETTY_AGENT_INTEGRATION=0"));
        assert!(SKILL_MD.contains("TERM_PROGRAM=Retty"));
        assert!(SKILL_MD.contains("RETTY_PREFS"));
        assert!(SKILL_MD.contains("retty hook"));
        assert!(SKILL_MD.contains("register --ensure"));
        assert!(SKILL_MD.contains("RETTY_SESSION_ID"));
        assert!(SETUP_MD.contains("Agent Trait"));
        assert!(SETUP_MD.contains("Step 0: Inspect Your Own Harness Docs"));
        assert!(SETUP_MD.contains("OSC 9;4"));
        assert!(SETUP_MD.contains("notify-osc94"));
        assert!(SETUP_MD.contains("notify-hook"));
        assert!(SETUP_MD.contains("retty hook start"));
        assert!(SETUP_MD.contains("retty hook turn"));
        assert!(SETUP_MD.contains("retty hook stop"));
        assert!(SETUP_MD.contains("retty hook end"));
        assert!(SETUP_MD.contains("--state blocked"));
        assert!(SETUP_MD.contains("--skill-path"));
        for flag in [
            "--agent-session-id",
            "--binding-id",
            "--hook-stdin",
            "--if-unbound",
        ] {
            assert!(SKILL_MD.contains(flag) || SETUP_MD.contains(flag));
        }
        assert!(SKILL_MD.contains("--agent-session-id") && SETUP_MD.contains("--agent-session-id"));
        assert!(SKILL_MD.contains("--binding-id") && SETUP_MD.contains("--binding-id"));
        assert!(SETUP_MD.contains("--hook-stdin"));
        assert!(SETUP_MD.contains("--if-unbound"));
        assert!(SKILL_MD.contains("retty note"));
        assert!(SKILL_MD.contains("capture"));
        assert!(SKILL_MD.contains("LaTeX"));
        assert!(SETUP_MD.contains("retty verify"));
        assert!(SETUP_MD.contains("retty register"));
        assert!(SETUP_MD.contains("prefs --hook"));
    }

    #[test]
    fn skill_hash_and_agent_integration_env_parsing() {
        let hash = skill_sha256();
        assert_eq!(hash.len(), 64);
        assert!(
            hash.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );

        assert!(parse_agent_integration_env(None));
        assert!(parse_agent_integration_env(Some("1")));
        assert!(parse_agent_integration_env(Some("true")));
        assert!(parse_agent_integration_env(Some("")));
        assert!(!parse_agent_integration_env(Some("0")));
        assert!(!parse_agent_integration_env(Some(" false ")));
        assert!(!parse_agent_integration_env(Some("OFF")));

        let env_disabled = vec![
            ("RETTY_AGENT_INTEGRATION".into(), "1".into()),
            ("RETTY_AGENT_INTEGRATION".into(), "0".into()),
        ];
        assert!(!env_enables_agent_integration(&env_disabled));
        let env_enabled = vec![
            ("RETTY_AGENT_INTEGRATION".into(), "0".into()),
            ("RETTY_AGENT_INTEGRATION".into(), "1".into()),
        ];
        assert!(env_enables_agent_integration(&env_enabled));
    }
}
