//! Universal, zero-token turn-end hook capture (`retty capture`).
//!
//! Designed to be wired into any Agent harness's turn-end lifecycle hook
//! (`Stop`, `AfterAgent`, `notify`, etc.):
//! - Outside Retty (`RETTY_SOCKET` unset and no `--socket`): immediately prints `{}`
//!   and exits `0` (<1 ms no-op).
//! - Inside Retty: extracts the Agent's final Markdown response from stdin/argv JSON
//!   or transcript JSONL (preferring `transcript_full.jsonl` when present), resolves
//!   and bundles referenced local images relative to `cwd`, deduplicates against the
//!   session's latest stored note, posts to the daemon tagged with `RETTY_SESSION_ID`,
//!   and always prints `{}` and exits `0` (fail-open, never interrupts an Agent).

use crate::client::Client;
use crate::notes::{MAX_NOTE_BODY_BYTES, MAX_NOTE_PROMPT_BYTES, infer_title, sanitize_title};
use crate::protocol::SessionId;
use serde_json::Value;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MAX_HOOK_STDIN_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TRANSCRIPT_HEAD_BYTES: u64 = 64 * 1024;
const MAX_TRANSCRIPT_TAIL_BYTES: u64 = 8 * 1024 * 1024;
const TRUNCATED_SUFFIX: &str = "\n\n…(truncated at 256 KiB)";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TranscriptRole {
    MainUser,
    Subagent,
    Unknown,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ExtractedReply {
    pub body: String,
    pub prompt: Option<String>,
    pub cwd: Option<PathBuf>,
    pub source: &'static str,
}

pub fn run(
    mut args: impl Iterator<Item = OsString>,
    explicit_socket: Option<&Path>,
) -> io::Result<()> {
    let usage = "usage: retty capture [--binding-id UUID] [--cwd DIR] [--title TITLE] [--dry-run] [JSON_PAYLOAD]";
    let mut cwd_override: Option<PathBuf> = None;
    let mut title_override: Option<String> = None;
    let mut dry_run = false;
    let mut binding_id = None;
    let mut positional: Option<String> = None;

    while let Some(arg) = args.next() {
        if arg == "--binding-id" {
            let Some(token) = args
                .next()
                .and_then(|v| v.to_str()?.parse::<SessionId>().ok())
            else {
                println!("{{}}");
                return Ok(());
            };
            binding_id = Some(token);
        } else if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--cwd" {
            let val = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--cwd requires DIR"))?;
            cwd_override = Some(val);
        } else if let Some(val) = arg.to_str().and_then(|s| s.strip_prefix("--cwd=")) {
            cwd_override = Some(PathBuf::from(val));
        } else if arg == "--title" {
            let val = args
                .next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--title requires UTF-8 text")
                })?;
            title_override = Some(val);
        } else if let Some(val) = arg.to_str().and_then(|s| s.strip_prefix("--title=")) {
            title_override = Some(val.to_owned());
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else if let Some(s) = arg.to_str() {
            // Codex `notify` passes the JSON event payload as the trailing argument.
            positional = Some(s.to_owned());
        }
    }

    let socket = match explicit_socket {
        Some(p) => Some(p.to_path_buf()),
        None => std::env::var_os("RETTY_SOCKET")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    };

    let session_id: Option<SessionId> = std::env::var("RETTY_SESSION_ID")
        .ok()
        .and_then(|raw| raw.parse().ok());
    // An external process may have the socket but no managed terminal identity.
    if !dry_run && (socket.is_none() || session_id.is_none()) {
        println!("{{}}");
        return Ok(());
    }

    let raw_input = read_hook_input(positional.as_deref());
    let Some(raw) = raw_input else {
        if dry_run {
            println!(
                "{}",
                serde_json::json!({"captured": false, "reason": "empty_input"})
            );
        } else {
            println!("{{}}");
        }
        return Ok(());
    };

    let extracted = match parse_hook_payload(&raw) {
        Some(found) => found,
        None => {
            if dry_run {
                println!(
                    "{}",
                    serde_json::json!({"captured": false, "reason": "no_reply_extracted"})
                );
            } else {
                println!("{{}}");
            }
            return Ok(());
        }
    };

    let body = clamp_body(&extracted.body);
    let prompt = extracted.prompt.as_deref().and_then(clamp_prompt);
    let title = match title_override {
        Some(t) if !t.trim().is_empty() => sanitize_title(&t),
        _ => infer_capture_title(&body),
    };
    let base_dir = cwd_override
        .or(extracted.cwd)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    if dry_run {
        let (bundled, warnings) = crate::cli::bundle_note_images(&body, &base_dir);
        let out = serde_json::json!({
            "captured": true,
            "source": extracted.source,
            "title": title,
            "bytes": body.len(),
            "prompt_bytes": prompt.as_ref().map_or(0, String::len),
            "session_id": session_id.map(|s| s.to_string()),
            "cwd": base_dir.display().to_string(),
            "images": bundled.iter().map(|(offer, _)| &offer.src).collect::<Vec<_>>(),
            "warnings": warnings,
            "socket": socket.as_ref().map(|p| p.display().to_string()),
        });
        println!("{}", serde_json::to_string(&out)?);
        return Ok(());
    }

    if let Some(sock) = socket.as_deref() {
        let _ = post_if_new(
            sock, title, session_id, binding_id, prompt, &body, &base_dir,
        );
    }
    // Always fail open with valid empty JSON so strict hook parsers (agy, Claude Code, etc.) succeed.
    println!("{{}}");
    Ok(())
}

