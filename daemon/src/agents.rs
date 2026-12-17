//! Live user Reply Preferences (`PREFS.md`) and Agent Self-Registration (`agents.json`).
//!
//! Retty never hardcodes per-agent adapters or writes into third-party agent config
//! directories. Instead:
//! - Desktop Settings syncs the user's Reply Preferences to every local & remote daemon
//!   (`PREFS.md`, exported to every PTY as `RETTY_PREFS` and served via `retty prefs`).
//! - After running Retty's bootstrap setup and `retty verify --json`, any Agent registers
//!   its own identity, capabilities, hook/prefs mode, and diagnostic health snapshot via
//!   `retty register`, which streams live to Desktop UI.

use crate::client::Client;
use crate::protocol::SessionId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub const MAX_PREFS_BYTES: usize = 32 * 1024;
pub const MAX_REGISTERED_AGENTS: usize = 32;
pub const MAX_AGENT_CAPABILITIES: usize = 32;
pub const MAX_AGENT_CHECKS: usize = 24;

const MAX_HOOK_STDIN_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Skip,
}

/// Authoritative lifecycle runtime state of a registered Agent session, updated by
/// `retty hook <start|turn|stop|end>` (or `retty register --state`) and streamed live.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunState {
    Idle,
    Working,
    Blocked,
    Done,
}

impl AgentRunState {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "idle" | "ready" | "waiting" => Some(Self::Idle),
            "working" | "running" | "busy" | "thinking" => Some(Self::Working),
            "blocked" | "needs_input" | "needs-input" | "awaiting_approval"
            | "awaiting-approval" => Some(Self::Blocked),
            "done" | "completed" | "complete" | "finished" => Some(Self::Done),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VerifyCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
}

impl VerifyCheck {
    pub fn validate(&self) -> io::Result<()> {
        if self.name.trim().is_empty() || self.name.len() > 64 {
            return Err(invalid_input("invalid check name"));
        }
        if self.detail.len() > 512 {
            return Err(invalid_input("check detail exceeds 512 bytes"));
        }
        if self.fix_hint.as_deref().is_some_and(|h| h.len() > 512) {
            return Err(invalid_input("check fix_hint exceeds 512 bytes"));
        }
        Ok(())
    }
}

/// Self-reported metadata and latest verification results for an Agent running in Retty.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentProfile {
    /// Stable profile identifier (e.g. `antigravity`, `claude-code`, `codex`).
    pub id: String,
    /// Display name (e.g. `Antigravity`, `Claude Code`, `Codex`).
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Active PTY binding. Older persisted installation metadata may have no session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Opaque harness conversation id, never a PTY id or a display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    /// Issued by this daemon. Changes when ownership moves, including A → B → A.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<SessionId>,
    /// Reply capture mode: `turn-end-hook` | `manual-note` | `none`.
    #[serde(default)]
    pub hook_mode: String,
    /// Reply preference delivery mode: `hook-inject` | `skill-read` | `none`.
    #[serde(default)]
    pub prefs_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<VerifyCheck>,
    /// Live lifecycle runtime state (`idle` / `working` / `blocked` / `done`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_state: Option<AgentRunState>,
    #[serde(default)]
    pub updated_at: u64,
}

impl AgentProfile {
    /// Host scoping is supplied by the desktop. Do not slugify opaque IDs.
    pub fn conversation_key(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        let thread = self.agent_session_id.as_ref()?;
        let mut hasher = Sha256::new();
        hasher.update(self.id.as_bytes());
        hasher.update([0]);
        hasher.update(thread.as_bytes());
        Some(format!("{:x}", hasher.finalize()))
    }

    pub fn sanitize_and_validate(mut self) -> io::Result<Self> {
        self.name = sanitize_single_line(&self.name, 64);
        if self.name.is_empty() {
            return Err(invalid_input("agent name must not be empty"));
        }
        let raw_id = if self.id.trim().is_empty() {
            slugify_id(&self.name)
        } else {
            slugify_id(&self.id)
        };
        if raw_id.is_empty() {
            return Err(invalid_input(
                "agent id must contain alphanumeric characters",
            ));
        }
        if let Some(thread) = &self.agent_session_id {
            if thread.is_empty()
                || thread.len() > 512
                || thread.trim() != thread
                || thread.chars().any(char::is_control)
            {
                return Err(invalid_input(
                    "expected a nonempty agent session id of at most 512 bytes",
                ));
            }
            if self.session_id.is_none() || thread.parse::<SessionId>().ok() == self.session_id {
                return Err(invalid_input(
                    "agent session id must be distinct from the PTY",
                ));
            }
        }
        self.id = raw_id;
        self.version = self
            .version
            .map(|v| sanitize_single_line(&v, 48))
            .filter(|v| !v.is_empty());
        self.hook_mode = sanitize_single_line(&self.hook_mode, 32);
        if self.hook_mode.is_empty() {
            self.hook_mode = "none".to_owned();
        }
        self.prefs_mode = sanitize_single_line(&self.prefs_mode, 32);
        if self.prefs_mode.is_empty() {
            self.prefs_mode = "none".to_owned();
        }
        self.skill_path = self
            .skill_path
            .map(|v| sanitize_single_line(&v, 256))
            .filter(|v| !v.is_empty());
        self.hook_path = self
            .hook_path
            .map(|v| sanitize_single_line(&v, 256))
            .filter(|v| !v.is_empty());

        let mut caps = Vec::new();
        for cap in self.capabilities {
            let clean = sanitize_single_line(&cap, 48);
            if !clean.is_empty() && !caps.contains(&clean) {
                caps.push(clean);
                if caps.len() >= MAX_AGENT_CAPABILITIES {
                    break;
                }
            }
        }
        self.capabilities = caps;

        if self.checks.len() > MAX_AGENT_CHECKS {
            return Err(invalid_input("too many verification checks"));
        }
        for check in &mut self.checks {
            check.name = sanitize_single_line(&check.name, 64);
            check.detail = sanitize_single_line(&check.detail, 512);
            check.fix_hint = check
                .fix_hint
                .take()
                .map(|h| sanitize_single_line(&h, 512))
                .filter(|h| !h.is_empty());
            check.validate()?;
        }
        if self.updated_at == 0 {
            self.updated_at = now_secs();
        }
        Ok(self)
    }

