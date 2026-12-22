//! Safe Agent runtime environment capture and daemon-side `retty freeze` / `retty thaw` CLI.
//!
//! Zero vendor hardcoding: captures only generic runtime environment deltas (PATH prepend,
//! virtualenvs, toolchains, non-sensitive project vars) from inside the Agent's own child
//! process (`retty hook` / `retty register`), strictly redacts credential-like keys, and
//! stores daemon-side `freeze.json` via atomic private `0600` single-writer persistence.

use crate::agents::{AgentProfile, AgentRunState, now_secs, validate_resume_cmd};
use crate::client::Client;
use crate::protocol::{SessionId, SessionSignal, Size, Status};
use crate::session::CreateSpec;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

pub const MAX_CAPTURED_ENV_VARS: usize = 64;
pub const MAX_CAPTURED_ENV_VALUE_BYTES: usize = 4096;
pub const MAX_CAPTURED_PATH_PREPEND: usize = 32;
pub const MAX_CAPTURED_PATH_ENTRY_BYTES: usize = 512;
pub const MAX_FREEZE_FILE_BYTES: usize = 2 * 1024 * 1024;

const STANDARD_SYSTEM_PATHS: &[&str] = &[
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
    "/opt/homebrew/bin",
    "/opt/homebrew/sbin",
];

const ALLOWLISTED_TOOLCHAIN_KEYS: &[&str] = &[
    "VIRTUAL_ENV",
    "VIRTUAL_ENV_PROMPT",
    "CONDA_PREFIX",
    "CONDA_DEFAULT_ENV",
    "CONDA_SHLVL",
    "PYENV_VERSION",
    "UV_PROJECT_ENVIRONMENT",
    "NVM_DIR",
    "NVM_BIN",
    "NODE_ENV",
    "GOROOT",
    "GOPATH",
    "RUSTUP_TOOLCHAIN",
    "CARGO_HOME",
    "JAVA_HOME",
    "SDKMAN_DIR",
    "RBENV_VERSION",
    "KUBECONFIG",
    "DOCKER_HOST",
    "COMPOSE_PROJECT_NAME",
    "AWS_PROFILE",
    "AWS_DEFAULT_REGION",
    "AWS_REGION",
    "CLOUDSDK_CONFIG",
    "GOOGLE_CLOUD_PROJECT",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "LANG",
    "LC_ALL",
    "EDITOR",
    "VISUAL",
    "TZ",
];

const TRANSIENT_KEYS: &[&str] = &[
    "_",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "LINES",
    "COLUMNS",
    "TERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "COLORTERM",
    "WINDOWID",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "SSH_AUTH_SOCK",
    "SSH_CLIENT",
    "SSH_CONNECTION",
    "SSH_TTY",
    "GPG_TTY",
    "TMUX",
    "TMUX_PANE",
    "STY",
    "HOSTNAME",
    "HOST",
    "USER",
    "LOGNAME",
    "HOME",
    "SHELL",
    "MAIL",
    "TMPDIR",
    "XPC_FLAGS",
    "XPC_SERVICE_NAME",
    "__CF_USER_TEXT_ENCODING",
    "__CFBundleIdentifier",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "SECURITYSESSIONID",
    "LaunchInstanceID",
    "HISTFILE",
];

fn is_zero(v: &usize) -> bool {
    *v == 0
}

fn invalid_input(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Validates POSIX environment variable name syntax (`[A-Za-z_][A-Za-z0-9_]*`, <= 128 bytes).
pub fn is_valid_env_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Returns `true` for keys that look like credentials, tokens, secrets, or session cookies.
/// Such variables are NEVER persisted into agent metadata or freeze snapshots.
pub fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASS",
        "AUTH",
        "CREDENTIAL",
        "PRIVATE",
        "COOKIE",
        "JWT",
        "BEARER",
        "DATABASE_URL",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

/// Returns `true` for Retty internal variables or OS/session-transient variables that must
/// be recomputed fresh by the new PTY after a reboot.
pub fn is_transient_or_internal_env_key(key: &str) -> bool {
    key.starts_with("RETTY_") || TRANSIENT_KEYS.contains(&key)
}

/// Sanitized runtime environment delta captured from inside an Agent process.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapturedEnv {
    /// Non-system PATH directories prepended in the Agent's runtime (e.g. `.venv/bin`, nvm).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub path_prepend: Vec<String>,
    /// Safe non-sensitive toolchain/project environment variables.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// Number of sensitive variables intentionally skipped/redacted during capture.
    #[serde(skip_serializing_if = "is_zero")]
    pub redacted_count: usize,
}