pub(crate) fn post_if_new(
    socket: &Path,
    title: String,
    session_id: Option<SessionId>,
    binding_id: Option<SessionId>,
    prompt: Option<String>,
    body: &str,
    base_dir: &Path,
) -> io::Result<()> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut client = Client::connect(socket)?;
    let key = if let Some(token) = binding_id {
        let Some(key) = client
            .agents()?
            .iter()
            .find(|a| a.session_id == session_id && a.binding_id == Some(token))
            .and_then(crate::AgentProfile::conversation_key)
        else {
            return Ok(());
        };
        Some(key)
    } else {
        None
    };
    if let Ok(existing) = client.notes()
        && existing
            .iter()
            .find(|n| n.session_id == session_id && n.conversation_key == key)
            .is_some_and(|latest| latest.body.trim() == trimmed)
    {
        return Ok(());
    }
    let (mut bundled, _warnings) = crate::cli::bundle_note_images(body, base_dir);
    let _ = Client::post_bound_note(
        socket,
        title,
        session_id,
        binding_id,
        prompt,
        body,
        &mut bundled,
    )?;
    Ok(())
}

pub(crate) fn read_hook_input(positional: Option<&str>) -> Option<String> {
    if !io::stdin().is_terminal() {
        let mut buf = Vec::new();
        if io::stdin()
            .take(MAX_HOOK_STDIN_BYTES)
            .read_to_end(&mut buf)
            .is_ok()
            && let Ok(text) = String::from_utf8(buf)
            && !text.trim().is_empty()
        {
            return Some(text);
        }
    }
    positional
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Parses a hook JSON payload (or raw Markdown fallback) into an [`ExtractedReply`].
pub fn parse_hook_payload(raw: &str) -> Option<ExtractedReply> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(json) = serde_json::from_str::<Value>(trimmed) else {
        return None;
    };
    let obj = json.as_object()?;

    if should_skip_event(obj) {
        return None;
    }

    let cwd = extract_cwd(obj);
    let direct_prompt = extract_prompt_from_object(obj);

    // Priority 1: Direct assistant response fields (Claude Code, Codex notify, Gemini CLI, generic).
    for key in [
        "last_assistant_message",
        "last-assistant-message",
        "prompt_response",
        "assistant_message",
        "assistantMessage",
        "final_response",
        "finalResponse",
        "response",
        "output",
        "message",
        "text",
        "content",
    ] {
        if let Some(val) = obj.get(key)
            && let Some(text) = value_to_markdown(val)
        {
            return Some(ExtractedReply {
                body: text,
                prompt: direct_prompt,
                cwd,
                source: key,
            });
        }
    }

    // Priority 2: Transcript JSONL path (Antigravity `Stop` hook, Claude Code transcript, etc.).
    let transcript = obj
        .get("transcriptPath")
        .or_else(|| obj.get("transcript_path"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    if let Some(path) = transcript
        && let Some((text, transcript_prompt)) = extract_turn_from_transcript(Path::new(path))
    {
        return Some(ExtractedReply {
            body: text,
            prompt: direct_prompt.or(transcript_prompt),
            cwd,
            source: "transcript",
        });
    }

    None
}

fn extract_prompt_from_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    for key in [
        "lastUserInput",
        "last_user_input",
        "user_prompt",
        "userPrompt",
        "prompt",
    ] {
        if let Some(val) = obj.get(key)
            && let Some(raw) = value_to_markdown(val)
            && let Some(clean) = clean_user_prompt(&raw)
        {
            return Some(clean);
        }
    }
    if let Some(items) = obj
        .get("input-messages")
        .or_else(|| obj.get("input_messages"))
        .and_then(Value::as_array)
        && let Some(last) = items.last()
        && let Some(raw) = value_to_markdown(last)
        && let Some(clean) = clean_user_prompt(&raw)
    {
        return Some(clean);
    }
    None
}

fn clean_user_prompt(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if let Some(start) = s.find("<USER_REQUEST>") {
        let rest = &s[start + "<USER_REQUEST>".len()..];
        s = match rest.find("</USER_REQUEST>") {
            Some(end) => &rest[..end],
            None => rest,
        };
    }
    if let Some(meta) = s.find("<ADDITIONAL_METADATA>") {
        s = &s[..meta];
    }
    let cleaned = s.trim();
    if cleaned.is_empty() || cleaned.starts_with("<CONTEXT_SUMMARY>") {
        None
    } else {
        Some(cleaned.to_owned())
    }
}

fn should_skip_event(obj: &serde_json::Map<String, Value>) -> bool {
    if is_subagent_hook_event(obj) {
        return true;
    }
    if let Some(reason) = obj
        .get("terminationReason")
        .or_else(|| obj.get("termination_reason"))
        .and_then(Value::as_str)
    {
        let upper = reason.to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "USER_CANCELED" | "USER_CANCELLED" | "CANCELLED" | "CANCELED" | "ERROR" | "ABORTED"
        ) {
            return true;
        }
    }
    if let Some(kind) = obj.get("type").and_then(Value::as_str)
        && kind.starts_with("agent-turn-")
        && kind != "agent-turn-complete"
    {
        return true;
    }
    false
}

