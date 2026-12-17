//! Built-in Retty Agent Skill, live bootstrap playbook, and environment contract.
//!
//! Retty never hardcodes per-agent adapters or edits third-party agent config
//! directories. Instead, the daemon exposes:
//! - an ultra-slim runtime `SKILL.md` (`$RETTY_SKILL`, `retty skill`)
//! - live user Reply Preferences (`$RETTY_PREFS`, `retty prefs [--hook]`)
//! - a full one-time Self-Bootstrap guide (`retty skill --setup`)
//! - an end-to-end diagnostic verifier (`retty verify --json`)
//! - a self-registration table (`retty register` / `retty agents`)

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Comma-separated capability tokens advertised in `RETTY_CAPABILITIES`.
pub const CAPABILITIES: &str = "note,note-images,capture,prefs,verify,register,conversation-binding,math,mermaid,send,inbox,mesh";

/// Slim, low-token runtime Skill document synced to `$RETTY_SKILL` and `retty skill`.
pub const SKILL_MD: &str = r#"---
name: retty
description: >
  Retty terminal workspace protocol (`TERM_PROGRAM=Retty` or `RETTY_SOCKET` set).
  Register this Agent for each managed terminal before the first reply.
  Follow live user Reply Preferences (`$RETTY_PREFS`), deliver rich Markdown
  (+ LaTeX math, Mermaid, local images) into this tab's Scratchpad, plus file
  delivery (`retty send`/`inbox`) and cross-machine mesh (`retty peers`/`exec`).
  Skip completely outside Retty.
---

# Retty Workspace Protocol

**Gate**: Active ONLY when `TERM_PROGRAM=Retty` or `RETTY_SOCKET` is non-empty. Outside Retty, ignore completely.

## On every new terminal session

- Require the inherited RETTY_SOCKET, executable RETTY_CLI and RETTY_SESSION_ID together. Never invent or borrow a session ID, socket, or executable. Without a complete context, continue normally in chat without posting to a Scratchpad.
- Check the current registration first. On protocol 16 with a stable native conversation ID add `--agent-session-id "$THREAD"` to both registration commands (or pass `--hook-stdin` from lifecycle hooks so Retty skips subagent payloads/transcripts natively and protects existing live PTY bindings on unverified `SessionStart`). Match both IDs. Keep the returned `binding_id` for capture, manual notes and cleanup. Never replace a named binding with a bare `--ensure`, and on turn start (`PreInvocation` with `invocationNum == 0`) re-ensure against the daemon rather than blindly trusting a stale local cache file.
- Once per session, run `"$RETTY_CLI" register --ensure --name "YOUR_AGENT_NAME" --json` with your actual stable name and the same ID and hook modes used at setup. Check that the returned session_id matches RETTY_SESSION_ID. Repeating --ensure preserves existing checks. A different terminal needs its own registration, even on the same host.
- If registration fails, keep the answer in chat. Inspect `"$RETTY_CLI" context --json` in this terminal. Never claim delivery or silently edit harness configuration. Use `"$RETTY_CLI" skill --setup` only for installation or repair.
- For conversation bindings, append `--binding-id "$BINDING"` to capture, note and agents --delete. Reject late events for another conversation. Without a stable native ID keep the pad local to this PTY.
- When an agent-end hook is supported, release this binding with `"$RETTY_CLI" agents --delete YOUR_AGENT_ID` in the same session, never on each turn.

## Live Reply Preferences & Pre-Reply Self-Review

- If `$RETTY_PREFS` exists and is non-empty (or via `"$RETTY_CLI" prefs`), treat it as the user's live reply style and structure contract. If no context-injection hook already injected it for this session, read it once at session start.
- Before finalizing any substantive reply, organize your answer to match the user's preferences and run a quick self-review (cut fluff/flattery, keep conclusions crystal clear and easy to scan).

## Output & Scratchpad Delivery