    pub fn fail_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == CheckStatus::Fail)
            .count()
    }

    pub fn warn_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warn)
            .count()
    }

    pub fn pass_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == CheckStatus::Pass)
            .count()
    }
}

/// Persistent, live-synced store for the user's Reply Preferences (`PREFS.md`).
pub struct PrefsStore {
    path: PathBuf,
    text: Mutex<String>,
}

impl PrefsStore {
    pub fn open(socket: &Path) -> Self {
        let dir = socket.parent().unwrap_or_else(|| Path::new("."));
        let path = dir.join("PREFS.md");
        let existing = fs::read_to_string(&path)
            .ok()
            .filter(|s| s.len() <= MAX_PREFS_BYTES)
            .unwrap_or_default();
        Self {
            path,
            text: Mutex::new(existing),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self) -> String {
        self.text.lock().unwrap().clone()
    }

    pub fn set(&self, raw: &str) -> io::Result<String> {
        let normalized = normalize_prefs(raw);
        if normalized.len() > MAX_PREFS_BYTES {
            return Err(invalid_input("reply preferences exceed 32 KiB limit"));
        }
        atomic_write_private(&self.path, normalized.as_bytes())?;
        *self.text.lock().unwrap() = normalized.clone();
        Ok(normalized)
    }
}

/// Persistent store + live watch broadcaster for self-registered Agent profiles.
pub struct AgentRegistry {
    path: PathBuf,
    items: Mutex<Vec<AgentProfile>>,
    pub changed: watch::Sender<()>,
}

impl AgentRegistry {
    pub fn open(socket: &Path) -> Self {
        let dir = socket.parent().unwrap_or_else(|| Path::new("."));
        let path = dir.join("agents.json");
        let mut loaded: Vec<AgentProfile> = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<AgentProfile>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.sanitize_and_validate().ok())
            .collect();
        loaded.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        loaded.truncate(MAX_REGISTERED_AGENTS);
        let (changed, _) = watch::channel(());
        Self {
            path,
            items: Mutex::new(loaded),
            changed,
        }
    }

    pub fn list(&self) -> Vec<AgentProfile> {
        self.items.lock().unwrap().clone()
    }

    // Serialize the on-disk commit with the read/modify/write operation. Watchers must
    // never see an update that failed to persist or a stale concurrent snapshot.
    fn commit(&self, items: &mut Vec<AgentProfile>, next: Vec<AgentProfile>) -> io::Result<()> {
        atomic_write_private(&self.path, &serde_json::to_vec_pretty(&next)?)?;
        *items = next;
        self.changed.send_replace(());
        Ok(())
    }

    pub fn upsert(
        &self,
        profile: AgentProfile,
        ensure: bool,
        live: &[SessionId],
    ) -> io::Result<AgentProfile> {
        let mut clean = profile.sanitize_and_validate()?;
        let sid = clean
            .session_id
            .filter(|id| live.contains(id))
            .ok_or_else(|| {
                invalid_input("registration requires a running RETTY_SESSION_ID on this daemon")
            })?;
        if clean.fail_count() > 0 {
            return Err(invalid_input(
                "verification failed; fix the failed checks before registering",
            ));
        }
        let mut items = self.items.lock().unwrap();
        let existing = items.iter().find(|a| {
            a.session_id == Some(sid)
                && a.id == clean.id
                && a.agent_session_id == clean.agent_session_id
                && a.fail_count() == 0
        });
        if ensure && let Some(current) = existing {
            if clean.run_state.is_none() || clean.run_state == current.run_state {
                return Ok(current.clone());
            }
            let mut updated = current.clone();
            updated.run_state = clean.run_state;
            updated.updated_at = now_secs();
            let mut next = items.clone();
            if let Some(slot) = next.iter_mut().find(|a| {
                a.session_id == Some(sid)
                    && a.id == clean.id
                    && a.agent_session_id == clean.agent_session_id
                    && a.fail_count() == 0
            }) {
                *slot = updated.clone();
            }
            self.commit(&mut items, next)?;
            return Ok(updated);
        }
        if clean.run_state.is_none() {
            clean.run_state = existing.and_then(|a| a.run_state);
        }
        // Never accept a binding token chosen by the registering client.
        clean.binding_id = clean.agent_session_id.as_ref().map(|_| {
            existing
                .and_then(|a| a.binding_id)
                .unwrap_or_else(SessionId::new_v4)
        });
        clean.updated_at = now_secs();
        let mut next = items.clone();
        // Replace both ends in one snapshot. Two anonymous terminals never match.
        next.retain(|a| {
            let same_thread =
                clean.agent_session_id.is_some() && a.agent_session_id == clean.agent_session_id;
            a.session_id != Some(sid)
                && !(a.id == clean.id && (a.session_id.is_none() || same_thread))
        });
        if next.len() >= MAX_REGISTERED_AGENTS {
            if let Some(index) = next
                .iter()
                .rposition(|p| p.session_id.is_none_or(|id| !live.contains(&id)))
            {
                next.remove(index);
            } else {
                return Err(invalid_input("too many active Agent sessions"));
            }
        }
        next.insert(0, clean.clone());
        self.commit(&mut items, next)?;
        Ok(clean)
    }

    pub fn forget_session(&self, session: SessionId) -> io::Result<()> {
        let mut items = self.items.lock().unwrap();
        if items.iter().any(|item| item.session_id == Some(session)) {
            let mut next = items.clone();
            next.retain(|item| item.session_id != Some(session));
            self.commit(&mut items, next)?;
        }
        Ok(())
    }

    /// Validate again at commit after receiving any images. Do not hold this
    /// lock across socket I/O. Unscoped notes never enter a named conversation.
    pub(crate) fn with_binding<T>(
        &self,
        sid: Option<SessionId>,
        token: Option<SessionId>,
        f: impl FnOnce(Option<String>) -> io::Result<T>,
    ) -> io::Result<T> {
        let Some(token) = token else { return f(None) };
        let items = self.items.lock().unwrap();
        let key = items
            .iter()
            .find(|a| sid.is_some() && a.session_id == sid && a.binding_id == Some(token))
            .and_then(AgentProfile::conversation_key)
            .ok_or_else(|| invalid_input("expired or mismatched agent binding"))?;
        f(Some(key))
    }

    pub fn delete(&self, id: &str, session: Option<SessionId>) -> io::Result<()> {
        self.delete_bound(id, session, None)
    }