/// Extracts an optional canonical agent runtime state (`idle` / `working` / `blocked` / `done`)
/// from a hook JSON object without hardcoding vendor names.
pub(crate) fn extract_hook_run_state(
    obj: &serde_json::Map<String, Value>,
) -> Option<crate::agents::AgentRunState> {
    for key in [
        "state",
        "run_state",
        "runState",
        "agent_state",
        "agentState",
    ] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str)
            && let Some(parsed) = crate::agents::AgentRunState::parse(raw)
        {
            return Some(parsed);
        }
    }
    for key in [
        "blocked",
        "needs_input",
        "needsInput",
        "awaiting_approval",
        "awaitingApproval",
    ] {
        if obj.get(key).and_then(Value::as_bool) == Some(true) {
            return Some(crate::agents::AgentRunState::Blocked);
        }
    }
    None
}

/// Extracts the native harness conversation/session ID from a hook JSON object.
pub(crate) fn extract_conversation_id(obj: &serde_json::Map<String, Value>) -> Option<String> {
    for key in [
        "conversation_id",
        "conversationId",
        "session_id",
        "sessionId",
        "thread_id",
        "thread-id",
        "threadId",
    ] {
        if let Some(id) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(id.to_owned());
        }
    }
    None
}

/// Returns `true` when the hook payload carries a non-empty user prompt.
pub(crate) fn has_explicit_user_input(obj: &serde_json::Map<String, Value>) -> bool {
    extract_prompt_from_object(obj).is_some()
}

