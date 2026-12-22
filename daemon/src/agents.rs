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
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub const MAX_PREFS_BYTES: usize = 32 * 1024;
pub const MAX_REGISTERED_AGENTS: usize = 32;
pub const MAX_AGENT_CAPABILITIES: usize = 32;
pub const MAX_AGENT_CHECKS: usize = 24;
pub const MAX_RESUME_CMD_BYTES: usize = 512;

/// Validates an optional single-line shell command used to resume an Agent session after a reboot.
/// Rejects control characters (including `\r`, `\n`, `\0`, ESC) and commands exceeding 512 bytes.
pub fn validate_resume_cmd(raw: &str) -> io::Result<Option<String>> {
    if raw.chars().any(char::is_control) {
        return Err(invalid_input(
            "resume_cmd must be a single line without control characters",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_RESUME_CMD_BYTES {
        return Err(invalid_input("resume_cmd exceeds 512 bytes"));
    }
    Ok(Some(trimmed.to_owned()))
}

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
    /// Optional explicit single-line shell command to resume this Agent session after a reboot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_cmd: Option<String>,
    /// Last known working directory of the Agent process (captured at hook/register time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Sanitized non-sensitive runtime environment delta (PATH prepend + toolchain/project vars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_env: Option<crate::freeze::CapturedEnv>,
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
        self.resume_cmd = match self.resume_cmd.take() {
            Some(raw) => validate_resume_cmd(&raw)?,
            None => None,
        };
        self.cwd = self
            .cwd
            .take()
            .map(|v| sanitize_single_line(&v, 1024))
            .filter(|v| !v.is_empty());
        self.runtime_env = self
            .runtime_env
            .take()
            .and_then(crate::freeze::CapturedEnv::sanitize_and_validate);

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
struct PrefsState {
    text: String,
    blocked: bool,
}

pub struct PrefsStore {
    path: PathBuf,
    state: Mutex<PrefsState>,
}

impl PrefsStore {
    pub fn open(socket: &Path) -> Self {
        let dir = socket.parent().unwrap_or_else(|| Path::new("."));
        let path = dir.join("PREFS.md");
        let (text, blocked) = match fs::read(&path) {
            Ok(bytes) => {
                if bytes.len() > MAX_PREFS_BYTES {
                    (String::new(), true)
                } else if let Ok(s) = String::from_utf8(bytes) {
                    (s, false)
                } else {
                    (String::new(), true)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (String::new(), false),
            Err(_) => (String::new(), true),
        };
        Self {
            path,
            state: Mutex::new(PrefsState { text, blocked }),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_blocked(&self) -> bool {
        self.state.lock().unwrap().blocked
    }

    pub fn get(&self) -> String {
        self.state.lock().unwrap().text.clone()
    }

    pub fn set(&self, raw: &str) -> io::Result<String> {
        let normalized = normalize_prefs(raw);
        if normalized.len() > MAX_PREFS_BYTES {
            return Err(invalid_input("reply preferences exceed 32 KiB limit"));
        }
        // Hold the lock across disk commit and memory update so concurrent `set`
        // RPCs cannot race on temp files or invert disk vs. in-memory order.
        let mut state = self.state.lock().unwrap();
        if state.blocked {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PREFS.md on disk is unreadable or exceeds 32 KiB; refusing to overwrite",
            ));
        }
        atomic_write_private(&self.path, normalized.as_bytes())?;
        state.text = normalized.clone();
        Ok(normalized)
    }
}

/// Persistent store + live watch broadcaster for self-registered Agent profiles.
struct RegistryState {
    items: Vec<AgentProfile>,
    blocked: bool,
}

pub struct AgentRegistry {
    path: PathBuf,
    state: Mutex<RegistryState>,
    pub changed: watch::Sender<()>,
}

impl AgentRegistry {
    pub fn open(socket: &Path) -> Self {
        let dir = socket.parent().unwrap_or_else(|| Path::new("."));
        let path = dir.join("agents.json");
        let (mut loaded, blocked) = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Vec<AgentProfile>>(&bytes) {
                Ok(raw) => (
                    raw.into_iter()
                        .filter_map(|p| p.sanitize_and_validate().ok())
                        .collect(),
                    false,
                ),
                Err(_) => (Vec::new(), true),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Vec::new(), false),
            Err(_) => (Vec::new(), true),
        };
        loaded.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        loaded.truncate(MAX_REGISTERED_AGENTS);
        let (changed, _) = watch::channel(());
        Self {
            path,
            state: Mutex::new(RegistryState {
                items: loaded,
                blocked,
            }),
            changed,
        }
    }

    pub fn is_blocked(&self) -> bool {
        self.state.lock().unwrap().blocked
    }

    pub fn list(&self) -> Vec<AgentProfile> {
        self.state.lock().unwrap().items.clone()
    }

    // Serialize the on-disk commit with the read/modify/write operation. Watchers must
    // never see an update that failed to persist or a stale concurrent snapshot.
    fn commit(&self, state: &mut RegistryState, next: Vec<AgentProfile>) -> io::Result<()> {
        if state.blocked {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "agents.json on disk is corrupted; refusing to overwrite",
            ));
        }
        atomic_write_private(&self.path, &serde_json::to_vec_pretty(&next)?)?;
        state.items = next;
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
        let mut state = self.state.lock().unwrap();
        let existing = state.items.iter().find(|a| {
            a.session_id == Some(sid)
                && a.id == clean.id
                && a.agent_session_id == clean.agent_session_id
                && a.fail_count() == 0
        });
        if ensure && let Some(current) = existing {
            let state_changed = clean.run_state.is_some() && clean.run_state != current.run_state;
            let resume_changed =
                clean.resume_cmd.is_some() && clean.resume_cmd != current.resume_cmd;
            let cwd_changed = clean.cwd.is_some() && clean.cwd != current.cwd;
            let env_changed =
                clean.runtime_env.is_some() && clean.runtime_env != current.runtime_env;
            if !state_changed && !resume_changed && !cwd_changed && !env_changed {
                return Ok(current.clone());
            }
            let mut updated = current.clone();
            if state_changed {
                updated.run_state = clean.run_state;
            }
            if resume_changed {
                updated.resume_cmd = clean.resume_cmd;
            }
            if cwd_changed {
                updated.cwd = clean.cwd;
            }
            if env_changed {
                updated.runtime_env = clean.runtime_env;
            }
            updated.updated_at = now_secs();
            let mut next = state.items.clone();
            if let Some(slot) = next.iter_mut().find(|a| {
                a.session_id == Some(sid)
                    && a.id == clean.id
                    && a.agent_session_id == clean.agent_session_id
                    && a.fail_count() == 0
            }) {
                *slot = updated.clone();
            }
            self.commit(&mut state, next)?;
            return Ok(updated);
        }
        if clean.run_state.is_none() {
            clean.run_state = existing.and_then(|a| a.run_state);
        }
        if clean.resume_cmd.is_none() {
            clean.resume_cmd = existing.and_then(|a| a.resume_cmd.clone());
        }
        if clean.cwd.is_none() {
            clean.cwd = existing.and_then(|a| a.cwd.clone());
        }
        if clean.runtime_env.is_none() {
            clean.runtime_env = existing.and_then(|a| a.runtime_env.clone());
        }
        // Never accept a binding token chosen by the registering client.
        clean.binding_id = clean.agent_session_id.as_ref().map(|_| {
            existing
                .and_then(|a| a.binding_id)
                .unwrap_or_else(SessionId::new_v4)
        });
        clean.updated_at = now_secs();
        let mut next = state.items.clone();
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
        self.commit(&mut state, next)?;
        Ok(clean)
    }

    pub fn forget_session(&self, session: SessionId) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        if state
            .items
            .iter()
            .any(|item| item.session_id == Some(session))
        {
            let mut next = state.items.clone();
            next.retain(|item| item.session_id != Some(session));
            self.commit(&mut state, next)?;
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
        let state = self.state.lock().unwrap();
        let key = state
            .items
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
        let mut state = self.state.lock().unwrap();
        let mut next = state.items.clone();
        next.retain(|a| {
            a.id != target
                || (session.is_some() && (a.session_id != session || a.binding_id != token))
        });
        if next.len() != state.items.len() {
            self.commit(&mut state, next)?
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
    let protect_existing_binding =
        is_session_start && !crate::capture::has_explicit_user_input(&obj);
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
    let usage = "usage: retty register --name NAME [--id ID] [--agent-session-id ID] [--resume-cmd CMD] [--ensure] [--hook-stdin] [--if-unbound] [--version VER] [--hook-mode MODE] [--prefs-mode MODE] [--skill-path PATH] [--hook-path PATH] [--capabilities a,b] [--verify-json PATH|-] [--json]";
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
    let mut resume_cmd: Option<String> = None;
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
        } else if arg == "--resume-cmd" {
            resume_cmd = Some(next_utf8(&mut args, "--resume-cmd")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--resume-cmd=")) {
            resume_cmd = Some(v.to_owned());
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
        resume_cmd,
        cwd: std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned()),
        runtime_env: crate::freeze::capture_current_runtime_env(None),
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
        .unwrap_or("retty");
    // Always allocate a unique private 0600 sibling temp file (never PID-only),
    // fsync its contents, atomically rename, then fsync the parent directory.
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".tmp")
        .tempfile_in(dir)?;
    #[cfg(unix)]
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(target).map_err(|err| err.error)?;
    #[cfg(unix)]
    if let Ok(parent) = fs::File::open(dir) {
        let _ = parent.sync_all();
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
                    resume_cmd: None,
                    cwd: None,
                    runtime_env: None,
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
                resume_cmd: None,
                cwd: None,
                runtime_env: None,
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
        let dir = tempfile::tempdir().unwrap();

        // 1. Canonical subagent hook payload skips prefs & register.
        let sub_payload = serde_json::json!({
            "hookEventName": "SessionStart",
            "conversationId": "sub-conv-1",
            "parent_conversation_id": "main-conv",
            "is_subagent": true,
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

        // 2. Unverified SessionStart (empty lastUserInput) sets `protect_existing_binding = true`
        //    so a background/subagent startup still cannot steal an active PTY binding.
        let unverified_start = serde_json::json!({
            "hookEventName": "SessionStart",
            "conversationId": "sub-conv-2",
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
            resume_cmd: None,
            cwd: None,
            runtime_env: None,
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

    #[test]
    fn prefs_store_concurrent_sets_never_collide_or_diverge_from_disk() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let store = Arc::new(PrefsStore::open(&sock));

        let mut handles = Vec::new();
        for worker in 0..8 {
            let store = Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                for iter in 0..25 {
                    let body = format!("worker-{worker}-iter-{iter}");
                    store
                        .set(&body)
                        .expect("concurrent PrefsStore::set must never fail temp-file collision");
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // Final in-memory text must equal the exact bytes persisted on disk.
        let on_disk = fs::read_to_string(store.path()).unwrap();
        assert_eq!(store.get(), on_disk);
        assert!(on_disk.starts_with("worker-"));
        // Zero leftover temporary files in daemon dir.
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    }

    #[test]
    fn corrupt_or_oversized_prefs_and_agents_json_are_blocked_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");

        // 1. Invalid UTF-8 PREFS.md -> blocked, verbatim bytes preserved across set().
        let bad_prefs_bytes = vec![0xff, 0xfe, 0x00, b'p', b'r', b'e', b'f'];
        let prefs_path = dir.path().join("PREFS.md");
        fs::write(&prefs_path, &bad_prefs_bytes).unwrap();
        let prefs = PrefsStore::open(&sock);
        assert!(prefs.is_blocked());
        assert!(prefs.set("new prefs").is_err());
        assert_eq!(fs::read(&prefs_path).unwrap(), bad_prefs_bytes);

        // 2. Oversized PREFS.md (> MAX_PREFS_BYTES) -> blocked, verbatim bytes preserved.
        let huge_prefs = vec![b'a'; MAX_PREFS_BYTES + 128];
        fs::write(&prefs_path, &huge_prefs).unwrap();
        let prefs_huge = PrefsStore::open(&sock);
        assert!(prefs_huge.is_blocked());
        assert!(prefs_huge.set("short").is_err());
        assert_eq!(fs::read(&prefs_path).unwrap(), huge_prefs);

        // 3. Corrupt agents.json -> blocked, verbatim bytes preserved across upsert/delete/forget.
        let corrupt_agents = b"{ malformed agents json [";
        let agents_path = dir.path().join("agents.json");
        fs::write(&agents_path, corrupt_agents).unwrap();
        let reg = AgentRegistry::open(&sock);
        assert!(reg.is_blocked());
        assert!(reg.list().is_empty());

        let sid = SessionId::new_v4();
        let profile = AgentProfile {
            id: "demo".into(),
            name: "Demo".into(),
            version: None,
            session_id: Some(sid),
            agent_session_id: Some("conv-1".into()),
            binding_id: None,
            hook_mode: "turn-end-hook".into(),
            prefs_mode: "hook-inject".into(),
            skill_path: None,
            hook_path: None,
            capabilities: vec!["hook".into()],
            checks: vec![],
            run_state: Some(AgentRunState::Idle),
            resume_cmd: None,
            cwd: None,
            runtime_env: None,
            updated_at: 0,
        };
        assert!(reg.upsert(profile, false, &[sid]).is_err());
        assert!(reg.list().is_empty());
        assert_eq!(fs::read(&agents_path).unwrap(), corrupt_agents);
    }

    #[test]
    fn agent_registry_coverage_guided_graph_walk_with_scc_and_corrupt_fault() {
        use retty_core::harness::{
            CoverageWalker, EdgeSpec, GraphSpec, NodeSpec, Rng, StoreKind, WalkChoice,
            check_no_dead_ends, shrink_minimal, walk_seeds, walk_steps,
        };

        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        enum RegNode {
            Unregistered,
            PtyBound,
            ConversationBound,
            Superseded,
            CorruptBlocked,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        enum RegEdge {
            BindPtyOnly,
            BindConversation,
            SupersedeBySiblingPty,
            DeleteScoped,
            ForgetSession,
            InjectCorruptDiskAndReopen,
            RestoreHealthyDiskAndReopen,
            WriteWithActiveBinding,
        }

        const ALL_EDGES: [RegEdge; 8] = [
            RegEdge::BindPtyOnly,
            RegEdge::BindConversation,
            RegEdge::SupersedeBySiblingPty,
            RegEdge::DeleteScoped,
            RegEdge::ForgetSession,
            RegEdge::InjectCorruptDiskAndReopen,
            RegEdge::RestoreHealthyDiskAndReopen,
            RegEdge::WriteWithActiveBinding,
        ];

        let graph = GraphSpec {
            name: "DaemonAgentRegistry",
            nodes: vec![
                NodeSpec {
                    node: RegNode::Unregistered,
                    label: "Unregistered",
                    allowed_writes: &[StoreKind::DaemonRegistry],
                    forbidden_writes: &[StoreKind::DaemonNotes],
                },
                NodeSpec {
                    node: RegNode::PtyBound,
                    label: "PtyBound",
                    allowed_writes: &[StoreKind::DaemonRegistry],
                    forbidden_writes: &[StoreKind::DaemonNotes],
                },
                NodeSpec {
                    node: RegNode::ConversationBound,
                    label: "ConversationBound",
                    allowed_writes: &[StoreKind::DaemonRegistry, StoreKind::DaemonNotes],
                    forbidden_writes: &[],
                },
                NodeSpec {
                    node: RegNode::Superseded,
                    label: "Superseded",
                    allowed_writes: &[StoreKind::DaemonRegistry],
                    forbidden_writes: &[StoreKind::DaemonNotes],
                },
                NodeSpec {
                    node: RegNode::CorruptBlocked,
                    label: "CorruptBlocked",
                    allowed_writes: &[],
                    forbidden_writes: &[StoreKind::DaemonRegistry, StoreKind::DaemonNotes],
                },
            ],
            edges: vec![
                EdgeSpec {
                    from: RegNode::Unregistered,
                    edge: RegEdge::BindPtyOnly,
                    label: "upsert(pty only)",
                    to: RegNode::PtyBound,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::Unregistered,
                    edge: RegEdge::BindConversation,
                    label: "upsert(named conv)",
                    to: RegNode::ConversationBound,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::Unregistered,
                    edge: RegEdge::InjectCorruptDiskAndReopen,
                    label: "corrupt agents.json + reopen",
                    to: RegNode::CorruptBlocked,
                    is_fault: true,
                },
                EdgeSpec {
                    from: RegNode::PtyBound,
                    edge: RegEdge::BindConversation,
                    label: "upgrade to named conv",
                    to: RegNode::ConversationBound,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::PtyBound,
                    edge: RegEdge::DeleteScoped,
                    label: "delete_bound(s1)",
                    to: RegNode::Unregistered,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::PtyBound,
                    edge: RegEdge::ForgetSession,
                    label: "forget_session(s1)",
                    to: RegNode::Unregistered,
                    is_fault: true,
                },
                EdgeSpec {
                    from: RegNode::ConversationBound,
                    edge: RegEdge::WriteWithActiveBinding,
                    label: "with_binding(s1, b1) -> Ok(conv_key)",
                    to: RegNode::ConversationBound,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::ConversationBound,
                    edge: RegEdge::SupersedeBySiblingPty,
                    label: "s3 takes over conv -> old b1 invalid",
                    to: RegNode::Superseded,
                    is_fault: true,
                },
                EdgeSpec {
                    from: RegNode::ConversationBound,
                    edge: RegEdge::DeleteScoped,
                    label: "delete_bound(s1, b1)",
                    to: RegNode::Unregistered,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::ConversationBound,
                    edge: RegEdge::ForgetSession,
                    label: "forget_session(s1)",
                    to: RegNode::Unregistered,
                    is_fault: true,
                },
                EdgeSpec {
                    from: RegNode::Superseded,
                    edge: RegEdge::BindConversation,
                    label: "s1 reclaims conv -> fresh binding_id",
                    to: RegNode::ConversationBound,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::Superseded,
                    edge: RegEdge::ForgetSession,
                    label: "forget_session(s3)",
                    to: RegNode::Unregistered,
                    is_fault: false,
                },
                EdgeSpec {
                    from: RegNode::CorruptBlocked,
                    edge: RegEdge::RestoreHealthyDiskAndReopen,
                    label: "repair agents.json + reopen",
                    to: RegNode::Unregistered,
                    is_fault: false,
                },
            ],
        };
        check_no_dead_ends(&graph).unwrap();

        let mk_prof = |id: &str, sid: SessionId, conv: Option<&str>| AgentProfile {
            id: id.into(),
            name: id.into(),
            version: Some("1.0".into()),
            session_id: Some(sid),
            agent_session_id: conv.map(str::to_owned),
            binding_id: None,
            hook_mode: "turn-end-hook".into(),
            prefs_mode: "hook-inject".into(),
            skill_path: None,
            hook_path: None,
            capabilities: vec!["conversation-binding".into()],
            checks: vec![],
            run_state: Some(AgentRunState::Idle),
            resume_cmd: None,
            cwd: None,
            runtime_env: None,
            updated_at: 0,
        };

        let replay = |steps: &[RegEdge]| -> Result<(), String> {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("daemon.sock");
            let agents_path = dir.path().join("agents.json");
            let corrupt_bytes = b"{ corrupt agents json";
            let s1 = SessionId::from_u128(1);
            let s2 = SessionId::from_u128(2); // Untouched sibling session
            let s3 = SessionId::from_u128(3); // Takeover session for conv-1
            let live = [s1, s2, s3];

            let mut reg = AgentRegistry::open(&sock);
            let sib_saved = reg
                .upsert(mk_prof("sib", s2, Some("conv-sib")), false, &live)
                .unwrap();
            let sib_bid = sib_saved.binding_id.unwrap();
            let mut last_s1_bid: Option<SessionId> = None;

            let observe = |reg: &AgentRegistry| -> RegNode {
                if reg.is_blocked() {
                    return RegNode::CorruptBlocked;
                }
                let list = reg.list();
                if let Some(a) = list.iter().find(|a| a.session_id == Some(s1)) {
                    if a.agent_session_id.is_some() && a.binding_id.is_some() {
                        RegNode::ConversationBound
                    } else {
                        RegNode::PtyBound
                    }
                } else if list.iter().any(|a| a.session_id == Some(s3)) {
                    RegNode::Superseded
                } else {
                    RegNode::Unregistered
                }
            };

            for (idx, &edge) in steps.iter().enumerate() {
                let before = observe(&reg);
                let expected = graph.expected_target(before, edge);
                let sib_before = reg.list().into_iter().find(|a| a.session_id == Some(s2));

                match edge {
                    RegEdge::BindPtyOnly => {
                        if before == RegNode::Unregistered {
                            reg.upsert(mk_prof("alpha", s1, None), false, &live)
                                .map_err(|e| e.to_string())?;
                            last_s1_bid = None;
                        } else if before == RegNode::CorruptBlocked {
                            if reg.upsert(mk_prof("alpha", s1, None), false, &live).is_ok() {
                                return Err(format!("step={idx}: CorruptBlocked allowed upsert!"));
                            }
                            if fs::read(&agents_path).unwrap() != corrupt_bytes {
                                return Err(format!(
                                    "step={idx}: CorruptBlocked overwrote agents.json!"
                                ));
                            }
                        }
                    }
                    RegEdge::BindConversation => {
                        if matches!(
                            before,
                            RegNode::Unregistered | RegNode::PtyBound | RegNode::Superseded
                        ) {
                            let saved = reg
                                .upsert(mk_prof("alpha", s1, Some("conv-1")), false, &live)
                                .map_err(|e| e.to_string())?;
                            last_s1_bid = saved.binding_id;
                        } else if before == RegNode::CorruptBlocked
                            && reg
                                .upsert(mk_prof("alpha", s1, Some("conv-1")), false, &live)
                                .is_ok()
                        {
                            return Err(format!("step={idx}: CorruptBlocked allowed upsert!"));
                        }
                    }
                    RegEdge::SupersedeBySiblingPty => {
                        if before == RegNode::ConversationBound {
                            let old_bid = last_s1_bid.unwrap();
                            let p3 = reg
                                .upsert(mk_prof("alpha", s3, Some("conv-1")), false, &live)
                                .map_err(|e| e.to_string())?;
                            if p3.binding_id == Some(old_bid) {
                                return Err(format!("step={idx}: takeover reused old binding_id"));
                            }
                            if reg.with_binding(Some(s1), Some(old_bid), Ok).is_ok() {
                                return Err(format!(
                                    "step={idx}: superseded binding_id still accepted!"
                                ));
                            }
                        }
                    }
                    RegEdge::DeleteScoped => {
                        if before == RegNode::PtyBound {
                            reg.delete_bound("alpha", Some(s1), None)
                                .map_err(|e| e.to_string())?;
                        } else if before == RegNode::ConversationBound {
                            reg.delete_bound("alpha", Some(s1), last_s1_bid)
                                .map_err(|e| e.to_string())?;
                        } else if before == RegNode::Superseded {
                            // Illegal probe: stale s1 token cannot delete s3!
                            let _ = reg.delete_bound("alpha", Some(s1), last_s1_bid);
                        }
                    }
                    RegEdge::ForgetSession => {
                        if matches!(before, RegNode::PtyBound | RegNode::ConversationBound) {
                            reg.forget_session(s1).map_err(|e| e.to_string())?;
                        } else if before == RegNode::Superseded {
                            reg.forget_session(s3).map_err(|e| e.to_string())?;
                        }
                    }
                    RegEdge::InjectCorruptDiskAndReopen => {
                        if before == RegNode::Unregistered {
                            fs::write(&agents_path, corrupt_bytes).unwrap();
                            reg = AgentRegistry::open(&sock);
                        }
                    }
                    RegEdge::RestoreHealthyDiskAndReopen => {
                        if before == RegNode::CorruptBlocked {
                            let _ = fs::remove_file(&agents_path);
                            reg = AgentRegistry::open(&sock);
                            let _ = reg
                                .upsert(mk_prof("sib", s2, Some("conv-sib")), false, &live)
                                .unwrap();
                        }
                    }
                    RegEdge::WriteWithActiveBinding => {
                        let tok = last_s1_bid.unwrap_or_else(SessionId::new_v4);
                        let res = reg.with_binding(Some(s1), Some(tok), Ok);
                        if before == RegNode::ConversationBound {
                            if res.is_err() {
                                return Err(format!("step={idx}: active binding rejected"));
                            }
                        } else if res.is_ok() {
                            return Err(format!(
                                "step={idx}: illegal WriteWithActiveBinding accepted in {before:?}"
                            ));
                        }
                    }
                }

                let after = observe(&reg);
                match expected {
                    Some(exp) if after != exp => {
                        return Err(format!(
                            "step={idx}: {before:?} --{edge:?}--> expected {exp:?}, got {after:?}"
                        ));
                    }
                    None if after != before => {
                        return Err(format!(
                            "step={idx}: illegal {edge:?} moved {before:?} -> {after:?}"
                        ));
                    }
                    _ => {}
                }

                // Sibling S2 must stay completely untouched whenever not in CorruptBlocked reopen!
                if !matches!(
                    edge,
                    RegEdge::InjectCorruptDiskAndReopen | RegEdge::RestoreHealthyDiskAndReopen
                ) && before != RegNode::CorruptBlocked
                {
                    let sib_after = reg.list().into_iter().find(|a| a.session_id == Some(s2));
                    if sib_after != sib_before {
                        return Err(format!(
                            "step={idx}: sibling S2 mutated by {edge:?} in {before:?}"
                        ));
                    }
                    if sib_after.as_ref().and_then(|a| a.binding_id) == Some(sib_bid)
                        && reg.with_binding(Some(s2), Some(sib_bid), Ok).is_err()
                    {
                        return Err(format!("step={idx}: sibling S2 binding broke"));
                    }
                }
            }
            Ok(())
        };

        let steps_per_seed = walk_steps(900);
        for seed in walk_seeds(0xDAE0_0001, 2) {
            let mut rng = Rng::new(seed);
            let mut walker = CoverageWalker::new(25);
            let mut cur = RegNode::Unregistered;
            let mut trace = Vec::with_capacity(steps_per_seed);

            for _ in 0..steps_per_seed {
                let choice = walker.pick_next(&graph, &ALL_EDGES, cur, &mut rng);
                match choice {
                    WalkChoice::Legal {
                        edge, expected_to, ..
                    } => {
                        trace.push(edge);
                        cur = expected_to;
                    }
                    WalkChoice::Illegal { edge } => {
                        trace.push(edge);
                    }
                }
            }
            walker.assert_full_coverage(&graph, &ALL_EDGES);
            if let Err(err) = replay(&trace) {
                let minimal = shrink_minimal(&trace, 200, |cand| replay(cand).is_err());
                panic!(
                    "[GRAPH-WALK FAIL] DaemonAgentRegistry (RETTY_WALK_SEED={seed})\n\
                     - 原因: {err}\n\
                     - ddmin 最小复现 ({} 步): {:?}\n\
                     - 修复指引: 用 RETTY_WALK_SEED={seed} 复现并固化为永久回归哨兵。",
                    minimal.len(),
                    minimal
                );
            }
        }
    }

    #[test]
    fn resume_cmd_validation_rejects_control_chars_and_preserves_across_ensure() {
        assert_eq!(validate_resume_cmd("   ").unwrap(), None);
        assert_eq!(
            validate_resume_cmd("  my-agent --resume abc-123  ").unwrap(),
            Some("my-agent --resume abc-123".into())
        );
        assert!(validate_resume_cmd("echo hi\nrm -rf /").is_err());
        assert!(validate_resume_cmd("echo hi\r").is_err());
        assert!(validate_resume_cmd("echo \x00 hi").is_err());
        assert!(validate_resume_cmd(&"a".repeat(MAX_RESUME_CMD_BYTES + 1)).is_err());

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let reg = AgentRegistry::open(&sock);
        let sid = SessionId::new_v4();
        let base = |resume_cmd: Option<&str>, run_state: Option<AgentRunState>| AgentProfile {
            id: "demo".into(),
            name: "Demo".into(),
            version: None,
            session_id: Some(sid),
            agent_session_id: Some("conv-1".into()),
            binding_id: None,
            hook_mode: "turn-end-hook".into(),
            prefs_mode: "hook-inject".into(),
            skill_path: None,
            hook_path: None,
            capabilities: vec!["hook".into()],
            checks: vec![],
            run_state,
            resume_cmd: resume_cmd.map(str::to_owned),
            cwd: Some("/srv/project".into()),
            runtime_env: Some(crate::freeze::CapturedEnv {
                path_prepend: vec!["/srv/project/.venv/bin".into()],
                vars: std::collections::BTreeMap::from([(
                    "VIRTUAL_ENV".into(),
                    "/srv/project/.venv".into(),
                )]),
                redacted_count: 1,
            }),
            updated_at: 0,
        };

        let first = reg
            .upsert(
                base(Some("demo --resume conv-1"), Some(AgentRunState::Idle)),
                true,
                &[sid],
            )
            .unwrap();
        assert_eq!(first.resume_cmd.as_deref(), Some("demo --resume conv-1"));

        // Subsequent `--ensure` without `resume_cmd` preserves it while updating `run_state`.
        let second = reg
            .upsert(base(None, Some(AgentRunState::Working)), true, &[sid])
            .unwrap();
        assert_eq!(second.resume_cmd.as_deref(), Some("demo --resume conv-1"));
        assert_eq!(second.run_state, Some(AgentRunState::Working));

        // Updating `resume_cmd` via `--ensure` persists the new value.
        let third = reg
            .upsert(
                base(Some("demo --resume conv-1 --fast"), None),
                true,
                &[sid],
            )
            .unwrap();
        assert_eq!(
            third.resume_cmd.as_deref(),
            Some("demo --resume conv-1 --fast")
        );
        assert_eq!(third.run_state, Some(AgentRunState::Working));

        // Reloading from disk preserves `resume_cmd`.
        let reloaded = AgentRegistry::open(&sock);
        assert_eq!(
            reloaded.list()[0].resume_cmd.as_deref(),
            Some("demo --resume conv-1 --fast")
        );
    }
}
