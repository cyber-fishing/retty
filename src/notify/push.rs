//! Conditional external push notifications via a vendor-agnostic interface:
//! HTTP JSON `webhook` (delivered via `curl --config -` so URLs/tokens stay in stdin)
//! or a local `command` hook (canonical JSON on stdin plus `RETTY_NOTIFY_*` env vars).

use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rune::TextEdit;
use serde::{Deserialize, Serialize};

use crate::core::notify::SessionActivity;
use crate::terminal::{SharedWaker, wake};

const MAX_TARGET_LEN: usize = 512;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_KEYWORDS: usize = 16;
const MAX_KEYWORD_LEN: usize = 64;
const MAX_SNIPPET_CHARS: usize = 140;
const MIN_COOLDOWN_SECS: u64 = 5;
const MAX_COOLDOWN_SECS: u64 = 3600;
const DEFAULT_COOLDOWN_SECS: u64 = 30;
const KEYWORD_SCAN_INTERVAL_SECS: f64 = 0.5;
const BELL_SUPPRESS_SECS: f64 = 2.0;
const URGENT_SETTLE_SECS: f64 = 1.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushTransport {
    #[default]
    Webhook,
    Command,
}

impl PushTransport {
    pub const ALL: [Self; 2] = [Self::Webhook, Self::Command];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidatedTarget {
    Webhook(String),
    Command(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyPushConfig {
    pub enabled: bool,
    pub transport: PushTransport,
    pub target: String,
    pub on_blocked: bool,
    pub on_error: bool,
    pub on_done: bool,
    pub on_bell: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    pub only_when_unfocused: bool,
    pub cooldown_secs: u64,
}

impl Default for NotifyPushConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            transport: PushTransport::Webhook,
            target: String::new(),
            on_blocked: true,
            on_error: true,
            on_done: false,
            on_bell: false,
            keywords: Vec::new(),
            only_when_unfocused: true,
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
        }
    }
}

impl NotifyPushConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn normalize(&mut self) {
        let trimmed: String = self.target.trim().chars().take(MAX_TARGET_LEN).collect();
        self.target = trimmed;
        self.cooldown_secs = self
            .cooldown_secs
            .clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS);
        let mut seen = Vec::with_capacity(self.keywords.len().min(MAX_KEYWORDS));
        let mut out = Vec::with_capacity(self.keywords.len().min(MAX_KEYWORDS));
        for kw in self.keywords.drain(..) {
            let cleaned: String = kw
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_KEYWORD_LEN)
                .collect();
            if cleaned.is_empty() {
                continue;
            }
            let lower = cleaned.to_lowercase();
            if seen.contains(&lower) {
                continue;
            }
            seen.push(lower);
            out.push(cleaned);
            if out.len() >= MAX_KEYWORDS {
                break;
            }
        }
        self.keywords = out;
    }

    pub fn is_configured(&self) -> bool {
        !self.target.trim().is_empty()
            && (self.on_blocked
                || self.on_error
                || self.on_done
                || self.on_bell
                || !self.keywords.is_empty())
    }

    pub fn validate_target(&self) -> Result<ValidatedTarget, String> {
        let raw = self.target.trim();
        match self.transport {
            PushTransport::Webhook => {
                if raw.is_empty()
                    || raw.chars().count() > MAX_TARGET_LEN
                    || raw
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\\')
                {
                    return Err(tr!("notifyPush.invalidWebhook").to_owned());
                }
                validate_http_url(raw).map(ValidatedTarget::Webhook)
            }
            PushTransport::Command => {
                if raw.is_empty()
                    || raw.chars().count() > MAX_TARGET_LEN
                    || raw.chars().any(|c| c == '\0' || c == '\r' || c == '\n')
                {
                    return Err(tr!("notifyPush.invalidCommand").to_owned());
                }
                Ok(ValidatedTarget::Command(raw.to_owned()))
            }
        }
    }
}

fn validate_http_url(raw: &str) -> Result<String, String> {
    let invalid = || tr!("notifyPush.invalidWebhook").to_owned();
    let (https, rest) = if let Some(r) = raw.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = raw.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(invalid());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(invalid());
    }
    let host_part = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(inner) = host_part.strip_prefix('[') {
        let Some((v6, after)) = inner.split_once(']') else {
            return Err(invalid());
        };
        if !after.is_empty() && !after.starts_with(':') {
            return Err(invalid());
        }
        v6
    } else {
        host_part.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err(invalid());
    }
    if !https
        && !matches!(
            host.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "::1"
        )
    {
        return Err(invalid());
    }
    Ok(raw.to_owned())
}