/// Inspects the first non-empty JSONL line of a transcript file (bounded to 64 KiB) to classify
/// whether the conversation was started by a real user or spawned as a subagent.
pub(crate) fn inspect_transcript_role(path: &Path) -> TranscriptRole {
    let candidate = sibling_full_transcript(path)
        .filter(|full| full.is_file())
        .unwrap_or_else(|| path.to_path_buf());
    let Ok(file) = File::open(&candidate) else {
        return TranscriptRole::Unknown;
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_TRANSCRIPT_HEAD_BYTES)
        .read_to_end(&mut buf)
        .is_err()
    {
        return TranscriptRole::Unknown;
    }
    let head = String::from_utf8_lossy(&buf);
    for line in head.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(first)) = serde_json::from_str::<Value>(trimmed) else {
            return TranscriptRole::Unknown;
        };
        if is_user_boundary(&first) {
            return TranscriptRole::MainUser;
        }
        if is_subagent_transcript_step0(&first) {
            return TranscriptRole::Subagent;
        }
        return TranscriptRole::Unknown;
    }
    TranscriptRole::Unknown
}

pub(crate) fn transcript_role_from_hook(obj: &serde_json::Map<String, Value>) -> TranscriptRole {
    let Some(path) = obj
        .get("transcriptPath")
        .or_else(|| obj.get("transcript_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return TranscriptRole::Unknown;
    };
    inspect_transcript_role(Path::new(path))
}

fn is_subagent_transcript_step0(obj: &serde_json::Map<String, Value>) -> bool {
    let source = obj.get("source").and_then(Value::as_str);
    let kind = obj.get("type").and_then(Value::as_str);
    if source != Some("SYSTEM") || kind != Some("SYSTEM_MESSAGE") {
        return false;
    }
    let step_zero = obj.get("step_index").and_then(Value::as_u64) == Some(0);
    let content = obj
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    step_zero || content.contains("sender=") || content.contains("[Message]")
}

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_truthy_subagent_value(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let t = s.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("false") && t != "0"
        }
        _ => false,
    }
}

/// Detects whether a lifecycle hook event belongs to a spawned subagent rather than the user's
/// primary conversation. Never relies solely on environment variables, because harnesses such as
/// Antigravity omit `ANTIGRAVITY_ROOT_CONVERSATION_ID` from hook subprocesses.
pub(crate) fn is_subagent_hook_event(obj: &serde_json::Map<String, Value>) -> bool {
    let conv_id = extract_conversation_id(obj);

    // 1. Explicit payload markers across harnesses (Antigravity, Claude Code, generic).
    if non_empty_str(obj.get("parentConversationId")).is_some()
        || non_empty_str(obj.get("parent_conversation_id")).is_some()
        || is_truthy_subagent_value(obj.get("isSubagent"))
        || is_truthy_subagent_value(obj.get("is_subagent"))
        || is_truthy_subagent_value(obj.get("subagent"))
    {
        return true;
    }
    if let Some(root) = non_empty_str(obj.get("rootConversationId"))
        .or_else(|| non_empty_str(obj.get("root_conversation_id")))
        && conv_id.as_deref().is_some_and(|cid| cid != root)
    {
        return true;
    }
    if let Some(ev) = non_empty_str(obj.get("hookEventName"))
        .or_else(|| non_empty_str(obj.get("hook_event_name")))
        && ev.to_ascii_lowercase().contains("subagent")
    {
        return true;
    }

    // 2. Environment markers when present (compare env-to-env only, never cross-comparing an
    //    inherited tool-shell `ANTIGRAVITY_ROOT_CONVERSATION_ID` against synthetic payloads).
    if std::env::var("ANTIGRAVITY_PARENT_CONVERSATION_ID")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return true;
    }
    if let (Ok(root), Ok(env_conv)) = (
        std::env::var("ANTIGRAVITY_ROOT_CONVERSATION_ID"),
        std::env::var("ANTIGRAVITY_CONVERSATION_ID"),
    ) {
        let root = root.trim();
        let env_conv = env_conv.trim();
        if !root.is_empty() && !env_conv.is_empty() && env_conv != root {
            return true;
        }
    }

    // 3. Structural transcript check: Antigravity subagents start with a SYSTEM_MESSAGE
    //    (e.g. `[Message] ... sender=<parent>`) and have no explicit user input.
    !has_explicit_user_input(obj) && transcript_role_from_hook(obj) == TranscriptRole::Subagent
}