impl CapturedEnv {
    pub fn is_empty(&self) -> bool {
        self.path_prepend.is_empty() && self.vars.is_empty() && self.redacted_count == 0
    }

    /// Strict wire & disk validation: enforces key syntax, strips any sensitive or internal
    /// keys even if sent directly over RPC, and caps lengths/counts.
    pub fn sanitize_and_validate(self) -> Option<Self> {
        let mut path_prepend = Vec::new();
        let mut seen_paths = HashSet::new();
        for entry in self.path_prepend {
            let trimmed = entry.trim();
            if trimmed.is_empty()
                || trimmed.len() > MAX_CAPTURED_PATH_ENTRY_BYTES
                || trimmed.contains(':')
                || trimmed.chars().any(char::is_control)
            {
                continue;
            }
            if seen_paths.insert(trimmed.to_owned()) {
                path_prepend.push(trimmed.to_owned());
                if path_prepend.len() >= MAX_CAPTURED_PATH_PREPEND {
                    break;
                }
            }
        }

        let mut vars = BTreeMap::new();
        let mut redacted_count = self.redacted_count;
        for (key, value) in self.vars {
            if !is_valid_env_key(&key) || is_transient_or_internal_env_key(&key) || key == "PATH" {
                continue;
            }
            if is_sensitive_env_key(&key) {
                redacted_count = redacted_count.saturating_add(1);
                continue;
            }
            if value.is_empty()
                || value.len() > MAX_CAPTURED_ENV_VALUE_BYTES
                || value.chars().any(char::is_control)
            {
                continue;
            }
            vars.insert(key, value);
            if vars.len() >= MAX_CAPTURED_ENV_VARS {
                break;
            }
        }

        let out = Self {
            path_prepend,
            vars,
            redacted_count,
        };
        (!out.is_empty()).then_some(out)
    }