- Write concise, conclusion-first Markdown directly: GFM tables, LaTeX math (`$...$` / `$$...$$`), Mermaid (` ```mermaid `), and real local image paths (`![caption](./plot.png)`). Avoid throwaway HTML pages unless true custom interactivity is required.
- **With turn-end capture hook active (`"$RETTY_CLI" capture`)**: write your final Markdown reply **once** in your normal response. The hook automatically syncs it (with bundled images, scoped to `RETTY_SESSION_ID`) into this tab's Scratchpad at **0 extra tokens**—do **not** duplicate your final reply with manual `retty note`.
- **Fallback (no turn-end hook configured)**: for structured reports, math, diagrams, or images (>15 lines), push via `"$RETTY_CLI" note --title "Title" <<'EOF' ... EOF`, then print a 2–3 line summary in the terminal.

## Workspace Commands (On-Demand)

- Read live reply preferences: `"$RETTY_CLI" prefs`
- Manual / mid-turn note: `"$RETTY_CLI" note --title "Title" [--file ./doc.md]`
- Deliver downloadable files to desktop Inbox: `"$RETTY_CLI" send -- ./file1 ./file2` (list received: `"$RETTY_CLI" inbox --json`)
- Cross-machine peer mesh: `"$RETTY_CLI" peers --json` · `"$RETTY_CLI" exec <node> -- <cmd>` · `"$RETTY_CLI" send --to <node> -- <file>`
- Inspect / re-verify / re-bootstrap: `"$RETTY_CLI" context --json` · `"$RETTY_CLI" verify --json` · `"$RETTY_CLI" skill --setup`
"#;

/// One-time Self-Bootstrap, Verification, and Registration playbook (`retty skill --setup`).
pub const SETUP_MD: &str = r####"# Retty Self-Bootstrap, Verification & Registration Protocol

Retty does **not** hardcode per-agent adapters or edit your config files. Instead, complete this one-time bootstrap using **your own harness's native configuration conventions** (prefer global user config so it works across workspaces, and **merge cleanly**—never overwrite existing user hooks or rules).

---

## Step 1: Install the Slim Persistent Skill

Install the runtime skill from `"$RETTY_SKILL"` (or `"$RETTY_CLI" skill`) into your harness's native skill directory under the name `retty`.
- Keep it slim so ongoing turns pay minimal tokens.
- Keep the environment gate: active ONLY when `TERM_PROGRAM=Retty` or `RETTY_SOCKET` is set.

---

## Session lifecycle

Installing a skill and binding a terminal are separate operations. Prefer a native session-start hook that runs this command with the actual Agent name, ID and supported modes. Without such a hook follow the runtime skill at the beginning of each session. For a JSON hook, suppress CLI output and emit the response your harness requires.

```sh
if [ -n "$RETTY_SESSION_ID" ] && [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ]; then
  "$RETTY_CLI" register --ensure --name "YOUR_AGENT_NAME" --json >/dev/null
fi
```

The command checks membership in a running PTY. Never copy identifiers from another shell. Verify that the response from a manual run matches RETTY_SESSION_ID. Run the full verification below on installation and after changing hooks. Do not run diagnostic probes on each turn.

### Protocol 16: resume the correct Scratchpad

Use the main harness conversation ID only when stable across resume. Check the native hook payload for `session_id`, `sessionId` or `conversationId`. Never infer it from a directory, PTY, timestamp, user prompt or turn. **Never rely solely on `*_ROOT_CONVERSATION_ID` environment variables to filter subagents**—harnesses such as Antigravity omit them from hook subprocesses. Instead, pass `--hook-stdin` to `register --ensure` (and `--if-unbound` on `SessionStart`) so Retty inspects both hook payload markers and `transcriptPath` step 0 (skipping subagent `SYSTEM_MESSAGE` transcripts) and refuses to steal an active PTY binding during an unverified `SessionStart`. Without a stable ID or on protocol 15 use the PTY-only examples below.

For a named conversation adapt the examples in steps 2 and 5 as follows.

1. At startup and turn start (`PreInvocation` with `invocationNum == 0` / resume), pipe hook stdin to `register --ensure --hook-stdin` (or pass `--agent-session-id "$THREAD"`, plus `--if-unbound` on `SessionStart`). Read the JSON response instead of discarding it (an empty `{}` means a subagent or protected PTY was skipped). Verify `session_id` against `RETTY_SESSION_ID` and `agent_session_id` against the native conversation. Save the returned `binding_id` privately per host, PTY, harness and conversation. Do **not** skip `PreInvocation` (`invocationNum == 0`) solely because a local cache file exists: `register --ensure` is an O(1) idempotent no-op when already bound and automatically self-heals if the daemon restarted or a binding was displaced. A new PTY taking over invalidates the earlier binding.
2. On a real Stop check the event belongs to the same conversation (not a subagent) and use `"$RETTY_CLI" capture --binding-id "$BINDING"`. `retty capture` and `retty prefs --hook` also skip subagent payloads and subagent transcripts natively. Use the same `--binding-id` flag on manual `note` commands. Never retrieve an arbitrary current writer for a late event. Verification sends a synthetic Stop without a conversation ID, which uses unbound capture and must not appear in a named pad.
3. On session end call `"$RETTY_CLI" agents --delete "$AGENT_ID" --binding-id "$BINDING"` from the original terminal. Discard the cached token. Never retry a stale write without its token.

## Step 2: Wire the Turn-End Auto-Capture Hook (`retty capture`)

If your harness supports a **turn-end / stop lifecycle hook** (runs when you finish replying and wait for user input — e.g. `Stop`, `AfterAgent`, `notify`), wire one of these exact one-line commands (recommended timeout `10` s):

1. **Stdin JSON hooks** (Antigravity `Stop`, Claude Code `Stop`, Gemini CLI `AfterAgent`, etc.):
   ```sh
   [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" capture || printf '{}\n'
   ```
2. **Trailing CLI argument JSON hooks** (e.g. Codex `notify`):
   ```sh
   sh -c '[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" capture "$@" || printf "{}\n"' _
   ```

Why this works with zero parsing glue: `retty capture` natively reads direct reply fields (`last_assistant_message`, `last-assistant-message`, `prompt_response`, `response`, `message`, `content`) OR JSONL transcripts (`transcriptPath`/`transcript_path`, automatically preferring sibling `transcript_full.jsonl`), skips aborted turns, bundles local images, deduplicates repeat fires, routes to this tab via `RETTY_SESSION_ID`, always outputs `{}` with exit `0`, and no-ops in `<1 ms` outside Retty.
- If your harness has no turn-end hook system, skip Step 2 (`hook_mode=manual-note`).

---

## Step 3: Wire Live Reply Preferences (`retty prefs --hook`)

Retty syncs the user's live Reply Preferences from Settings directly to `"$RETTY_PREFS"` on local and remote hosts.

- **Preferred (strongest)**: If your harness supports a `SessionStart`, `PreInvocation`, `UserPromptSubmit`, or `BeforeAgent` context-injection hook, wire it to `"$RETTY_CLI" prefs --hook` using the output format matching your harness's strict schema:
  - Auto-detect stdin schema:
    ```sh
    [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" prefs --hook || printf '{}\n'
    ```
  - Explicit Antigravity (`SessionStart` / `PreInvocation` protojson `injectSteps`, auto-debounced to `invocationNum == 0`):
    ```sh
    [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" prefs --hook --format inject-steps || printf '{}\n'
    ```
  - Explicit Claude Code / Gemini CLI (`hookSpecificOutput.additionalContext`):
    ```sh
    [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" prefs --hook --format additional-context || printf '{}\n'
    ```
  - Plain stdout context injection:
    ```sh
    [ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" prefs --hook --format plain || true
    ```
- **Universal fallback**: If your harness has no context-injection hook, skip Step 3 (`prefs_mode=skill-read`); the slim Skill already instructs you to read `"$RETTY_PREFS"` at session start and self-review before replying.

---

## Step 4: Run Full Diagnostic Verification (`retty verify`) & Self-Heal Loop

Run Retty's built-in end-to-end diagnostic suite, passing the **exact** hook commands (and transcript path if applicable) you configured, and save the JSON output to a temporary file. Use the same shell for steps 4 and 5:

```sh
report=$(mktemp) || exit 1
trap 'rm -f "$report"' EXIT
"$RETTY_CLI" verify --json \
  --hook-cmd '[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" capture || printf "{}\n"' \
  --prefs-hook-cmd '[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" prefs --hook || printf "{}\n"' \
  > "$report"
```

(Adjust flags to match what you actually configured: use `--hook-argv-cmd` for argv-based hooks, omit `--hook-cmd` / `--prefs-hook-cmd` if unsupported, and add `--transcript /path/to/transcript.jsonl` if your harness passes a transcript path.)

**Inspect `"$report"` carefully**:
- Every check returns `{ "name", "status": "pass|warn|fail|skip", "detail", "fix_hint" }`.
- If **any** check reports `"fail"` (or an unexpected `"warn"`), read its `detail` and `fix_hint`, fix your configuration or hook command, and **re-run `retty verify --json`** until all supported features pass cleanly.

---

## Step 5: Self-Register Your Verified Agent Profile (`retty register`)

Once verification finishes, register your own identity, paths, modes, and the exact verification report into Retty Daemon so Retty can collaborate natively with you (and show your live health badge in UI) without any hardcoded per-agent logic:

```sh
"$RETTY_CLI" register \
  --name "<Your Agent Name>" \
  --hook-mode "<turn-end-hook|manual-note|none>" \
  --prefs-mode "<hook-inject|skill-read|none>" \
  --skill-path "<installed SKILL.md path>" \
  --hook-path "<installed hook config path, if any>" \
  --capabilities "skill,note,capture,prefs,send,mesh" \
  --verify-json "$report" \
  --json
rm -f "$report"
```

Finally, report concisely to the user (following `"$RETTY_PREFS"` if set):
1. Installed Skill & Hook paths,
2. Full `retty verify` pass/warn/fail/skip breakdown,
3. Confirmation that `retty register` succeeded.
"####;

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
        assert!(SKILL_MD.contains("TERM_PROGRAM=Retty"));
        assert!(SKILL_MD.contains("RETTY_PREFS"));
        assert!(SKILL_MD.contains("register --ensure"));
        assert!(SKILL_MD.contains("RETTY_SESSION_ID"));
        assert!(SETUP_MD.contains("session-start hook"));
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
        assert!(SKILL_MD.contains("--hook-stdin") && SETUP_MD.contains("--hook-stdin"));
        assert!(SETUP_MD.contains("--if-unbound"));
        assert!(SKILL_MD.contains("retty note"));
        assert!(SKILL_MD.contains("capture"));
        assert!(SKILL_MD.contains("LaTeX"));
        assert!(SETUP_MD.contains("retty verify"));
        assert!(SETUP_MD.contains("retty register"));
        assert!(SETUP_MD.contains("prefs --hook"));
    }
}