fn extract_cwd(obj: &serde_json::Map<String, Value>) -> Option<PathBuf> {
    if let Some(dir) = obj
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(dir));
    }
    for key in ["workspacePaths", "workspace_paths"] {
        if let Some(first) = obj
            .get(key)
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(first));
        }
    }
    None
}

fn value_to_markdown(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(s) = item.as_str() {
                    if !s.trim().is_empty() {
                        parts.push(s.trim().to_owned());
                    }
                } else if let Some(map) = item.as_object() {
                    let is_text = map
                        .get("type")
                        .and_then(Value::as_str)
                        .is_none_or(|t| t == "text" || t == "output_text");
                    if is_text
                        && let Some(t) = map
                            .get("text")
                            .or_else(|| map.get("content"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        parts.push(t.to_owned());
                    }
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        }
        Value::Object(map) => map
            .get("content")
            .or_else(|| map.get("text"))
            .and_then(value_to_markdown),
        _ => None,
    }
}

/// Reads the most recent assistant final reply from a JSONL transcript file, preferring a
/// sibling `transcript_full.jsonl` when present so truncated fields are recovered intact.
pub fn extract_from_transcript(path: &Path) -> Option<String> {
    extract_turn_from_transcript(path).map(|(body, _)| body)
}

fn extract_turn_from_transcript(path: &Path) -> Option<(String, Option<String>)> {
    let candidate = sibling_full_transcript(path)
        .filter(|full| full.is_file())
        .unwrap_or_else(|| path.to_path_buf());
    let tail = read_file_tail(&candidate, MAX_TRANSCRIPT_TAIL_BYTES).ok()?;
    extract_last_turn_from_jsonl(&tail)
}

fn sibling_full_transcript(path: &Path) -> Option<PathBuf> {
    if path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl") {
        Some(path.with_file_name("transcript_full.jsonl"))
    } else {
        None
    }
}

fn read_file_tail(path: &Path, max_bytes: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let skip_first_line = if len > max_bytes {
        file.seek(SeekFrom::Start(len - max_bytes))?;
        true
    } else {
        false
    };
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    if skip_first_line && let Some(idx) = text.find('\n') {
        return Ok(text[idx + 1..].to_owned());
    }
    Ok(text)
}

fn extract_last_turn_from_jsonl(jsonl: &str) -> Option<(String, Option<String>)> {
    let mut found_reply: Option<String> = None;
    let mut saw_subagent_step0 = false;
    for line in jsonl.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if is_user_boundary(&obj) {
            let reply = found_reply?;
            let user_text = obj
                .get("content")
                .and_then(value_to_markdown)
                .or_else(|| obj.get("message").and_then(value_to_markdown))
                .or_else(|| obj.get("text").and_then(value_to_markdown))
                .and_then(|raw| clean_user_prompt(&raw));
            return Some((reply, user_text));
        }
        if is_subagent_transcript_step0(&obj) {
            saw_subagent_step0 = true;
        }

        if found_reply.is_some() {
            continue;
        }

        // Antigravity transcript format: `type == "PLANNER_RESPONSE"`, final reply has no `tool_calls`.
        if obj.get("type").and_then(Value::as_str) == Some("PLANNER_RESPONSE") {
            let has_tool_calls = obj
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if !has_tool_calls && let Some(text) = obj.get("content").and_then(value_to_markdown) {
                found_reply = Some(text);
            }
            continue;
        }

        // Claude Code / OpenAI / generic JSONL transcript entries.
        let role = obj
            .get("role")
            .or_else(|| obj.get("type"))
            .or_else(|| obj.get("message").and_then(|m| m.get("role")))
            .and_then(Value::as_str);
        if matches!(role, Some("assistant" | "model")) {
            let content_val = obj
                .get("message")
                .and_then(|m| m.get("content"))
                .or_else(|| obj.get("content"));
            let has_tool_calls = obj
                .get("tool_calls")
                .or_else(|| obj.get("message").and_then(|m| m.get("tool_calls")))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
                || content_val.and_then(Value::as_array).is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item.get("type").and_then(Value::as_str) == Some("tool_use"))
                });
            if has_tool_calls {
                continue;
            }
            let extracted = obj
                .get("content")
                .and_then(value_to_markdown)
                .or_else(|| obj.get("message").and_then(value_to_markdown))
                .or_else(|| obj.get("text").and_then(value_to_markdown));
            if let Some(text) = extracted {
                found_reply = Some(text);
            }
        }
    }
    if saw_subagent_step0 {
        return None;
    }
    found_reply.map(|reply| (reply, None))
}