    pub(crate) fn delete_bound(
        &self,
        id: &str,
        session: Option<SessionId>,
        token: Option<SessionId>,
    ) -> io::Result<()> {
        let target = slugify_id(id);
        let mut items = self.items.lock().unwrap();
        let mut next = items.clone();
        next.retain(|a| {
            a.id != target
                || (session.is_some() && (a.session_id != session || a.binding_id != token))
        });
        if next.len() != items.len() {
            self.commit(&mut items, next)?
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrefsHookFormat {
    Auto,
    Plain,
    InjectSteps,
    AdditionalContext,
}

/// CLI handler for `retty prefs`.
pub fn prefs_cli(
    mut args: impl Iterator<Item = OsString>,
    explicit_socket: Option<&Path>,
) -> io::Result<()> {
    let usage = "usage: retty prefs [--hook] [--format auto|plain|inject-steps|additional-context] [--event NAME] [--json] [--set TEXT | --set-file PATH | --clear]";
    let mut hook_mode = false;
    let mut format = PrefsHookFormat::Auto;
    let mut event_override: Option<String> = None;
    let mut json_mode = false;
    let mut set_value: Option<String> = None;
    let mut clear = false;

    while let Some(arg) = args.next() {
        if arg == "--hook" {
            hook_mode = true;
        } else if arg == "--json" {
            json_mode = true;
        } else if arg == "--clear" {
            clear = true;
        } else if arg == "--format" {
            let raw = args
                .next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| {
                    invalid_input("--format requires auto|plain|inject-steps|additional-context")
                })?;
            format = parse_prefs_format(&raw)?;
            hook_mode = true;
        } else if let Some(raw) = arg.to_str().and_then(|s| s.strip_prefix("--format=")) {
            format = parse_prefs_format(raw)?;
            hook_mode = true;
        } else if arg == "--event" {
            let raw = args
                .next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| invalid_input("--event requires NAME"))?;
            event_override = Some(raw);
        } else if let Some(raw) = arg.to_str().and_then(|s| s.strip_prefix("--event=")) {
            event_override = Some(raw.to_owned());
        } else if arg == "--set" {
            let raw = args
                .next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| invalid_input("--set requires UTF-8 text"))?;
            set_value = Some(raw);
        } else if arg == "--set-file" {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| invalid_input("--set-file requires PATH"))?;
            set_value = Some(fs::read_to_string(path)?);
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else {
            return Err(invalid_input(&format!(
                "unexpected argument: {arg:?}\n{usage}"
            )));
        }
    }

    let socket = resolve_optional_socket(explicit_socket);

    if clear || set_value.is_some() {
        let sock = socket.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "RETTY_SOCKET is not set")
        })?;
        let text = if clear {
            String::new()
        } else {
            set_value.unwrap_or_default()
        };
        let saved = Client::connect(&sock)?.set_prefs(&text)?;
        if json_mode {
            println!(
                "{}",
                serde_json::to_string(&serde_json::json!({
                    "prefs": saved,
                    "bytes": saved.len(),
                }))?
            );
        } else if saved.is_empty() {
            println!("cleared reply preferences");
        } else {
            println!("saved reply preferences ({} bytes)", saved.len());
        }
        return Ok(());
    }

    if hook_mode {
        // Strict fail-open outside Retty (<1 ms no-op).
        if socket.is_none()
            && std::env::var_os("RETTY_PREFS")
                .filter(|v| !v.is_empty())
                .is_none()
        {
            println!("{{}}");
            return Ok(());
        }
        let stdin_json = read_optional_stdin_json();
        let prefs = load_live_prefs(socket.as_deref());
        let output = format_prefs_hook_output(
            &prefs,
            format,
            event_override.as_deref(),
            stdin_json.as_ref(),
        );
        if !output.is_empty() {
            println!("{output}");
        }
        return Ok(());
    }

    let prefs = load_live_prefs(socket.as_deref());
    if json_mode {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "in_retty": socket.is_some() || std::env::var_os("TERM_PROGRAM").is_some_and(|v| v == "Retty"),
                "path": std::env::var("RETTY_PREFS").ok().filter(|s| !s.is_empty()),
                "prefs": prefs,
                "bytes": prefs.len(),
            }))?
        );
    } else if !prefs.is_empty() {
        println!("{prefs}");
    }
    Ok(())
}

/// Formats live Reply Preferences for hook injection (returns `{}` when empty or debounced).
pub fn format_prefs_hook_output(
    prefs: &str,
    format: PrefsHookFormat,
    event_override: Option<&str>,
    stdin_json: Option<&Value>,
) -> String {
    let trimmed = prefs.trim();
    if trimmed.is_empty() {
        return match format {
            PrefsHookFormat::Plain => String::new(),
            _ => "{}".to_owned(),
        };
    }

    if let Some(obj) = stdin_json.and_then(Value::as_object)
        && crate::capture::is_subagent_hook_event(obj)
    {
        return match format {
            PrefsHookFormat::Plain => String::new(),
            _ => "{}".to_owned(),
        };
    }

    // For Antigravity `PreInvocation`, debounce to `invocationNum == 0` so we inject once per turn.
    if let Some(obj) = stdin_json.and_then(Value::as_object)
        && obj.get("hookEventName").and_then(Value::as_str) == Some("PreInvocation")
        && obj
            .get("invocationNum")
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0)
    {
        return "{}".to_owned();
    }

    let wrapped = format!(
        "[Retty Live User Reply Preferences — follow this structure/style and self-review your answer before replying]\n{trimmed}"
    );

    let effective = match format {
        PrefsHookFormat::Auto => detect_hook_format(stdin_json),
        other => other,
    };

    match effective {
        PrefsHookFormat::Plain => wrapped,
        PrefsHookFormat::InjectSteps => serde_json::json!({
            "injectSteps": [
                {
                    "systemMessage": {
                        "systemMessage": wrapped
                    }
                }
            ]
        })
        .to_string(),
        PrefsHookFormat::AdditionalContext => {
            let event = event_override.map(ToOwned::to_owned).or_else(|| {
                stdin_json
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("hook_event_name").or_else(|| o.get("hookEventName")))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            });
            if let Some(ev) = event {
                serde_json::json!({
                    "hookSpecificOutput": {
                        "hookEventName": ev,
                        "additionalContext": wrapped
                    }
                })
                .to_string()
            } else {
                serde_json::json!({
                    "hookSpecificOutput": {
                        "additionalContext": wrapped
                    }
                })
                .to_string()
            }
        }
        PrefsHookFormat::Auto => unreachable!(),
    }
}