    /// Builds a clean environment vector suitable for `CreateSpec.env` when recreating a PTY.
    pub fn to_create_env(&self, current_path: Option<&str>) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .vars
            .iter()
            .filter(|(k, _)| {
                is_valid_env_key(k)
                    && !is_transient_or_internal_env_key(k)
                    && !is_sensitive_env_key(k)
                    && k.as_str() != "PATH"
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !self.path_prepend.is_empty() {
            let mut merged: Vec<&str> = Vec::new();
            let mut seen = HashSet::new();
            for entry in &self.path_prepend {
                if !entry.is_empty() && seen.insert(entry.as_str()) {
                    merged.push(entry.as_str());
                }
            }
            if let Some(base) = current_path {
                for entry in base.split(':').filter(|s| !s.is_empty()) {
                    if seen.insert(entry) {
                        merged.push(entry);
                    }
                }
            }
            if !merged.is_empty() {
                out.push(("PATH".into(), merged.join(":")));
            }
        }
        out
    }
}

fn is_retty_ephemeral_proxy(key: &str, value: &str, retty_upstream: Option<&str>) -> bool {
    let lower = key.to_ascii_lowercase();
    if !matches!(
        lower.as_str(),
        "http_proxy" | "https_proxy" | "all_proxy" | "no_proxy"
    ) {
        return false;
    }
    let Some(upstream) = retty_upstream.filter(|s| !s.is_empty()) else {
        return false;
    };
    if lower == "no_proxy" {
        return true;
    }
    value.contains(upstream)
}

/// Captures a sanitized `CapturedEnv` from an explicit environment snapshot and optional
/// extra key-value overrides (e.g. from hook payload `"env"`).
pub fn capture_runtime_env_from(
    current_env: &[(String, String)],
    extra_vars: Option<&BTreeMap<String, String>>,
    base_path: Option<&str>,
) -> Option<CapturedEnv> {
    let retty_upstream = current_env
        .iter()
        .find(|(k, _)| k == "RETTY_NET_UPSTREAM")
        .map(|(_, v)| v.as_str());

    let mut path_prepend = Vec::new();
    let base_set: HashSet<&str> = base_path
        .map(|p| p.split(':').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    if let Some((_, raw_path)) = current_env.iter().find(|(k, _)| k == "PATH") {
        for entry in raw_path.split(':').filter(|s| !s.is_empty()) {
            let is_extra = if base_path.is_some() {
                !base_set.contains(entry)
            } else {
                // Without a daemon baseline, keep custom directories before system dirs
                // (e.g., `.venv/bin`, conda, nvm, cargo, local bin) and skip bare OS dirs.
                !STANDARD_SYSTEM_PATHS.contains(&entry)
            };
            if is_extra
                && !entry.contains("/.retty/remote/")
                && entry.len() <= MAX_CAPTURED_PATH_ENTRY_BYTES
                && !entry.chars().any(char::is_control)
                && !path_prepend.iter().any(|p| p == entry)
            {
                path_prepend.push(entry.to_owned());
                if path_prepend.len() >= MAX_CAPTURED_PATH_PREPEND {
                    break;
                }
            }
        }
    }

    let mut vars = BTreeMap::new();
    let mut redacted_count = 0usize;

    for (key, value) in current_env {
        if !is_valid_env_key(key) || is_transient_or_internal_env_key(key) || key == "PATH" {
            continue;
        }
        if is_sensitive_env_key(key) {
            if !value.is_empty() {
                redacted_count = redacted_count.saturating_add(1);
            }
            continue;
        }
        if is_retty_ephemeral_proxy(key, value, retty_upstream) {
            continue;
        }
        if ALLOWLISTED_TOOLCHAIN_KEYS.contains(&key.as_str())
            && !value.is_empty()
            && value.len() <= MAX_CAPTURED_ENV_VALUE_BYTES
            && !value.chars().any(char::is_control)
        {
            vars.insert(key.clone(), value.clone());
        }
    }

    if let Some(extras) = extra_vars {
        for (key, value) in extras {
            if !is_valid_env_key(key) || is_transient_or_internal_env_key(key) || key == "PATH" {
                continue;
            }
            if is_sensitive_env_key(key) {
                if !value.is_empty() {
                    redacted_count = redacted_count.saturating_add(1);
                }
                continue;
            }
            if !value.is_empty()
                && value.len() <= MAX_CAPTURED_ENV_VALUE_BYTES
                && !value.chars().any(char::is_control)
                && vars.len() < MAX_CAPTURED_ENV_VARS
            {
                vars.insert(key.clone(), value.clone());
            }
        }
    }

    CapturedEnv {
        path_prepend,
        vars,
        redacted_count,
    }
    .sanitize_and_validate()
}

/// Captures the current process's sanitized runtime environment (called inside `retty hook` / `retty register`).
pub fn capture_current_runtime_env(
    extra_vars: Option<&BTreeMap<String, String>>,
) -> Option<CapturedEnv> {
    let pairs: Vec<(String, String)> = std::env::vars().collect();
    capture_runtime_env_from(&pairs, extra_vars, None)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FrozenDaemonSession {
    pub original_id: SessionId,
    pub cwd: PathBuf,
    pub size: Size,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_env: Option<CapturedEnv>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DaemonFreezeSnapshot {
    pub version: u32,
    pub created_at: u64,
    pub sessions: Vec<FrozenDaemonSession>,
}

fn freeze_file_path(socket: &Path) -> PathBuf {
    socket
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("freeze.json")
}

fn atomic_write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map(|_| ()).map_err(|e| e.error)?;
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Reads an existing daemon-side `freeze.json`. Returns `Ok(None)` when absent, and
/// `Err(InvalidData)` if corrupted or oversized so callers refuse to clobber original bytes.
pub fn read_daemon_freeze(socket: &Path) -> io::Result<Option<DaemonFreezeSnapshot>> {
    let path = freeze_file_path(socket);
    match fs::read(&path) {
        Ok(bytes) => {
            if bytes.len() > MAX_FREEZE_FILE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "freeze.json exceeds 2 MiB; refusing to overwrite",
                ));
            }
            let snap: DaemonFreezeSnapshot = serde_json::from_slice(&bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "freeze.json on disk is corrupted; refusing to overwrite",
                )
            })?;
            Ok(Some(snap))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub fn write_daemon_freeze(socket: &Path, snapshot: &DaemonFreezeSnapshot) -> io::Result<PathBuf> {
    // Refuse to overwrite a corrupted file already on disk.
    let _ = read_daemon_freeze(socket)?;
    let path = freeze_file_path(socket);
    let bytes = serde_json::to_vec_pretty(snapshot)
        .map_err(|e| io::Error::other(format!("serialize freeze snapshot: {e}")))?;
    atomic_write_private(&path, &bytes)?;
    Ok(path)
}

pub fn clear_daemon_freeze(socket: &Path) -> io::Result<()> {
    let path = freeze_file_path(socket);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// CLI entrypoint for `retty freeze [--timeout SECS] [--force] [--json]`.
pub fn freeze_cli(mut args: impl Iterator<Item = OsString>, socket: &Path) -> io::Result<()> {
    let usage = "usage: retty freeze [--timeout SECS] [--force] [--no-stop] [--json]";
    let mut timeout_secs: u64 = 8;
    let mut force = false;
    let mut no_stop = false;
    let mut json_mode = false;

    while let Some(arg) = args.next() {
        if arg == "--force" {
            force = true;
        } else if arg == "--no-stop" {
            no_stop = true;
        } else if arg == "--json" {
            json_mode = true;
        } else if arg == "--timeout" {
            let raw = args
                .next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| invalid_input("--timeout requires seconds"))?;
            timeout_secs = raw
                .parse::<u64>()
                .ok()
                .filter(|&n| (1..=120).contains(&n))
                .ok_or_else(|| invalid_input("--timeout must be 1..=120 seconds"))?;
        } else if let Some(raw) = arg.to_str().and_then(|s| s.strip_prefix("--timeout=")) {
            timeout_secs = raw
                .parse::<u64>()
                .ok()
                .filter(|&n| (1..=120).contains(&n))
                .ok_or_else(|| invalid_input("--timeout must be 1..=120 seconds"))?;
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else {
            return Err(invalid_input(&format!(
                "unexpected argument: {arg:?}\n{usage}"
            )));
        }
    }

    let mut client = Client::connect(socket)?;
    let info = client.hello()?;
    let sessions = client.list()?;
    let agents: Vec<AgentProfile> = if info.supports_agents() {
        client.agents().unwrap_or_default()
    } else {
        Vec::new()
    };

    let running: Vec<_> = sessions
        .into_iter()
        .filter(|s| s.status == Status::Running)
        .collect();

    let mut busy_agents = Vec::new();
    let mut frozen_sessions = Vec::new();
    for s in &running {
        let bound = agents
            .iter()
            .find(|a| a.session_id == Some(s.id) && a.fail_count() == 0);
        if let Some(agent) = bound
            && matches!(
                agent.run_state,
                Some(AgentRunState::Working | AgentRunState::Blocked)
            )
        {
            busy_agents.push((s.id, agent.name.clone()));
        }
        let cwd = bound
            .and_then(|a| a.cwd.as_deref())
            .map(PathBuf::from)
            .or_else(|| s.cwd.clone())
            .unwrap_or_else(|| s.initial_cwd.clone());
        frozen_sessions.push(FrozenDaemonSession {
            original_id: s.id,
            cwd,
            size: s.size,
            agent_id: bound.map(|a| a.id.clone()),
            agent_name: bound.map(|a| a.name.clone()),
            agent_session_id: bound.and_then(|a| a.agent_session_id.clone()),
            resume_cmd: bound.and_then(|a| a.resume_cmd.clone()),
            runtime_env: bound.and_then(|a| a.runtime_env.clone()),
        });
    }

    if !busy_agents.is_empty() && !force && !no_stop {
        let names: Vec<String> = busy_agents
            .iter()
            .map(|(id, name)| format!("{name} ({id})"))
            .collect();
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!(
                "active agent turn in progress ({}); wait for completion or pass --force",
                names.join(", ")
            ),
        ));
    }

    let snapshot = DaemonFreezeSnapshot {
        version: 1,
        created_at: now_secs(),
        sessions: frozen_sessions,
    };
    let path = write_daemon_freeze(socket, &snapshot)?;

    let mut still_running = Vec::new();
    if !no_stop && !snapshot.sessions.is_empty() {
        for item in &snapshot.sessions {
            let sig = if item.agent_id.is_some() {
                SessionSignal::SigTerm
            } else {
                SessionSignal::SigHup
            };
            if info.supports_freeze() {
                let _ = client.signal(item.original_id, sig);
            } else {
                let _ = client.close(item.original_id);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            let current = client.list().unwrap_or_default();
            still_running = snapshot
                .sessions
                .iter()
                .filter(|item| {
                    current
                        .iter()
                        .any(|s| s.id == item.original_id && s.status == Status::Running)
                })
                .map(|item| item.original_id)
                .collect();
            if still_running.is_empty() || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    let agent_count = snapshot
        .sessions
        .iter()
        .filter(|s| s.agent_id.is_some())
        .count();
    let plain_count = snapshot.sessions.len().saturating_sub(agent_count);

    if json_mode {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "path": path,
                "created_at": snapshot.created_at,
                "agent_count": agent_count,
                "plain_count": plain_count,
                "still_running": still_running,
            }))?
        );
    } else {
        println!(
            "frozen {} agent session(s) and {} plain session(s) -> {}",
            agent_count,
            plain_count,
            path.display()
        );
        if !still_running.is_empty() {
            println!(
                "warning: {} session(s) did not exit within {}s (left untouched, not SIGKILLed)",
                still_running.len(),
                timeout_secs
            );
        }
    }
    Ok(())
}