fn is_user_boundary(obj: &serde_json::Map<String, Value>) -> bool {
    if obj
        .get("source")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "USER" || s.starts_with("USER_"))
    {
        return true;
    }
    let kind = obj
        .get("type")
        .or_else(|| obj.get("role"))
        .and_then(Value::as_str);
    if matches!(kind, Some("USER_INPUT" | "user_input")) {
        return true;
    }
    if matches!(kind, Some("user")) {
        // In Claude Code transcripts, tool results also carry `type: "user"` with `tool_result` blocks.
        let is_tool_result = obj
            .get("message")
            .and_then(|m| m.get("content"))
            .or_else(|| obj.get("content"))
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                !arr.is_empty()
                    && arr
                        .iter()
                        .all(|item| item.get("type").and_then(Value::as_str) == Some("tool_result"))
            });
        return !is_tool_result;
    }
    false
}

pub(crate) fn clamp_body(body: &str) -> String {
    if body.len() <= MAX_NOTE_BODY_BYTES {
        return body.to_owned();
    }
    let budget = MAX_NOTE_BODY_BYTES.saturating_sub(TRUNCATED_SUFFIX.len());
    let mut end = budget.min(body.len());
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + TRUNCATED_SUFFIX.len());
    out.push_str(&body[..end]);
    out.push_str(TRUNCATED_SUFFIX);
    out
}

pub(crate) fn clamp_prompt(prompt: &str) -> Option<String> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= MAX_NOTE_PROMPT_BYTES {
        return Some(trimmed.to_owned());
    }
    let suffix = "…";
    let budget = MAX_NOTE_PROMPT_BYTES.saturating_sub(suffix.len());
    let mut end = budget.min(trimmed.len());
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{}{suffix}", &trimmed[..end]))
}

/// Infers a readable note title for an auto-captured AI reply: uses the first Markdown heading
/// when present, otherwise a clean 48-character summary of the first non-empty text line.
pub fn infer_capture_title(body: &str) -> String {
    let heading = infer_title(body, None);
    if heading != "Note" {
        return heading;
    }
    for line in body.lines() {
        let mut s = line.trim();
        if s.is_empty() || s.starts_with("```") || s.starts_with("~~~") || s.starts_with("---") {
            continue;
        }
        while let Some(rest) = s
            .strip_prefix("> ")
            .or_else(|| s.strip_prefix("- [ ] "))
            .or_else(|| s.strip_prefix("- [x] "))
            .or_else(|| s.strip_prefix("- [X] "))
            .or_else(|| s.strip_prefix("- "))
            .or_else(|| s.strip_prefix("* "))
        {
            s = rest.trim_start();
        }
        let plain = strip_inline_markdown(s);
        let compact = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        if !compact.is_empty() {
            let mut chars = compact.chars();
            let head: String = chars.by_ref().take(48).collect();
            let candidate = if chars.next().is_some() {
                format!("{head}…")
            } else {
                head
            };
            return sanitize_title(&candidate);
        }
    }
    "AI Reply".to_owned()
}