pub struct PushFormState {
    pub enabled: bool,
    pub transport: PushTransport,
    pub target: TextEdit,
    pub on_blocked: bool,
    pub on_error: bool,
    pub on_done: bool,
    pub on_bell: bool,
    pub keywords: TextEdit,
    pub only_when_unfocused: bool,
    pub cooldown_secs: u64,
}

impl PushFormState {
    pub fn from_config(cfg: &NotifyPushConfig) -> Self {
        Self {
            enabled: cfg.enabled,
            transport: cfg.transport,
            target: TextEdit::new(&cfg.target),
            on_blocked: cfg.on_blocked,
            on_error: cfg.on_error,
            on_done: cfg.on_done,
            on_bell: cfg.on_bell,
            keywords: TextEdit::new(cfg.keywords.join(", ")),
            only_when_unfocused: cfg.only_when_unfocused,
            cooldown_secs: cfg.cooldown_secs,
        }
    }

    pub fn to_config(&self) -> NotifyPushConfig {
        let mut cfg = NotifyPushConfig {
            enabled: self.enabled,
            transport: self.transport,
            target: self.target.text.clone(),
            on_blocked: self.on_blocked,
            on_error: self.on_error,
            on_done: self.on_done,
            on_bell: self.on_bell,
            keywords: self
                .keywords
                .text
                .split([',', '，', '\n'])
                .map(str::to_owned)
                .collect(),
            only_when_unfocused: self.only_when_unfocused,
            cooldown_secs: self.cooldown_secs,
        };
        cfg.normalize();
        cfg
    }

    pub fn is_dirty(&self, cfg: &NotifyPushConfig) -> bool {
        self.to_config() != *cfg
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushTrigger {
    Blocked,
    Error,
    Done,
    Bell,
    Keyword(String),
    Test,
}

impl PushTrigger {
    fn key(&self) -> String {
        match self {
            Self::Blocked => "blocked".to_owned(),
            Self::Error => "error".to_owned(),
            Self::Done => "done".to_owned(),
            Self::Bell => "bell".to_owned(),
            Self::Keyword(kw) => format!("kw:{}", kw.to_lowercase()),
            Self::Test => "test".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushMessage {
    pub trigger: PushTrigger,
    pub machine_name: String,
    pub tab_title: String,
    pub agent_name: Option<String>,
    pub snippet: Option<String>,
    pub timestamp_secs: u64,
}

#[derive(Clone, Debug)]
pub struct PushSessionMeta {
    pub machine_name: String,
    pub tab_title: String,
    pub agent_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PushSessionSnap {
    pub session_id: usize,
    pub activity: SessionActivity,
    pub bell_count: u64,
    pub meta: PushSessionMeta,
}

pub fn build_payload(
    msg: &PushMessage,
    messages: &rune_i18n::I18n,
) -> (String, String, serde_json::Value) {
    let trigger_label = match &msg.trigger {
        PushTrigger::Blocked => tr!(@get messages, "notifyPush.triggerBlocked"),
        PushTrigger::Error => tr!(@get messages, "notifyPush.triggerError"),
        PushTrigger::Done => tr!(@get messages, "notifyPush.triggerDone"),
        PushTrigger::Bell => tr!(@get messages, "notifyPush.triggerBell"),
        PushTrigger::Keyword(_) => tr!(@get messages, "notifyPush.triggerKeyword"),
        PushTrigger::Test => tr!(@get messages, "notifyPush.testTitle"),
    };
    let (title, body) = if msg.trigger == PushTrigger::Test {
        (
            tr!(@get messages, "notifyPush.testTitle").to_owned(),
            tr!(@get messages, "notifyPush.testBody").to_owned(),
        )
    } else {
        let label_part = msg
            .agent_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&msg.tab_title);
        let title = format!(
            "[Retty] {trigger_label} · {} · {label_part}",
            msg.machine_name
        );
        let mut lines = vec![
            format!(
                "{}: {}",
                tr!(@get messages, "notifyPush.msgMachine"),
                msg.machine_name
            ),
            format!(
                "{}: {}",
                tr!(@get messages, "notifyPush.msgSession"),
                msg.tab_title
            ),
            format!(
                "{}: {trigger_label}",
                tr!(@get messages, "notifyPush.msgTrigger")
            ),
        ];
        if let PushTrigger::Keyword(kw) = &msg.trigger {
            lines.push(format!(
                "{}: {kw}",
                tr!(@get messages, "notifyPush.msgKeyword")
            ));
        }
        if let Some(snippet) = &msg.snippet {
            lines.push(format!(
                "{}: {snippet}",
                tr!(@get messages, "notifyPush.msgSnippet")
            ));
        }
        (title, lines.join("\n"))
    };

    let payload = serde_json::json!({
        "event": msg.trigger.key(),
        "title": title,
        "body": body,
        "machine": msg.machine_name,
        "tab": msg.tab_title,
        "agent": msg.agent_name,
        "keyword": match &msg.trigger {
            PushTrigger::Keyword(kw) => Some(kw.as_str()),
            _ => None,
        },
        "snippet": msg.snippet,
        "timestamp": msg.timestamp_secs,
    });
    (title, body, payload)
}

/// Runs a user-configured local hook command, passing canonical JSON on stdin and metadata in
/// `RETTY_NOTIFY_*` env vars so untrusted terminal text is never interpolated into shell syntax.
pub fn deliver_via_command(
    command: &str,
    payload: &serde_json::Value,
    msg: &PushMessage,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let bytes =
        serde_json::to_vec(payload).map_err(|_| "payload serialization failed".to_owned())?;
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    let keyword = match &msg.trigger {
        PushTrigger::Keyword(kw) => kw.as_str(),
        _ => "",
    };
    cmd.env("RETTY_NOTIFY_EVENT", msg.trigger.key())
        .env("RETTY_NOTIFY_TITLE", title)
        .env("RETTY_NOTIFY_BODY", body)
        .env("RETTY_NOTIFY_MACHINE", &msg.machine_name)
        .env("RETTY_NOTIFY_TAB", &msg.tab_title)
        .env(
            "RETTY_NOTIFY_AGENT",
            msg.agent_name.as_deref().unwrap_or(""),
        )
        .env("RETTY_NOTIFY_KEYWORD", keyword)
        .env("RETTY_NOTIFY_SNIPPET", msg.snippet.as_deref().unwrap_or(""))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("command failed ({})", e.kind()))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&bytes);
        let _ = stdin.flush();
    }
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("exit {}", status.code().unwrap_or(-1)))
                };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("command timed out".to_owned());
                }
                std::thread::sleep(COMMAND_POLL_INTERVAL);
            }
            Err(e) => return Err(format!("command failed ({})", e.kind())),
        }
    }
}