/// CLI entrypoint for `retty thaw [--no-resume] [--keep] [--json]`.
pub fn thaw_cli(args: impl Iterator<Item = OsString>, socket: &Path) -> io::Result<()> {
    let usage = "usage: retty thaw [--no-resume] [--keep] [--json]";
    let mut no_resume = false;
    let mut keep = false;
    let mut json_mode = false;

    for arg in args {
        if arg == "--no-resume" {
            no_resume = true;
        } else if arg == "--keep" {
            keep = true;
        } else if arg == "--json" {
            json_mode = true;
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else {
            return Err(invalid_input(&format!(
                "unexpected argument: {arg:?}\n{usage}"
            )));
        }
    }

    let Some(snapshot) = read_daemon_freeze(socket)? else {
        if json_mode {
            println!("{}", serde_json::json!({"thawed": 0, "resumed": 0}));
        } else {
            println!("no frozen workspace snapshot found");
        }
        return Ok(());
    };

    let mut client = Client::connect(socket)?;
    let base_path = std::env::var("PATH").ok();
    let mut thawed = Vec::new();
    let mut resumed_count = 0usize;

    for item in &snapshot.sessions {
        let cwd = if item.cwd.is_dir() {
            Some(item.cwd.clone())
        } else {
            None
        };
        let env = item
            .runtime_env
            .as_ref()
            .map(|captured| captured.to_create_env(base_path.as_deref()))
            .unwrap_or_default();
        let created = client.create(CreateSpec {
            cwd,
            size: item.size,
            env,
            ..CreateSpec::default()
        })?;
        let mut resumed = false;
        if !no_resume
            && let Some(cmd) = item.resume_cmd.as_deref()
            && let Ok(Some(valid)) = validate_resume_cmd(cmd)
        {
            let line = format!("{valid}\r");
            if client.input(created.id, line.as_bytes()).is_ok() {
                resumed = true;
                resumed_count += 1;
            }
        }
        thawed.push(serde_json::json!({
            "id": created.id,
            "cwd": item.cwd,
            "agent": item.agent_name,
            "resumed": resumed,
        }));
    }

    if !keep {
        clear_daemon_freeze(socket)?;
    }

    if json_mode {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "thawed": thawed.len(),
                "resumed": resumed_count,
                "sessions": thawed,
            }))?
        );
    } else {
        println!(
            "thawed {} session(s) ({} agent resume command(s) launched)",
            thawed.len(),
            resumed_count
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_runtime_env_keeps_toolchain_and_path_delta_and_redacts_secrets() {
        let env = vec![
            (
                "PATH".into(),
                "/home/u/proj/.venv/bin:/home/u/.retty/remote/bin:/usr/local/bin:/usr/bin:/bin"
                    .into(),
            ),
            ("VIRTUAL_ENV".into(), "/home/u/proj/.venv".into()),
            ("KUBECONFIG".into(), "/home/u/.kube/staging.yaml".into()),
            ("OPENAI_API_KEY".into(), "sk-secret-123".into()),
            ("GH_TOKEN".into(), "ghp_secret".into()),
            ("DB_PASSWORD".into(), "hunter2".into()),
            ("RETTY_SESSION_ID".into(), "1234".into()),
            ("RETTY_NET_UPSTREAM".into(), "127.0.0.1:41234".into()),
            ("HTTP_PROXY".into(), "http://127.0.0.1:41234".into()),
            ("HTTPS_PROXY".into(), "http://corp.proxy:8080".into()),
            ("SSH_AUTH_SOCK".into(), "/tmp/agent.sock".into()),
            ("PWD".into(), "/home/u/proj".into()),
        ];
        let mut extras = BTreeMap::new();
        extras.insert("MY_APP_ENV".into(), "staging".into());
        extras.insert("MY_API_SECRET".into(), "nope".into());

        let captured =
            capture_runtime_env_from(&env, Some(&extras), Some("/usr/local/bin:/usr/bin:/bin"))
                .expect("expected non-empty captured env");

        assert_eq!(captured.path_prepend, vec!["/home/u/proj/.venv/bin"]);
        assert_eq!(
            captured.vars.get("VIRTUAL_ENV").map(String::as_str),
            Some("/home/u/proj/.venv")
        );
        assert_eq!(
            captured.vars.get("KUBECONFIG").map(String::as_str),
            Some("/home/u/.kube/staging.yaml")
        );
        assert_eq!(
            captured.vars.get("HTTPS_PROXY").map(String::as_str),
            Some("http://corp.proxy:8080")
        );
        assert_eq!(
            captured.vars.get("MY_APP_ENV").map(String::as_str),
            Some("staging")
        );
        // Ephemeral Retty proxy port, Retty internals, transient vars, and all secrets MUST be excluded.
        assert!(!captured.vars.contains_key("HTTP_PROXY"));
        assert!(!captured.vars.contains_key("RETTY_SESSION_ID"));
        assert!(!captured.vars.contains_key("SSH_AUTH_SOCK"));
        assert!(!captured.vars.contains_key("PWD"));
        assert!(!captured.vars.contains_key("OPENAI_API_KEY"));
        assert!(!captured.vars.contains_key("GH_TOKEN"));
        assert!(!captured.vars.contains_key("DB_PASSWORD"));
        assert!(!captured.vars.contains_key("MY_API_SECRET"));
        assert_eq!(captured.redacted_count, 4);

        let create_env = captured.to_create_env(Some("/usr/bin:/bin"));
        assert!(
            create_env
                .iter()
                .any(|(k, v)| { k == "PATH" && v == "/home/u/proj/.venv/bin:/usr/bin:/bin" })
        );
        assert!(
            create_env
                .iter()
                .any(|(k, v)| k == "VIRTUAL_ENV" && v == "/home/u/proj/.venv")
        );
    }

    #[test]
    fn corrupt_daemon_freeze_json_refuses_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let path = dir.path().join("freeze.json");
        let bad = b"{ malformed freeze snapshot";
        fs::write(&path, bad).unwrap();

        assert!(read_daemon_freeze(&sock).is_err());
        let snap = DaemonFreezeSnapshot {
            version: 1,
            created_at: 1,
            sessions: vec![],
        };
        assert!(write_daemon_freeze(&sock, &snap).is_err());
        assert_eq!(fs::read(&path).unwrap(), bad);
    }

    #[test]
    fn daemon_freeze_and_thaw_cli_preserves_cwd_env_and_runs_resume_cmd() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let work_dir = dir.path().join("agent-work");
        fs::create_dir_all(&work_dir).unwrap();
        let work_dir = fs::canonicalize(&work_dir).unwrap();
        let marker = work_dir.join("thawed-marker.txt");

        let srv_sock = sock.clone();
        let server = thread::spawn(move || {
            let _ = crate::run_blocking(&srv_sock);
        });
        let mut client = loop {
            if let Ok(c) = Client::connect(&sock) {
                break c;
            }
            thread::sleep(Duration::from_millis(15));
        };

        let pty = client
            .create(CreateSpec {
                cwd: Some(work_dir.clone()),
                size: Size { rows: 24, cols: 80 },
                shell: Some(PathBuf::from("/bin/sh")),
                ..CreateSpec::default()
            })
            .unwrap()
            .id;

        // Register a Working Agent with sanitized runtime_env + resume_cmd.
        let resume_cmd = format!(
            "printf '%s|%s\\n' \"$VIRTUAL_ENV\" \"$PATH\" > '{}'",
            marker.display()
        );
        client
            .register_session_agent(
                AgentProfile {
                    id: "demo".into(),
                    name: "Demo Agent".into(),
                    version: Some("1.0".into()),
                    session_id: Some(pty),
                    agent_session_id: Some("conv-freeze-1".into()),
                    binding_id: None,
                    hook_mode: "turn-end-hook".into(),
                    prefs_mode: "hook-inject".into(),
                    skill_path: None,
                    hook_path: None,
                    capabilities: vec!["hook".into()],
                    checks: vec![],
                    run_state: Some(AgentRunState::Working),
                    resume_cmd: Some(resume_cmd.clone()),
                    cwd: Some(work_dir.to_string_lossy().into_owned()),
                    runtime_env: Some(CapturedEnv {
                        path_prepend: vec!["/opt/demo-venv/bin".into()],
                        vars: BTreeMap::from([("VIRTUAL_ENV".into(), "/opt/demo-venv".into())]),
                        redacted_count: 2,
                    }),
                    updated_at: 0,
                },
                false,
            )
            .unwrap();

        // Without --force, freeze refuses while Agent is Working.
        let busy_err = freeze_cli(Vec::<OsString>::new().into_iter(), &sock).unwrap_err();
        assert_eq!(busy_err.kind(), io::ErrorKind::ResourceBusy);

        // With --force, freeze writes freeze.json and gracefully stops the session.
        freeze_cli(
            [
                OsString::from("--force"),
                OsString::from("--timeout=5"),
                OsString::from("--json"),
            ]
            .into_iter(),
            &sock,
        )
        .unwrap();
        let saved = read_daemon_freeze(&sock)
            .unwrap()
            .expect("freeze.json should be written");
        assert_eq!(saved.sessions.len(), 1);
        assert_eq!(saved.sessions[0].cwd, work_dir);
        assert_eq!(
            saved.sessions[0].resume_cmd.as_deref(),
            Some(resume_cmd.as_str())
        );
        assert_eq!(
            saved.sessions[0]
                .runtime_env
                .as_ref()
                .and_then(|e| e.vars.get("VIRTUAL_ENV"))
                .map(String::as_str),
            Some("/opt/demo-venv")
        );

        // Thaw recreates session in exact cwd with restored env/PATH and runs resume_cmd, then clears freeze.json.
        thaw_cli([OsString::from("--json")].into_iter(), &sock).unwrap();
        assert!(read_daemon_freeze(&sock).unwrap().is_none());

        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() {
            assert!(Instant::now() < deadline, "thawed resume_cmd did not run");
            thread::sleep(Duration::from_millis(25));
        }
        let body = fs::read_to_string(&marker).unwrap();
        let (venv, path_val) = body
            .trim()
            .split_once('|')
            .expect("expected VIRTUAL_ENV|PATH");
        assert_eq!(venv, "/opt/demo-venv");
        let entries: Vec<&str> = path_val.split(':').collect();
        let venv_idx = entries
            .iter()
            .position(|&p| p == "/opt/demo-venv/bin")
            .expect("restored PATH must include prepended venv bin");
        if let Some(usr_idx) = entries.iter().position(|&p| p == "/usr/bin") {
            assert!(
                venv_idx < usr_idx,
                "prepended venv bin must precede /usr/bin: {path_val:?}"
            );
        }

        let _ = client.shutdown(true);
        let _ = server.join();
    }
}