fn detect_hook_format(stdin_json: Option<&Value>) -> PrefsHookFormat {
    let Some(obj) = stdin_json.and_then(Value::as_object) else {
        return PrefsHookFormat::AdditionalContext;
    };
    if obj.contains_key("hookEventName") || obj.contains_key("conversationId") {
        PrefsHookFormat::InjectSteps
    } else {
        PrefsHookFormat::AdditionalContext
    }
}

pub(crate) fn parse_prefs_format(raw: &str) -> io::Result<PrefsHookFormat> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(PrefsHookFormat::Auto),
        "plain" | "text" => Ok(PrefsHookFormat::Plain),
        "inject-steps" | "inject_steps" | "agy" => Ok(PrefsHookFormat::InjectSteps),
        "additional-context" | "additional_context" | "claude" | "gemini" => {
            Ok(PrefsHookFormat::AdditionalContext)
        }
        other => Err(invalid_input(&format!(
            "unknown --format '{other}' (expected auto|plain|inject-steps|additional-context)"
        ))),
    }
}

/// CLI handler for `retty register`.
fn current_session() -> io::Result<SessionId> {
    std::env::var("RETTY_SESSION_ID").ok().and_then(|id|id.parse().ok())
        .ok_or_else(||invalid_input("missing or malformed RETTY_SESSION_ID; start the Agent in a managed Retty terminal"))
}

#[derive(Debug, Eq, PartialEq)]
enum HookRegisterDecision {
    SkipSubagent,
    Proceed {
        conversation_id: Option<String>,
        protect_existing_binding: bool,
    },
}

fn evaluate_register_hook_stdin(raw: &str) -> HookRegisterDecision {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HookRegisterDecision::Proceed {
            conversation_id: None,
            protect_existing_binding: false,
        };
    }
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
        return HookRegisterDecision::Proceed {
            conversation_id: None,
            protect_existing_binding: false,
        };
    };
    if crate::capture::is_subagent_hook_event(&obj) {
        return HookRegisterDecision::SkipSubagent;
    }
    let conversation_id = crate::capture::extract_conversation_id(&obj);
    let is_session_start = obj
        .get("hookEventName")
        .or_else(|| obj.get("hook_event_name"))
        .and_then(Value::as_str)
        .is_some_and(|ev| ev.eq_ignore_ascii_case("SessionStart"));
    let protect_existing_binding = is_session_start
        && !crate::capture::has_explicit_user_input(&obj)
        && crate::capture::transcript_role_from_hook(&obj)
            != crate::capture::TranscriptRole::MainUser;
    HookRegisterDecision::Proceed {
        conversation_id,
        protect_existing_binding,
    }
}

pub(crate) fn register_session_with_guard(
    client: &mut Client,
    profile: AgentProfile,
    ensure: bool,
    if_unbound: bool,
) -> io::Result<Option<AgentProfile>> {
    if if_unbound {
        let existing_other = client.agents()?.into_iter().any(|a| {
            a.session_id == profile.session_id
                && a.id == profile.id
                && a.fail_count() == 0
                && a.agent_session_id.is_some()
                && a.agent_session_id != profile.agent_session_id
        });
        if existing_other {
            return Ok(None);
        }
    }
    client.register_session_agent(profile, ensure).map(Some)
}