fn curl_program() -> &'static str {
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

/// Delivers JSON via `curl --config -` so the destination URL/token stays strictly in stdin.
pub fn deliver_via_curl(url: &str, payload: &serde_json::Value) -> Result<(), String> {
    let mut tmp = tempfile::NamedTempFile::new()
        .map_err(|e| format!("failed to prepare payload ({})", e.kind()))?;
    let bytes =
        serde_json::to_vec(payload).map_err(|_| "payload serialization failed".to_owned())?;
    tmp.write_all(&bytes)
        .and_then(|()| tmp.flush())
        .map_err(|e| format!("failed to write payload ({})", e.kind()))?;

    let mut cmd = Command::new(curl_program());
    cmd.args([
        "-sS",
        "--max-time",
        "10",
        "--proto",
        "=http,https",
        "--header",
        "Content-Type: application/json; charset=utf-8",
        "--data-binary",
        &format!("@{}", tmp.path().display()),
        "--write-out",
        "\n%{http_code}",
        "--config",
        "-",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{} unavailable ({})", curl_program(), e.kind()))?;
    if let Some(mut stdin) = child.stdin.take() {
        let cfg_line = format!("url = \"{url}\"\n");
        let _ = stdin.write_all(cfg_line.as_bytes());
        let _ = stdin.flush();
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("{} failed ({})", curl_program(), e.kind()))?;
    if !output.status.success() {
        return Err(format!(
            "{} exit {}",
            curl_program(),
            output.status.code().unwrap_or(-1)
        ));
    }
    let stdout = output.stdout;
    let status_bytes = stdout
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(&stdout[..], |idx| &stdout[idx + 1..]);
    let code = std::str::from_utf8(status_bytes)
        .unwrap_or("")
        .trim()
        .parse::<u16>()
        .map_err(|_| "invalid HTTP status".to_owned())?;
    if (200..300).contains(&code) {
        Ok(())
    } else {
        Err(format!("HTTP {code}"))
    }
}

fn fnv1a_hash(s: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn sanitize_snippet(line: &str) -> String {
    line.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_SNIPPET_CHARS)
        .collect()
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct SessionTrack {
    activity: SessionActivity,
    bell_count: u64,
    last_typed_alert_at: Option<f64>,
    last_screen_hash: Option<u64>,
    last_scan_at: f64,
    keywords_sig: Vec<String>,
    last_keyword_line_hash: HashMap<String, u64>,
}

struct PendingPush {
    trigger: PushTrigger,
    meta: PushSessionMeta,
    fire_at: f64,
}

#[derive(Default)]
pub struct PushMonitor {
    sessions: HashMap<usize, SessionTrack>,
    pending: HashMap<usize, PendingPush>,
    last_sent: HashMap<(usize, String), f64>,
}

impl PushMonitor {
    pub fn remove_session(&mut self, id: usize) {
        self.sessions.remove(&id);
        self.pending.remove(&id);
        self.last_sent.retain(|(sid, _), _| *sid != id);
    }

    pub fn next_wake(&self, now: f64) -> Option<Duration> {
        let min_fire = self
            .pending
            .values()
            .map(|p| p.fire_at)
            .fold(f64::INFINITY, f64::min);
        if !min_fire.is_finite() {
            return None;
        }
        Some(Duration::from_secs_f64((min_fire - now).max(0.01)))
    }

    fn settle_delay(delay_secs: u64, trigger: &PushTrigger) -> f64 {
        if delay_secs == 0 {
            return 0.0;
        }
        match trigger {
            PushTrigger::Blocked | PushTrigger::Error => {
                (delay_secs as f64).min(URGENT_SETTLE_SECS)
            }
            PushTrigger::Done | PushTrigger::Bell => delay_secs as f64,
            PushTrigger::Keyword(_) | PushTrigger::Test => 0.0,
        }
    }

    fn cooldown_ok(
        &self,
        session_id: usize,
        trigger: &PushTrigger,
        now: f64,
        cooldown: u64,
    ) -> bool {
        let key = (session_id, trigger.key());
        self.last_sent
            .get(&key)
            .is_none_or(|prev| now - *prev >= cooldown as f64)
    }

    fn record_sent(&mut self, session_id: usize, trigger: &PushTrigger, now: f64) {
        self.last_sent.insert((session_id, trigger.key()), now);
    }

    pub fn observe_session(
        &mut self,
        cfg: &NotifyPushConfig,
        delay_secs: u64,
        now: f64,
        focused: bool,
        snap: &PushSessionSnap,
    ) -> Vec<PushMessage> {
        let mut out = Vec::new();
        if !cfg.enabled || !cfg.is_configured() {
            self.pending.clear();
            return out;
        }
        let sid = snap.session_id;
        let Some(track) = self.sessions.get_mut(&sid) else {
            self.sessions.insert(
                sid,
                SessionTrack {
                    activity: snap.activity,
                    bell_count: snap.bell_count,
                    last_typed_alert_at: None,
                    last_screen_hash: None,
                    last_scan_at: now,
                    keywords_sig: Vec::new(),
                    last_keyword_line_hash: HashMap::new(),
                },
            );
            return out;
        };
        let prev_activity = track.activity;
        let prev_bell = track.bell_count;
        track.activity = snap.activity;
        track.bell_count = snap.bell_count;

        if snap.activity == SessionActivity::Working || (cfg.only_when_unfocused && focused) {
            self.pending.remove(&sid);
            return out;
        }

        let trigger = if snap.activity != prev_activity {
            match snap.activity {
                SessionActivity::Blocked if cfg.on_blocked => Some(PushTrigger::Blocked),
                SessionActivity::Error if cfg.on_error => Some(PushTrigger::Error),
                SessionActivity::Done if cfg.on_done => Some(PushTrigger::Done),
                _ => None,
            }
        } else if snap.bell_count > prev_bell && cfg.on_bell {
            let suppressed = track
                .last_typed_alert_at
                .is_some_and(|at| now - at < BELL_SUPPRESS_SECS);
            (!suppressed).then_some(PushTrigger::Bell)
        } else {
            None
        };

        let Some(trigger) = trigger else {
            return out;
        };
        if trigger != PushTrigger::Bell {
            track.last_typed_alert_at = Some(now);
        }

        let delay = Self::settle_delay(delay_secs, &trigger);
        if delay <= 0.0 {
            if self.cooldown_ok(sid, &trigger, now, cfg.cooldown_secs) {
                self.record_sent(sid, &trigger, now);
                out.push(PushMessage {
                    trigger,
                    machine_name: snap.meta.machine_name.clone(),
                    tab_title: snap.meta.tab_title.clone(),
                    agent_name: snap.meta.agent_name.clone(),
                    snippet: None,
                    timestamp_secs: unix_now_secs(),
                });
            }
        } else {
            self.pending.insert(
                sid,
                PendingPush {
                    trigger,
                    meta: snap.meta.clone(),
                    fire_at: now + delay,
                },
            );
        }
        out
    }

    pub fn tick(
        &mut self,
        cfg: &NotifyPushConfig,
        now: f64,
        window_focused: bool,
        focused_session: Option<usize>,
    ) -> Vec<PushMessage> {
        let mut out = Vec::new();
        if !cfg.enabled || !cfg.is_configured() {
            self.pending.clear();
            return out;
        }
        let mut due: Vec<usize> = self
            .pending
            .iter()
            .filter(|(_, p)| now >= p.fire_at)
            .map(|(&sid, _)| sid)
            .collect();
        due.sort_unstable();
        for sid in due {
            let Some(item) = self.pending.remove(&sid) else {
                continue;
            };
            let focused = window_focused && focused_session == Some(sid);
            if cfg.only_when_unfocused && focused {
                continue;
            }
            if !self.cooldown_ok(sid, &item.trigger, now, cfg.cooldown_secs) {
                continue;
            }
            self.record_sent(sid, &item.trigger, now);
            out.push(PushMessage {
                trigger: item.trigger,
                machine_name: item.meta.machine_name,
                tab_title: item.meta.tab_title,
                agent_name: item.meta.agent_name,
                snippet: None,
                timestamp_secs: unix_now_secs(),
            });
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub fn scan_keywords(
        &mut self,
        cfg: &NotifyPushConfig,
        now: f64,
        focused: bool,
        session_id: usize,
        screen_hash: u64,
        screen_text: impl FnOnce() -> String,
        meta: PushSessionMeta,
    ) -> Vec<PushMessage> {
        let mut out = Vec::new();
        if !cfg.enabled || cfg.keywords.is_empty() || (cfg.only_when_unfocused && focused) {
            return out;
        }
        let Some(track) = self.sessions.get_mut(&session_id) else {
            return out;
        };
        let keywords_changed = track.keywords_sig != cfg.keywords;
        let first_scan = track.last_screen_hash.is_none() || keywords_changed;
        if !first_scan
            && (track.last_screen_hash == Some(screen_hash)
                || now - track.last_scan_at < KEYWORD_SCAN_INTERVAL_SECS)
        {
            return out;
        }
        track.last_screen_hash = Some(screen_hash);
        track.last_scan_at = now;
        if keywords_changed {
            track.keywords_sig.clone_from(&cfg.keywords);
            track.last_keyword_line_hash.clear();
        }
        let text = screen_text();
        let lowered_keywords: Vec<(String, String)> = cfg
            .keywords
            .iter()
            .map(|kw| (kw.clone(), kw.to_lowercase()))
            .collect();
        let mut pending_hits: Vec<(String, String, u64)> = Vec::new();
        for (kw, kw_lower) in &lowered_keywords {
            if let Some(line) = text
                .lines()
                .rev()
                .find(|line| line.to_lowercase().contains(kw_lower))
            {
                let trimmed = line.trim();
                let line_hash = fnv1a_hash(trimmed);
                if first_scan {
                    track.last_keyword_line_hash.insert(kw.clone(), line_hash);
                } else if track.last_keyword_line_hash.get(kw) != Some(&line_hash) {
                    track.last_keyword_line_hash.insert(kw.clone(), line_hash);
                    pending_hits.push((kw.clone(), sanitize_snippet(trimmed), line_hash));
                }
            } else if first_scan {
                track.last_keyword_line_hash.remove(kw);
            }
        }
        for (kw, snippet, _) in pending_hits {
            let trigger = PushTrigger::Keyword(kw);
            if !self.cooldown_ok(session_id, &trigger, now, cfg.cooldown_secs) {
                continue;
            }
            self.record_sent(session_id, &trigger, now);
            out.push(PushMessage {
                trigger,
                machine_name: meta.machine_name.clone(),
                tab_title: meta.tab_title.clone(),
                agent_name: meta.agent_name.clone(),
                snippet: Some(snippet),
                timestamp_secs: unix_now_secs(),
            });
        }
        out
    }
}

struct PushJob {
    target: ValidatedTarget,
    payload: serde_json::Value,
    title: String,
    body: String,
    msg: PushMessage,
    reply: Option<mpsc::Sender<Result<String, String>>>,
    wake: SharedWaker,
}

#[derive(Default)]
pub struct PushRuntime {
    pub monitor: PushMonitor,
    worker_tx: Option<mpsc::SyncSender<PushJob>>,
    test_rx: Option<mpsc::Receiver<Result<String, String>>>,
    pub test_in_flight: bool,
    pub last_test: Option<Result<String, String>>,
}

impl PushRuntime {
    pub fn remove_session(&mut self, id: usize) {
        self.monitor.remove_session(id);
    }

    fn ensure_worker(&mut self) -> Option<mpsc::SyncSender<PushJob>> {
        if let Some(tx) = &self.worker_tx {
            return Some(tx.clone());
        }
        let (tx, rx) = mpsc::sync_channel::<PushJob>(16);
        std::thread::Builder::new()
            .name("retty-notify-push".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = match &job.target {
                        ValidatedTarget::Webhook(url) => deliver_via_curl(url, &job.payload),
                        ValidatedTarget::Command(cmd) => {
                            deliver_via_command(cmd, &job.payload, &job.msg, &job.title, &job.body)
                        }
                    };
                    if let Some(reply) = job.reply {
                        let msg = result.map(|()| String::new());
                        let _ = reply.send(msg);
                        wake(&job.wake);
                    }
                }
            })
            .ok()?;
        self.worker_tx = Some(tx.clone());
        Some(tx)
    }

    pub fn enqueue(
        &mut self,
        cfg: &NotifyPushConfig,
        msg: PushMessage,
        messages: &rune_i18n::I18n,
        wake_slot: SharedWaker,
    ) {
        let Ok(target) = cfg.validate_target() else {
            return;
        };
        let (title, body, payload) = build_payload(&msg, messages);
        if let Some(tx) = self.ensure_worker() {
            let _ = tx.try_send(PushJob {
                target,
                payload,
                title,
                body,
                msg,
                reply: None,
                wake: wake_slot,
            });
        }
    }

    pub fn send_test(
        &mut self,
        cfg: &NotifyPushConfig,
        messages: &rune_i18n::I18n,
        wake_slot: SharedWaker,
    ) {
        let target = match cfg.validate_target() {
            Ok(target) => target,
            Err(err) => {
                self.test_in_flight = false;
                self.last_test = Some(Err(err));
                return;
            }
        };
        let msg = PushMessage {
            trigger: PushTrigger::Test,
            machine_name: tr!(@get messages, "machine.local").to_owned(),
            tab_title: "Retty".to_owned(),
            agent_name: None,
            snippet: None,
            timestamp_secs: unix_now_secs(),
        };
        let (title, body, payload) = build_payload(&msg, messages);
        let (reply_tx, reply_rx) = mpsc::channel();
        if let Some(tx) = self.ensure_worker()
            && tx
                .try_send(PushJob {
                    target,
                    payload,
                    title,
                    body,
                    msg,
                    reply: Some(reply_tx),
                    wake: wake_slot,
                })
                .is_ok()
        {
            self.test_in_flight = true;
            self.last_test = None;
            self.test_rx = Some(reply_rx);
        } else {
            self.test_in_flight = false;
            self.last_test = Some(Err(
                tr!(@get messages, "notifyPush.testFailed", error = "queue full"),
            ));
        }
    }

    pub fn poll_test_result(&mut self) -> bool {
        let Some(rx) = &self.test_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.test_in_flight = false;
                self.test_rx = None;
                self.last_test = Some(result);
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.test_in_flight = false;
                self.test_rx = None;
                self.last_test = Some(Err("worker stopped".to_owned()));
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    fn sample_meta() -> PushSessionMeta {
        PushSessionMeta {
            machine_name: "forgets".into(),
            tab_title: "train.py".into(),
            agent_name: Some("agy".into()),
        }
    }

    #[test]
    fn validates_webhook_and_command_targets_safely() {
        let mut cfg = NotifyPushConfig {
            target: "https://hooks.example.com/notify".into(),
            ..Default::default()
        };
        assert_eq!(
            cfg.validate_target().unwrap(),
            ValidatedTarget::Webhook("https://hooks.example.com/notify".into())
        );
        cfg.target = "http://127.0.0.1:9999/hook".into();
        assert_eq!(
            cfg.validate_target().unwrap(),
            ValidatedTarget::Webhook("http://127.0.0.1:9999/hook".into())
        );
        cfg.target = "http://example.com/hook".into();
        assert!(cfg.validate_target().is_err());
        cfg.target = "https://example.com/hook\noutput = /tmp/x".into();
        assert!(cfg.validate_target().is_err());
        cfg.target = "https://example.com/\"bad".into();
        assert!(cfg.validate_target().is_err());
        cfg.target = "file:///etc/passwd".into();
        assert!(cfg.validate_target().is_err());

        cfg.transport = PushTransport::Command;
        cfg.target = "notify-send \"Retty\"".into();
        assert_eq!(
            cfg.validate_target().unwrap(),
            ValidatedTarget::Command("notify-send \"Retty\"".into())
        );
        cfg.target = "   ".into();
        assert!(cfg.validate_target().is_err());
        cfg.target = "echo hi\necho bye".into();
        assert!(cfg.validate_target().is_err());
        cfg.target = "echo\0hi".into();
        assert!(cfg.validate_target().is_err());
        cfg.target = "a".repeat(MAX_TARGET_LEN + 1);
        assert!(cfg.validate_target().is_err());
    }

    #[test]
    fn builds_canonical_json_payload() {
        let msg = PushMessage {
            trigger: PushTrigger::Keyword("CUDA OOM".into()),
            machine_name: "gpu".into(),
            tab_title: "run.sh".into(),
            agent_name: Some("worker".into()),
            snippet: Some("RuntimeError: CUDA OOM".into()),
            timestamp_secs: 123,
        };
        let lang = crate::i18n::Language::English.messages();
        let (title, body, payload) = build_payload(&msg, lang);
        assert!(title.contains("gpu") && title.contains("worker"));
        assert!(body.contains("CUDA OOM"));
        assert_eq!(payload["event"], "kw:cuda oom");
        assert_eq!(payload["title"], title);
        assert_eq!(payload["body"], body);
        assert_eq!(payload["machine"], "gpu");
        assert_eq!(payload["tab"], "run.sh");
        assert_eq!(payload["agent"], "worker");
        assert_eq!(payload["keyword"], "CUDA OOM");
        assert_eq!(payload["snippet"], "RuntimeError: CUDA OOM");
        assert_eq!(payload["timestamp"], 123);
    }

    #[test]
    fn monitor_handles_settle_cancel_focus_cooldown_and_keyword_seeding() {
        let cfg = NotifyPushConfig {
            enabled: true,
            target: "https://hooks.example.com/notify".into(),
            on_blocked: true,
            on_error: true,
            on_done: false,
            on_bell: false,
            keywords: vec!["waiting for approval".into()],
            only_when_unfocused: true,
            cooldown_secs: 30,
            ..Default::default()
        };
        let mut monitor = PushMonitor::default();
        let meta = sample_meta();

        // Seed initial state (must not fire).
        assert!(
            monitor
                .observe_session(
                    &cfg,
                    5,
                    1.0,
                    false,
                    &PushSessionSnap {
                        session_id: 1,
                        activity: SessionActivity::Idle,
                        bell_count: 0,
                        meta: meta.clone(),
                    },
                )
                .is_empty()
        );

        // Transition to Blocked -> scheduled (+1s settle delay).
        assert!(
            monitor
                .observe_session(
                    &cfg,
                    5,
                    2.0,
                    false,
                    &PushSessionSnap {
                        session_id: 1,
                        activity: SessionActivity::Blocked,
                        bell_count: 0,
                        meta: meta.clone(),
                    },
                )
                .is_empty()
        );
        assert!(monitor.tick(&cfg, 2.5, false, None).is_empty());

        // Returning to Working cancels pending alert.
        assert!(
            monitor
                .observe_session(
                    &cfg,
                    5,
                    2.6,
                    false,
                    &PushSessionSnap {
                        session_id: 1,
                        activity: SessionActivity::Working,
                        bell_count: 0,
                        meta: meta.clone(),
                    },
                )
                .is_empty()
        );
        assert!(monitor.tick(&cfg, 4.0, false, None).is_empty());

        // Blocked again, settles and fires once unfocused.
        let _ = monitor.observe_session(
            &cfg,
            5,
            5.0,
            false,
            &PushSessionSnap {
                session_id: 1,
                activity: SessionActivity::Blocked,
                bell_count: 0,
                meta: meta.clone(),
            },
        );
        let fired = monitor.tick(&cfg, 6.1, false, None);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].trigger, PushTrigger::Blocked);

        // Cooldown suppresses duplicate Blocked within 30s.
        let _ = monitor.observe_session(
            &cfg,
            0,
            10.0,
            false,
            &PushSessionSnap {
                session_id: 1,
                activity: SessionActivity::Idle,
                bell_count: 0,
                meta: meta.clone(),
            },
        );
        assert!(
            monitor
                .observe_session(
                    &cfg,
                    0,
                    11.0,
                    false,
                    &PushSessionSnap {
                        session_id: 1,
                        activity: SessionActivity::Blocked,
                        bell_count: 0,
                        meta: meta.clone(),
                    },
                )
                .is_empty()
        );

        // Focused session is suppressed when only_when_unfocused is true.
        assert!(
            monitor
                .observe_session(
                    &cfg,
                    0,
                    40.0,
                    true,
                    &PushSessionSnap {
                        session_id: 1,
                        activity: SessionActivity::Error,
                        bell_count: 0,
                        meta: meta.clone(),
                    },
                )
                .is_empty()
        );

        // Keyword seeding ignores preexisting matching line.
        assert!(
            monitor
                .scan_keywords(
                    &cfg,
                    41.0,
                    false,
                    1,
                    100,
                    || "already waiting for approval".into(),
                    meta.clone(),
                )
                .is_empty()
        );
        // Same hash -> ignored.
        assert!(
            monitor
                .scan_keywords(
                    &cfg,
                    42.0,
                    false,
                    1,
                    100,
                    || panic!("must not read screen when hash unchanged"),
                    meta.clone(),
                )
                .is_empty()
        );
        // New matching line -> fires with snippet.
        let kw = monitor.scan_keywords(
            &cfg,
            43.0,
            false,
            1,
            200,
            || "prompt: Waiting for approval (y/n)".into(),
            meta,
        );
        assert_eq!(kw.len(), 1);
        assert_eq!(
            kw[0].trigger,
            PushTrigger::Keyword("waiting for approval".into())
        );
        assert_eq!(
            kw[0].snippet.as_deref(),
            Some("prompt: Waiting for approval (y/n)")
        );
    }

    #[test]
    fn delivers_json_post_to_loopback_http_server_via_curl() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&buf[..pos]);
                            let content_len = headers
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                            if buf.len() >= pos + 4 + content_len {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            let _ = stream.flush();
            String::from_utf8_lossy(&buf).into_owned()
        });

        let payload = serde_json::json!({ "title": "Retty", "desp": "hello" });
        let url = format!("http://{addr}/notify");
        deliver_via_curl(&url, &payload).unwrap();
        let request = server.join().unwrap();
        let (headers, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("POST /notify HTTP/1.1"));
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("content-type: application/json")
        );
        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["title"], "Retty");
        assert_eq!(parsed["desp"], "hello");
    }

    #[cfg(unix)]
    #[test]
    fn delivers_json_stdin_and_env_vars_to_hook_command() {
        let dir = tempfile::tempdir().unwrap();
        let json_out = dir.path().join("stdin.json");
        let env_out = dir.path().join("env.txt");
        let msg = PushMessage {
            trigger: PushTrigger::Keyword("$(touch pwned)".into()),
            machine_name: "gpu".into(),
            tab_title: "train.py".into(),
            agent_name: Some("agy".into()),
            snippet: Some("hit $(touch pwned)".into()),
            timestamp_secs: 456,
        };
        let lang = crate::i18n::Language::English.messages();
        let (title, body, payload) = build_payload(&msg, lang);
        let cmd = format!(
            "cat > '{}' && printf '%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n' \"$RETTY_NOTIFY_EVENT\" \"$RETTY_NOTIFY_MACHINE\" \"$RETTY_NOTIFY_TAB\" \"$RETTY_NOTIFY_AGENT\" \"$RETTY_NOTIFY_KEYWORD\" \"$RETTY_NOTIFY_SNIPPET\" > '{}'",
            json_out.display(),
            env_out.display()
        );
        deliver_via_command(&cmd, &payload, &msg, &title, &body).unwrap();
        let stdin_raw = std::fs::read_to_string(&json_out).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&stdin_raw).unwrap();
        assert_eq!(parsed["event"], "kw:$(touch pwned)");
        assert_eq!(parsed["timestamp"], 456);
        let env_raw = std::fs::read_to_string(&env_out).unwrap();
        let lines: Vec<&str> = env_raw.lines().collect();
        assert_eq!(
            lines,
            vec![
                "kw:$(touch pwned)",
                "gpu",
                "train.py",
                "agy",
                "$(touch pwned)",
                "hit $(touch pwned)",
            ]
        );
    }
}