fn strip_inline_markdown(input: &str) -> String {
    // Simplify `[label](url)` into `label` and remove `*`/`_`/`~`/`\`` emphasis markers.
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(close_bracket) = input[i + 1..].find(']')
        {
            let after = i + 1 + close_bracket + 1;
            if bytes.get(after) == Some(&b'(')
                && let Some(close_paren) = input[after + 1..].find(')')
            {
                let label = &input[i + 1..i + 1 + close_bracket];
                out.push_str(label);
                i = after + 1 + close_paren + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        if !matches!(ch, '*' | '`' | '~') {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn extracts_claude_codex_and_gemini_direct_payloads() {
        let claude = r###"{"hook_event_name":"Stop","last_assistant_message":"## Summary\n\nAll tests pass.","cwd":"/tmp/app"}"###;
        let parsed = parse_hook_payload(claude).unwrap();
        assert_eq!(parsed.source, "last_assistant_message");
        assert_eq!(parsed.body, "## Summary\n\nAll tests pass.");
        assert_eq!(parsed.cwd, Some(PathBuf::from("/tmp/app")));

        let codex = r#"{"type":"agent-turn-complete","last-assistant-message":"Done refactoring.","cwd":"/work"}"#;
        let parsed = parse_hook_payload(codex).unwrap();
        assert_eq!(parsed.source, "last-assistant-message");
        assert_eq!(parsed.body, "Done refactoring.");

        let gemini = r#"{"prompt_response":"Answer with $E=mc^2$."}"#;
        let parsed = parse_hook_payload(gemini).unwrap();
        assert_eq!(parsed.source, "prompt_response");
        assert_eq!(parsed.body, "Answer with $E=mc^2$.");
    }

    #[test]
    fn skips_aborted_and_non_complete_hook_events() {
        assert!(
            parse_hook_payload(
                r#"{"terminationReason":"USER_CANCELED","last_assistant_message":"partial"}"#
            )
            .is_none()
        );
        assert!(
            parse_hook_payload(r#"{"type":"agent-turn-start","last-assistant-message":"ignored"}"#)
                .is_none()
        );
    }

    #[test]
    fn extracts_untruncated_reply_from_antigravity_transcript_full_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let compact = dir.path().join("transcript.jsonl");
        let full = dir.path().join("transcript_full.jsonl");
        let mut f1 = File::create(&compact).unwrap();
        writeln!(
            f1,
            r#"{{"source":"USER","type":"USER_INPUT","content":"Explain math"}}"#
        )
        .unwrap();
        writeln!(
            f1,
            r#"{{"source":"MODEL","type":"PLANNER_RESPONSE","content":"Truncated...","truncated_fields":["content"]}}"#
        )
        .unwrap();
        let mut f2 = File::create(&full).unwrap();
        writeln!(
            f2,
            r#"{{"source":"USER","type":"USER_INPUT","content":"Explain math"}}"#
        )
        .unwrap();
        writeln!(
            f2,
            r#"{{"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{{"name":"read_file"}}],"content":"intermediate"}}"#
        )
        .unwrap();
        writeln!(
            f2,
            r###"{{"source":"MODEL","type":"PLANNER_RESPONSE","content":"## Full Derivation\n\n$$a^2 + b^2 = c^2$$"}}"###
        )
        .unwrap();

        let hook_json = serde_json::json!({
            "terminationReason": "NO_TOOL_CALL",
            "transcriptPath": compact.display().to_string(),
            "cwd": dir.path().display().to_string(),
        })
        .to_string();
        let parsed = parse_hook_payload(&hook_json).unwrap();
        assert_eq!(parsed.source, "transcript");
        assert_eq!(parsed.body, "## Full Derivation\n\n$$a^2 + b^2 = c^2$$");
        assert_eq!(parsed.prompt.as_deref(), Some("Explain math"));
    }

    #[test]
    fn stops_at_user_boundary_so_old_replies_are_never_recaptured() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let mut f = File::create(&path).unwrap();
        writeln!(f, r#"{{"role":"assistant","content":"Old turn answer"}}"#).unwrap();
        writeln!(f, r#"{{"role":"user","content":"New turn prompt"}}"#).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"Let me check..."}},{{"type":"tool_use","name":"bash"}}]}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","content":"ok"}}]}}}}"#
        )
        .unwrap();
        assert!(extract_from_transcript(&path).is_none());
    }

    #[test]
    fn skips_subagent_hook_payloads_and_antigravity_subagent_transcripts() {
        // Explicit payload markers across harnesses.
        for payload in [
            r#"{"conversationId":"sub-1","parentConversationId":"main-1","last_assistant_message":"internal"}"#,
            r#"{"conversationId":"sub-1","isSubagent":true,"last_assistant_message":"internal"}"#,
            r#"{"conversationId":"sub-1","rootConversationId":"main-1","last_assistant_message":"internal"}"#,
            r#"{"hookEventName":"SubagentStop","last_assistant_message":"internal"}"#,
        ] {
            assert!(
                parse_hook_payload(payload).is_none(),
                "subagent payload must be skipped: {payload}"
            );
        }

        // Antigravity subagent transcript (no env vars, no isSubagent field — only step 0 SYSTEM_MESSAGE).
        let dir = tempfile::tempdir().unwrap();
        let sub_path = dir.path().join("sub_transcript.jsonl");
        let mut sub_file = File::create(&sub_path).unwrap();
        writeln!(
            sub_file,
            r#"{{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"The following is a <SYSTEM_MESSAGE>...\n[Message] timestamp=2026-12-17T14:33:33Z sender=3eefa792-0000-0000-0000-000000000001 priority=MESSAGE_PRIORITY_HIGH content=Research codebase"}}"#
        )
        .unwrap();
        writeln!(
            sub_file,
            r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Internal subagent findings"}}"#
        )
        .unwrap();

        let sub_hook = serde_json::json!({
            "hookEventName": "Stop",
            "conversationId": "cccb13ac-0000-0000-0000-000000000002",
            "transcriptPath": sub_path.display().to_string(),
            "lastUserInput": "",
            "terminationReason": "NO_TOOL_CALL",
        })
        .to_string();
        assert_eq!(inspect_transcript_role(&sub_path), TranscriptRole::Subagent);
        assert!(parse_hook_payload(&sub_hook).is_none());
        assert!(extract_from_transcript(&sub_path).is_none());

        // Real Antigravity main conversation (step 0 USER_EXPLICIT + step 1 SYSTEM_SDK prefs).
        let main_path = dir.path().join("main_transcript.jsonl");
        let mut main_file = File::create(&main_path).unwrap();
        writeln!(
            main_file,
            r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nSummarize results\n</USER_REQUEST>"}}"#
        )
        .unwrap();
        writeln!(
            main_file,
            r#"{{"step_index":1,"source":"SYSTEM_SDK","type":"SYSTEM_MESSAGE","status":"DONE","content":"[Retty Live User Reply Preferences]"}}"#
        )
        .unwrap();
        writeln!(
            main_file,
            r###"{{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"## Final Main Answer"}}"###
        )
        .unwrap();

        let main_hook = serde_json::json!({
            "hookEventName": "Stop",
            "conversationId": "3eefa792-0000-0000-0000-000000000001",
            "transcriptPath": main_path.display().to_string(),
            "lastUserInput": "Summarize results",
            "terminationReason": "NO_TOOL_CALL",
        })
        .to_string();
        assert_eq!(
            inspect_transcript_role(&main_path),
            TranscriptRole::MainUser
        );
        let parsed = parse_hook_payload(&main_hook).expect("main conversation must capture");
        assert_eq!(parsed.body, "## Final Main Answer");
        assert_eq!(parsed.prompt.as_deref(), Some("Summarize results"));
    }

    #[test]
    fn infer_capture_title_prefers_heading_else_clean_first_line() {
        assert_eq!(
            infer_capture_title("## Root Cause\n\nDetails here"),
            "Root Cause"
        );
        assert_eq!(
            infer_capture_title("- **Fixed** [parser.rs](file:///parser.rs) bug cleanly."),
            "Fixed parser.rs bug cleanly."
        );
    }
}