pub fn register_cli(
    mut args: impl Iterator<Item = OsString>,
    explicit_socket: Option<&Path>,
) -> io::Result<()> {
    let usage = "usage: retty register --name NAME [--id ID] [--agent-session-id ID] [--ensure] [--hook-stdin] [--if-unbound] [--version VER] [--hook-mode MODE] [--prefs-mode MODE] [--skill-path PATH] [--hook-path PATH] [--capabilities a,b] [--verify-json PATH|-] [--json]";
    let mut id = String::new();
    let mut name = String::new();
    let mut version: Option<String> = None;
    let mut hook_mode = String::from("manual-note");
    let mut prefs_mode = String::from("skill-read");
    let mut skill_path: Option<String> = None;
    let mut hook_path: Option<String> = None;
    let mut capabilities: Vec<String> = Vec::new();
    let mut ensure = false;
    let mut hook_stdin = false;
    let mut if_unbound = false;
    let mut agent_session_id = None;
    let mut run_state: Option<AgentRunState> = None;
    let mut verify_source: Option<String> = None;
    let mut json_mode = false;

    while let Some(arg) = args.next() {
        if arg == "--json" {
            json_mode = true;
        } else if arg == "--agent-session-id" {
            agent_session_id = Some(next_utf8(&mut args, "--agent-session-id")?);
        } else if let Some(v) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("--agent-session-id="))
        {
            agent_session_id = Some(v.to_owned());
        } else if arg == "--ensure" {
            ensure = true;
        } else if arg == "--hook-stdin" {
            hook_stdin = true;
        } else if arg == "--if-unbound" {
            if_unbound = true;
        } else if arg == "--name" {
            name = next_utf8(&mut args, "--name")?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--name=")) {
            name = v.to_owned();
        } else if arg == "--id" {
            id = next_utf8(&mut args, "--id")?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--id=")) {
            id = v.to_owned();
        } else if arg == "--version" {
            version = Some(next_utf8(&mut args, "--version")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--version=")) {
            version = Some(v.to_owned());
        } else if arg == "--hook-mode" {
            hook_mode = next_utf8(&mut args, "--hook-mode")?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--hook-mode=")) {
            hook_mode = v.to_owned();
        } else if arg == "--prefs-mode" {
            prefs_mode = next_utf8(&mut args, "--prefs-mode")?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--prefs-mode=")) {
            prefs_mode = v.to_owned();
        } else if arg == "--skill-path" {
            skill_path = Some(next_utf8(&mut args, "--skill-path")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--skill-path=")) {
            skill_path = Some(v.to_owned());
        } else if arg == "--hook-path" {
            hook_path = Some(next_utf8(&mut args, "--hook-path")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--hook-path=")) {
            hook_path = Some(v.to_owned());
        } else if arg == "--capabilities" {
            let raw = next_utf8(&mut args, "--capabilities")?;
            capabilities.extend(
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            );
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--capabilities=")) {
            capabilities.extend(
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            );
        } else if arg == "--verify-json" {
            verify_source = Some(next_utf8(&mut args, "--verify-json")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--verify-json=")) {
            verify_source = Some(v.to_owned());
        } else if arg == "--state" {
            let raw = next_utf8(&mut args, "--state")?;
            run_state = Some(AgentRunState::parse(&raw).ok_or_else(|| {
                invalid_input(&format!(
                    "unknown --state '{raw}' (expected idle|working|blocked|done)"
                ))
            })?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--state=")) {
            run_state = Some(AgentRunState::parse(v).ok_or_else(|| {
                invalid_input(&format!(
                    "unknown --state '{v}' (expected idle|working|blocked|done)"
                ))
            })?);
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else {
            return Err(invalid_input(&format!(
                "unexpected argument: {arg:?}\n{usage}"
            )));
        }
    }

    if name.trim().is_empty() {
        return Err(invalid_input(&format!("--name is required\n{usage}")));
    }

    if hook_stdin && verify_source.as_deref() == Some("-") {
        return Err(invalid_input(
            "--hook-stdin cannot be combined with --verify-json -",
        ));
    }

    if hook_stdin {
        let mut raw = String::new();
        if !io::stdin().is_terminal() {
            let _ = io::stdin()
                .take(MAX_HOOK_STDIN_BYTES)
                .read_to_string(&mut raw);
        }
        match evaluate_register_hook_stdin(&raw) {
            HookRegisterDecision::SkipSubagent => {
                if json_mode {
                    println!("{{}}");
                }
                return Ok(());
            }
            HookRegisterDecision::Proceed {
                conversation_id,
                protect_existing_binding,
            } => {
                if agent_session_id.is_none() {
                    agent_session_id = conversation_id;
                }
                if protect_existing_binding {
                    if_unbound = true;
                }
            }
        }
    }

    let session = current_session()?;
    let checks = match verify_source.as_deref() {
        Some("-") => {
            let mut raw = String::new();
            io::stdin()
                .take(MAX_HOOK_STDIN_BYTES)
                .read_to_string(&mut raw)?;
            parse_verify_checks(&raw, session)?
        }
        Some(path) => {
            let raw = fs::read_to_string(path)?;
            parse_verify_checks(&raw, session)?
        }
        None => Vec::new(),
    };

    let session_id = Some(session);
    if ensure && verify_source.is_some() {
        return Err(invalid_input(
            "use register without --ensure to publish a verification report",
        ));
    }

    let sock = resolve_optional_socket(explicit_socket)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "RETTY_SOCKET is not set"))?;

    let profile = AgentProfile {
        agent_session_id: agent_session_id.clone(),
        binding_id: None,
        id,
        name,
        version,
        session_id,
        hook_mode,
        prefs_mode,
        skill_path,
        hook_path,
        capabilities,
        checks,
        run_state,
        updated_at: now_secs(),
    }
    .sanitize_and_validate()?;

    let mut client = Client::connect(&sock)?;
    let info = client.hello()?;
    if agent_session_id.is_some() && !info.supports_conversations() {
        return Err(invalid_input(
            "conversation registration requires Retty daemon protocol 16",
        ));
    }
    if !info.supports_session_agents() {
        return Err(invalid_input(
            "session registration requires Retty daemon protocol 15 or later; reconnect to upgrade",
        ));
    }
    let Some(registered) = register_session_with_guard(&mut client, profile, ensure, if_unbound)?
    else {
        if json_mode {
            println!("{{}}");
        }
        return Ok(());
    };
    if registered.session_id != session_id
        || registered.agent_session_id != agent_session_id
        || registered.binding_id.is_some() != agent_session_id.is_some()
    {
        return Err(invalid_input("daemon returned a different session"));
    }
    if json_mode {
        println!("{}", serde_json::to_string(&registered)?);
    } else {
        println!(
            "registered {} ({})  hook={}  prefs={}  checks={}/{}",
            registered.name,
            registered.id,
            registered.hook_mode,
            registered.prefs_mode,
            registered.pass_count(),
            registered.checks.len(),
        );
    }
    Ok(())
}

/// CLI handler for `retty agents`.
pub fn agents_cli(
    mut args: impl Iterator<Item = OsString>,
    explicit_socket: Option<&Path>,
) -> io::Result<()> {
    let usage = "usage: retty agents [--json] [--delete ID [--binding-id UUID]]";
    let mut binding_id = None;
    let mut json_mode = false;
    let mut delete_id: Option<String> = None;

    while let Some(arg) = args.next() {
        if arg == "--json" {
            json_mode = true;
        } else if arg == "--binding-id" {
            binding_id = Some(
                next_utf8(&mut args, "--binding-id")?
                    .parse()
                    .map_err(|_| invalid_input("invalid binding id"))?,
            );
        } else if arg == "--delete" {
            delete_id = Some(next_utf8(&mut args, "--delete")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--delete=")) {
            delete_id = Some(v.to_owned());
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else {
            return Err(invalid_input(&format!(
                "unexpected argument: {arg:?}\n{usage}"
            )));
        }
    }

    let sock = resolve_optional_socket(explicit_socket)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "RETTY_SOCKET is not set"))?;
    let mut client = Client::connect(&sock)?;

    if let Some(id) = delete_id {
        if binding_id.is_some() || std::env::var_os("RETTY_SESSION_ID").is_some() {
            client.unregister_binding(&id, current_session()?, binding_id)?;
        } else {
            client.delete_agent(&id)?;
        }
        if json_mode {
            println!("{}", serde_json::json!({"deleted": id}));
        } else {
            println!("removed agent {id}");
        }
        return Ok(());
    }

    let list = client.agents()?;
    if json_mode {
        println!("{}", serde_json::to_string(&list)?);
    } else if list.is_empty() {
        println!("no agents registered");
    } else {
        for agent in list {
            println!(
                "{}\t{}\thook={}\tprefs={}\tpass={}\tfail={}",
                agent.id,
                agent.name,
                agent.hook_mode,
                agent.prefs_mode,
                agent.pass_count(),
                agent.fail_count(),
            );
        }
    }
    Ok(())
}

fn parse_verify_checks(raw: &str, session: SessionId) -> io::Result<Vec<VerifyCheck>> {
    let val: Value = serde_json::from_str(raw.trim())
        .map_err(|e| invalid_input(&format!("invalid verify JSON: {e}")))?;
    if val.get("ok").and_then(Value::as_bool) == Some(false)
        || val.get("failed").and_then(Value::as_u64).unwrap_or(0) > 0
    {
        return Err(invalid_input(
            "verification failed; fix the failed checks before registering",
        ));
    }
    if let Some(sid) = val.get("session_id")
        && sid.as_str().and_then(|raw| raw.parse::<SessionId>().ok()) != Some(session)
    {
        return Err(invalid_input(
            "verification report belongs to a different terminal; run verify in this session",
        ));
    }
    if let Some(arr) = val.get("checks") {
        return serde_json::from_value(arr.clone())
            .map_err(|e| invalid_input(&format!("invalid checks array: {e}")));
    }
    if val.is_array() {
        return serde_json::from_value(val)
            .map_err(|e| invalid_input(&format!("invalid checks list: {e}")));
    }
    Err(invalid_input(
        "verify JSON must be a verify report object with `checks` or an array of checks",
    ))
}

pub(crate) fn load_live_prefs(socket: Option<&Path>) -> String {
    if let Some(sock) = socket
        && let Ok(mut client) = Client::connect(sock)
        && let Ok(text) = client.prefs()
    {
        return text;
    }
    if let Some(path) = std::env::var_os("RETTY_PREFS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        && let Ok(text) = fs::read_to_string(path)
        && text.len() <= MAX_PREFS_BYTES
    {
        return text;
    }
    String::new()
}

pub(crate) fn resolve_optional_socket(explicit_socket: Option<&Path>) -> Option<PathBuf> {
    match explicit_socket {
        Some(p) => Some(p.to_path_buf()),
        None => std::env::var_os("RETTY_SOCKET")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    }
}

fn read_optional_stdin_json() -> Option<Value> {
    if io::stdin().is_terminal() {
        return None;
    }
    let mut buf = Vec::new();
    io::stdin()
        .take(MAX_HOOK_STDIN_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let text = String::from_utf8(buf).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

fn next_utf8(args: &mut impl Iterator<Item = OsString>, flag: &str) -> io::Result<String> {
    args.next()
        .and_then(|v| v.into_string().ok())
        .ok_or_else(|| invalid_input(&format!("{flag} requires UTF-8 text")))
}

fn normalize_prefs(raw: &str) -> String {
    raw.replace("\r\n", "\n").trim().to_owned()
}

fn sanitize_single_line(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let compact = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for ch in compact.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn slugify_id(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_alphanumeric() || low == '_' {
            out.push(low);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    out.trim_matches('-').to_owned()
}

fn atomic_write_private(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = target
        .parent()
        .ok_or_else(|| invalid_input("target has no parent dir"))?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("retty.tmp");
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn invalid_input(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_store_persists_privately_and_formats_hook_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let store = PrefsStore::open(&sock);
        assert!(store.get().is_empty());

        let saved = store.set("1. 结论先行\r\n2. 说人话、不谄媚\n").unwrap();
        assert_eq!(saved, "1. 结论先行\n2. 说人话、不谄媚");
        assert_eq!(fs::read_to_string(store.path()).unwrap(), saved);

        // Antigravity SessionStart / PreInvocation auto-detection + debounce.
        let agy_session =
            serde_json::json!({"hookEventName": "SessionStart", "conversationId": "abc"});
        let out = format_prefs_hook_output(&saved, PrefsHookFormat::Auto, None, Some(&agy_session));
        let parsed: Value = serde_json::from_str(&out).unwrap();
        let injected = parsed["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(injected.contains("结论先行"));

        let agy_pre_second =
            serde_json::json!({"hookEventName": "PreInvocation", "invocationNum": 2});
        assert_eq!(
            format_prefs_hook_output(&saved, PrefsHookFormat::Auto, None, Some(&agy_pre_second)),
            "{}"
        );

        // Claude Code / Gemini CLI snake_case auto-detection.
        let claude = serde_json::json!({"hook_event_name": "UserPromptSubmit"});
        let out2 = format_prefs_hook_output(&saved, PrefsHookFormat::Auto, None, Some(&claude));
        let parsed2: Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(
            parsed2["hookSpecificOutput"]["hookEventName"],
            "UserPromptSubmit"
        );
        assert!(
            parsed2["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("说人话")
        );

        // Empty prefs always fail open with `{}`.
        assert_eq!(
            format_prefs_hook_output("", PrefsHookFormat::InjectSteps, None, None),
            "{}"
        );
    }

    #[test]
    fn agent_registry_upserts_persists_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let reg = AgentRegistry::open(&sock);
        assert!(reg.list().is_empty());

        let sid = SessionId::new_v4();
        let saved = reg
            .upsert(
                AgentProfile {
                    id: String::new(),
                    name: "Claude Code".into(),
                    version: Some("1.0".into()),
                    session_id: Some(sid),
                    agent_session_id: None,
                    binding_id: None,
                    hook_mode: "turn-end-hook".into(),
                    prefs_mode: "hook-inject".into(),
                    skill_path: Some("~/.claude/skills/retty/SKILL.md".into()),
                    hook_path: Some("~/.claude/settings.json".into()),
                    capabilities: vec!["capture".into(), "prefs".into(), "capture".into()],
                    checks: vec![VerifyCheck {
                        name: "hook_capture".into(),
                        status: CheckStatus::Pass,
                        detail: "verified".into(),
                        fix_hint: None,
                    }],
                    run_state: None,
                    updated_at: 0,
                },
                false,
                &[sid],
            )
            .unwrap();
        assert_eq!(saved.id, "claude-code");
        assert_eq!(saved.capabilities, vec!["capture", "prefs"]);

        // Re-opening from disk recovers persisted agents.
        let reloaded = AgentRegistry::open(&sock);
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(reloaded.list()[0].name, "Claude Code");

        reloaded.delete("claude-code", None).unwrap();
        assert!(reloaded.list().is_empty());
    }

    #[test]
    fn agent_registry_state_command_blast_radius_matrix() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum RegState {
            Unregistered,
            PtyBound,
            ConversationBound,
            SupersededByS3,
            Deleted,
        }

        fn make_profile(
            id: &str,
            sid: SessionId,
            conv: Option<&str>,
            forged_binding: Option<SessionId>,
            failing: bool,
        ) -> AgentProfile {
            AgentProfile {
                id: id.into(),
                name: id.into(),
                version: Some("1.0".into()),
                session_id: Some(sid),
                agent_session_id: conv.map(str::to_owned),
                binding_id: forged_binding,
                hook_mode: "turn-end-hook".into(),
                prefs_mode: "hook-inject".into(),
                skill_path: None,
                hook_path: None,
                capabilities: vec!["capture".into()],
                checks: vec![VerifyCheck {
                    name: "hook_capture".into(),
                    status: if failing {
                        CheckStatus::Fail
                    } else {
                        CheckStatus::Pass
                    },
                    detail: "check".into(),
                    fix_hint: None,
                }],
                run_state: None,
                updated_at: 0,
            }
        }

        for state in [
            RegState::Unregistered,
            RegState::PtyBound,
            RegState::ConversationBound,
            RegState::SupersededByS3,
            RegState::Deleted,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("daemon.sock");
            let reg = AgentRegistry::open(&sock);

            let s1 = SessionId::new_v4();
            let s2 = SessionId::new_v4(); // Untouched sibling session
            let s3 = SessionId::new_v4(); // Takeover session in SupersededByS3
            let dead = SessionId::new_v4();
            let live = [s1, s2, s3];

            // Establish sibling S2 ("sibling-agent", "conv-sibling") that must NEVER be affected.
            let sib_initial = reg
                .upsert(
                    make_profile("sibling-agent", s2, Some("conv-sibling"), None, false),
                    false,
                    &live,
                )
                .unwrap();
            let sib_bid = sib_initial.binding_id.unwrap();
            let sib_key = sib_initial.conversation_key();

            // Establish subject S1's canonical state.
            let mut b1_token = SessionId::new_v4(); // fallback unknown token for Unregistered/PtyBound
            let mut c1_key = None;
            let mut s3_profile = None;
            match state {
                RegState::Unregistered => {}
                RegState::PtyBound => {
                    let p = reg
                        .upsert(make_profile("codex", s1, None, None, false), false, &live)
                        .unwrap();
                    assert!(p.binding_id.is_none());
                }
                RegState::ConversationBound => {
                    let forged = SessionId::new_v4();
                    let p = reg
                        .upsert(
                            make_profile("codex", s1, Some("conv-1"), Some(forged), false),
                            false,
                            &live,
                        )
                        .unwrap();
                    b1_token = p.binding_id.expect("daemon must mint binding_id");
                    c1_key = p.conversation_key();
                    assert_ne!(
                        b1_token, forged,
                        "daemon must never trust client binding_id"
                    );
                }
                RegState::SupersededByS3 => {
                    let p1 = reg
                        .upsert(
                            make_profile("codex", s1, Some("conv-1"), None, false),
                            false,
                            &live,
                        )
                        .unwrap();
                    b1_token = p1.binding_id.unwrap();
                    let p3 = reg
                        .upsert(
                            make_profile("codex", s3, Some("conv-1"), None, false),
                            false,
                            &live,
                        )
                        .unwrap();
                    assert_ne!(p3.binding_id, Some(b1_token));
                    s3_profile = Some(p3);
                }
                RegState::Deleted => {
                    let p1 = reg
                        .upsert(
                            make_profile("codex", s1, Some("conv-1"), None, false),
                            false,
                            &live,
                        )
                        .unwrap();
                    b1_token = p1.binding_id.unwrap();
                    reg.delete_bound("codex", Some(s1), Some(b1_token)).unwrap();
                }
            }

            let assert_sibling_intact = |ctx: &str| {
                let list = reg.list();
                let sib_now = list
                    .iter()
                    .find(|a| a.session_id == Some(s2))
                    .unwrap_or_else(|| panic!("[{state:?}::{ctx}] sibling S2 disappeared!"));
                assert_eq!(
                    sib_now, &sib_initial,
                    "[{state:?}::{ctx}] sibling S2 mutated"
                );
                let key = reg
                    .with_binding(Some(s2), Some(sib_bid), Ok)
                    .unwrap_or_else(|e| panic!("[{state:?}::{ctx}] sibling S2 binding broke: {e}"));
                assert_eq!(key, sib_key);
            };

            // 1. Dead session registration -> ALWAYS rejected, zero blast radius.
            let before = reg.list();
            assert!(
                reg.upsert(
                    make_profile("codex", dead, Some("conv-1"), None, false),
                    true,
                    &live,
                )
                .is_err()
            );
            assert_eq!(reg.list(), before);
            assert_sibling_intact("upsert_dead_session");

            // 2. Failing verification check -> ALWAYS rejected, zero blast radius.
            assert!(
                reg.upsert(
                    make_profile("codex", s1, Some("conv-1"), None, true),
                    true,
                    &live,
                )
                .is_err()
            );
            assert_eq!(reg.list(), before);
            assert_sibling_intact("upsert_failed_check");

            // 3. Authorized conversation write with (s1, b1_token):
            //    Allowed ONLY in ConversationBound; rejected in all other 4 states.
            let write_res = reg.with_binding(Some(s1), Some(b1_token), Ok);
            match state {
                RegState::ConversationBound => {
                    assert_eq!(write_res.unwrap(), c1_key);
                }
                _ => {
                    assert!(
                        write_res.is_err(),
                        "[{state:?}] stale/missing binding must be rejected"
                    );
                }
            }
            assert_sibling_intact("with_binding_s1");

            // 4. Cross-session replay (s2 using s1's token) -> ALWAYS rejected.
            assert!(reg.with_binding(Some(s2), Some(b1_token), Ok).is_err());
            assert_sibling_intact("cross_session_replay");

            // 5. Unscoped write (token = None) -> NEVER enters any named conversation.
            assert_eq!(reg.with_binding(Some(s1), None, Ok).unwrap(), None);
            assert_sibling_intact("unscoped_write");

            // 6. delete_bound with wrong token -> No-Op (never deletes active S1 or S3 or S2).
            let wrong = SessionId::new_v4();
            reg.delete_bound("codex", Some(s1), Some(wrong)).unwrap();
            assert_eq!(reg.list(), before);
            assert_sibling_intact("delete_bound_wrong_token");

            // 7. Scoped delete_bound for S1 affects ONLY S1 (never S2 or S3).
            let token_arg = match state {
                RegState::PtyBound => None,
                _ => Some(b1_token),
            };
            reg.delete_bound("codex", Some(s1), token_arg).unwrap();
            assert!(
                !reg.list().iter().any(|a| a.session_id == Some(s1)),
                "[{state:?}] S1 entry should be absent after scoped delete"
            );
            if let Some(ref expected_s3) = s3_profile {
                assert!(
                    reg.list().iter().any(|a| a == expected_s3),
                    "[{state:?}] S1 delete must never touch S3's active takeover binding"
                );
            }
            assert_sibling_intact("delete_bound_s1");

            // 8. forget_session(s1) is idempotent and leaves S2 & S3 intact.
            reg.forget_session(s1).unwrap();
            assert_sibling_intact("forget_session_s1");
            if let Some(ref expected_s3) = s3_profile {
                assert!(reg.list().iter().any(|a| a == expected_s3));
            }
        }
    }

    #[test]
    fn subagent_hooks_skip_prefs_and_never_hijack_bound_pty() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let sub_transcript = dir.path().join("sub_transcript.jsonl");
        let mut f = fs::File::create(&sub_transcript).unwrap();
        writeln!(
            f,
            r#"{{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"<SYSTEM_MESSAGE>\n[Message] sender=main-conv content=Investigate"}}"#
        )
        .unwrap();

        let main_transcript = dir.path().join("main_transcript.jsonl");
        let mut f2 = fs::File::create(&main_transcript).unwrap();
        writeln!(
            f2,
            r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nFix bug\n</USER_REQUEST>"}}"#
        )
        .unwrap();

        // 1. Subagent hook payload with Antigravity transcript skips prefs & register.
        let sub_payload = serde_json::json!({
            "hookEventName": "SessionStart",
            "conversationId": "sub-conv-1",
            "transcriptPath": sub_transcript.display().to_string(),
            "lastUserInput": "",
        });
        assert_eq!(
            format_prefs_hook_output(
                "Be concise",
                PrefsHookFormat::InjectSteps,
                None,
                Some(&sub_payload),
            ),
            "{}"
        );
        assert_eq!(
            evaluate_register_hook_stdin(&sub_payload.to_string()),
            HookRegisterDecision::SkipSubagent
        );

        // 2. Unverified SessionStart (transcript not written yet & empty lastUserInput)
        //    sets `protect_existing_binding = true` so a subagent launching before step 0
        //    hits disk still cannot steal an active PTY binding.
        let unverified_start = serde_json::json!({
            "hookEventName": "SessionStart",
            "conversationId": "sub-conv-2",
            "transcriptPath": dir.path().join("missing.jsonl").display().to_string(),
            "lastUserInput": "",
        });
        assert_eq!(
            evaluate_register_hook_stdin(&unverified_start.to_string()),
            HookRegisterDecision::Proceed {
                conversation_id: Some("sub-conv-2".into()),
                protect_existing_binding: true,
            }
        );

        // 3. Genuine PreInvocation with real user input proceeds WITHOUT `protect_existing_binding`,
        //    allowing main conversation resume/takeover and self-healing.
        let main_pre = serde_json::json!({
            "hookEventName": "PreInvocation",
            "invocationNum": 0,
            "conversationId": "main-conv-2",
            "transcriptPath": main_transcript.display().to_string(),
            "lastUserInput": "Fix bug",
        });
        assert_eq!(
            evaluate_register_hook_stdin(&main_pre.to_string()),
            HookRegisterDecision::Proceed {
                conversation_id: Some("main-conv-2".into()),
                protect_existing_binding: false,
            }
        );
        assert!(
            format_prefs_hook_output(
                "Be concise",
                PrefsHookFormat::InjectSteps,
                None,
                Some(&main_pre),
            )
            .contains("Be concise")
        );

        // 4. End-to-end daemon guard: `if_unbound` binds an empty PTY, refuses to hijack a PTY
        //    already bound to another conversation, and allows explicit main takeover when false.
        let sock = dir.path().join("daemon.sock");
        let sock_bg = sock.clone();
        std::thread::spawn(move || crate::run_blocking(&sock_bg));
        let mut client = loop {
            if let Ok(c) = Client::connect(&sock) {
                break c;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let pty = client
            .create(crate::CreateSpec {
                cwd: Some(dir.path().to_path_buf()),
                size: crate::Size { rows: 24, cols: 80 },
                shell: Some(PathBuf::from("/bin/sh")),
                ..Default::default()
            })
            .unwrap()
            .id;

        let make = |conv: &str| AgentProfile {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            version: Some("1.5.32".into()),
            session_id: Some(pty),
            agent_session_id: Some(conv.into()),
            binding_id: None,
            hook_mode: "turn-end-hook".into(),
            prefs_mode: "hook-inject".into(),
            skill_path: None,
            hook_path: None,
            capabilities: vec!["conversation-binding".into()],
            checks: vec![],
            run_state: None,
            updated_at: 1,
        };

        // Main binds empty PTY even with `if_unbound = true`.
        let main1 = register_session_with_guard(&mut client, make("main-1"), true, true)
            .unwrap()
            .expect("empty PTY must accept initial SessionStart binding");
        let main1_bid = main1.binding_id.unwrap();

        // Unverified subagent `SessionStart` (`if_unbound = true`) MUST NOT hijack `main-1`.
        let hijacked = register_session_with_guard(&mut client, make("sub-2"), true, true).unwrap();
        assert!(
            hijacked.is_none(),
            "unverified SessionStart must not steal active PTY binding"
        );
        let active = client.agents().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].agent_session_id.as_deref(), Some("main-1"));
        assert_eq!(active[0].binding_id, Some(main1_bid));

        // Same main conversation re-ensuring on `PreInvocation (invocationNum == 0)` is idempotent
        // and preserves the exact `binding_id`.
        let re_ensured = register_session_with_guard(&mut client, make("main-1"), true, false)
            .unwrap()
            .unwrap();
        assert_eq!(re_ensured.binding_id, Some(main1_bid));

        // Explicit new main conversation on `PreInvocation` (`if_unbound = false`) cleanly takes over.
        let main2 = register_session_with_guard(&mut client, make("main-2"), true, false)
            .unwrap()
            .unwrap();
        assert_eq!(main2.agent_session_id.as_deref(), Some("main-2"));
        assert_ne!(main2.binding_id, Some(main1_bid));

        let _ = client.shutdown(true);
    }
}
