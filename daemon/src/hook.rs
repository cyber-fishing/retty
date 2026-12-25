//! Agent-agnostic lifecycle hook runtime (`retty hook <start|turn|stop|end>`).
//!
//! Retty implements a two-layer Agent Trait architecture with zero vendor hardcoding:
//! - **Agent side (thin Trait impl)**: each Agent reads its own native docs/config and maps
//!   whichever lifecycle events it supports onto `retty hook <start|turn|stop|end>` (optionally
//!   normalizing proprietary JSON keys to Retty's canonical keys: `conversation_id`, `is_subagent`,
//!   `state`, `last_user_input`, `last_assistant_message`, `transcript_path`, `cwd`).
//! - **Daemon side (this module)**: centralizes every cross-agent invariant in one place:
//!   - `<1 ms` fail-open no-op outside Retty (`RETTY_SOCKET` or `RETTY_SESSION_ID` unset)
//!   - canonical subagent filtering (`is_subagent`, `parent_conversation_id`, `root_conversation_id`,
//!     `subagent` event names) plus `if_unbound` protection on unverified `Start`
//!   - synthetic `retty verify` probe isolation (`conversationId == "retty-verify"` / nameless `Stop`)
//!   - daemon-authoritative `binding_id` resolution (eliminating fragile client-side cache files)
//!   - live `AgentRunState` transitions (`Idle -> Working -> Blocked / Done`)
//!   - turn-end capture + image bundling + deduplication + safe binding release.

use crate::agents::{
    AgentProfile, AgentRunState, PrefsHookFormat, format_prefs_hook_output, load_live_prefs,
    now_secs, parse_prefs_format, register_session_with_guard, resolve_optional_socket, slugify_id,
    validate_resume_cmd,
};
use crate::capture::{
    clamp_body, clamp_prompt, extract_conversation_id, extract_hook_cwd, extract_hook_env,
    extract_hook_run_state, extract_resume_cmd, has_explicit_user_input, infer_capture_title,
    is_subagent_hook_event, parse_hook_payload, post_if_new, read_hook_input,
};
use crate::client::Client;
use crate::notes::sanitize_title;
use crate::protocol::SessionId;
use serde_json::Value;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

const VERIFY_PROBE_CONVERSATION_ID: &str = "retty-verify";

const USAGE: &str = "usage: retty hook <start|turn|stop|end> --id ID|--name NAME [--version VER] \
    [--hook-mode MODE] [--prefs-mode MODE] [--skill-path PATH] [--hook-path PATH] \
    [--resume-cmd CMD] [--capabilities a,b] [--prefs-format auto|plain|inject-steps|additional-context|none] \
    [--event NAME] [--state idle|working|blocked|done] [--cwd DIR] [--title TITLE] [JSON_PAYLOAD]";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookPhase {
    Start,
    Turn,
    Stop,
    End,
}

impl HookPhase {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "start" | "session-start" | "session_start" => Some(Self::Start),
            "turn" | "turn-start" | "turn_start" => Some(Self::Turn),
            "stop" | "turn-end" | "turn_end" => Some(Self::Stop),
            "end" | "session-end" | "session_end" => Some(Self::End),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookPrefsMode {
    None,
    Format(PrefsHookFormat),
}

impl HookPrefsMode {
    fn parse(raw: &str) -> io::Result<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "none" | "off" | "disabled") {
            return Ok(Self::None);
        }
        parse_prefs_format(&lower).map(Self::Format)
    }

    fn empty_output(self) -> String {
        match self {
            Self::Format(PrefsHookFormat::Plain) => String::new(),
            _ => "{}".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HookArgs {
    pub phase: HookPhase,
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub hook_mode: String,
    pub prefs_mode: String,
    pub skill_path: Option<String>,
    pub hook_path: Option<String>,
    pub resume_cmd: Option<String>,
    pub capabilities: Vec<String>,
    pub prefs_format: HookPrefsMode,
    pub event_override: Option<String>,
    pub explicit_state: Option<AgentRunState>,
    pub cwd_override: Option<PathBuf>,
    pub title_override: Option<String>,
    pub positional: Option<String>,
}

impl HookArgs {
    fn effective_slug(&self) -> String {
        if self.id.trim().is_empty() {
            slugify_id(&self.name)
        } else {
            slugify_id(&self.id)
        }
    }

    fn empty_output(&self) -> String {
        match self.phase {
            HookPhase::Start | HookPhase::Turn => self.prefs_format.empty_output(),
            HookPhase::Stop | HookPhase::End => "{}".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HookPlan {
    /// Fail-open no-op (subagent, debounced intra-turn re-invocation, or ignored probe).
    NoOp,
    /// Format and print Reply Preferences without mutating daemon state (`retty-verify` probe).
    EmitPrefsOnly { format: PrefsHookFormat },
    /// Register/ensure session binding and update live `run_state`, optionally emitting prefs.
    EnsureRegistration {
        conversation_id: Option<String>,
        if_unbound: bool,
        run_state: AgentRunState,
        emit_prefs: Option<PrefsHookFormat>,
    },
    /// Resolve daemon-authoritative binding, capture turn-end reply, and update `run_state`.
    CaptureAndUpdateState {
        conversation_id: Option<String>,
        explicit_state: Option<AgentRunState>,
    },
    /// Release daemon-authoritative binding for exact `(session_id, id, conversation_id)`.
    ReleaseBinding { conversation_id: Option<String> },
}

/// Pure, zero-I/O planner mapping `(phase, options, parsed payload traits)` to an exact action.
pub(crate) fn plan_hook_action(
    phase: HookPhase,
    prefs_mode: HookPrefsMode,
    explicit_state: Option<AgentRunState>,
    payload_obj: Option<&serde_json::Map<String, Value>>,
    is_subagent: bool,
    has_user_input: bool,
) -> HookPlan {
    // 1. Subagent events NEVER bind, inject prefs, capture notes, update run_state, or release.
    if is_subagent {
        return HookPlan::NoOp;
    }

    let conversation_id = payload_obj.and_then(extract_conversation_id);
    let payload_state = payload_obj.and_then(extract_hook_run_state);
    let merged_state = explicit_state.or(payload_state);

    // 2. Synthetic `retty verify` prefs probe (`conversationId == "retty-verify"`) must never
    //    mutate daemon registration state.
    if conversation_id.as_deref() == Some(VERIFY_PROBE_CONVERSATION_ID) {
        return match (phase, prefs_mode) {
            (HookPhase::Start | HookPhase::Turn, HookPrefsMode::Format(format)) => {
                HookPlan::EmitPrefsOnly { format }
            }
            _ => HookPlan::NoOp,
        };
    }

    match phase {
        HookPhase::Start => {
            // An unverified `Start` (no explicit user prompt) protects any existing live
            // conversation binding on this PTY from silent hijacking.
            let if_unbound = !has_user_input;
            let emit_prefs = match prefs_mode {
                HookPrefsMode::Format(format) => Some(format),
                HookPrefsMode::None => None,
            };
            HookPlan::EnsureRegistration {
                conversation_id,
                if_unbound,
                run_state: merged_state.unwrap_or(AgentRunState::Idle),
                emit_prefs,
            }
        }
        HookPhase::Turn => {
            let invocation_num = payload_obj
                .and_then(|o| o.get("invocationNum").or_else(|| o.get("invocation_num")))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if invocation_num > 0 && merged_state.is_none() {
                return HookPlan::NoOp;
            }
            let emit_prefs = if invocation_num > 0 {
                None
            } else {
                match prefs_mode {
                    HookPrefsMode::Format(format) => Some(format),
                    HookPrefsMode::None => None,
                }
            };
            HookPlan::EnsureRegistration {
                conversation_id,
                if_unbound: false,
                run_state: merged_state.unwrap_or(AgentRunState::Working),
                emit_prefs,
            }
        }
        HookPhase::Stop => HookPlan::CaptureAndUpdateState {
            conversation_id,
            explicit_state: merged_state,
        },
        HookPhase::End => HookPlan::ReleaseBinding { conversation_id },
    }
}

fn plan_from_payload(args: &HookArgs, payload_val: Option<&Value>) -> HookPlan {
    let payload_obj = payload_val.and_then(Value::as_object);
    let is_subagent = payload_obj.is_some_and(is_subagent_hook_event);
    let has_user_input = payload_obj.is_some_and(has_explicit_user_input);
    plan_hook_action(
        args.phase,
        args.prefs_format,
        args.explicit_state,
        payload_obj,
        is_subagent,
        has_user_input,
    )
}

/// CLI entrypoint for `retty hook <start|turn|stop|end>`.
pub fn run(args: impl Iterator<Item = OsString>, explicit_socket: Option<&Path>) -> io::Result<()> {
    let Some(parsed) = parse_args(args)? else {
        println!("{USAGE}");
        return Ok(());
    };
    let socket = resolve_optional_socket(explicit_socket);
    let session_id = std::env::var("RETTY_SESSION_ID")
        .ok()
        .and_then(|raw| raw.parse::<SessionId>().ok());
    let agent_enabled = crate::skill::agent_integration_enabled();
    let out = run_with_gate(&parsed, socket.as_deref(), session_id, agent_enabled);
    if !out.is_empty() {
        println!("{out}");
    }
    Ok(())
}

fn run_with_gate(
    parsed: &HookArgs,
    socket: Option<&Path>,
    session_id: Option<SessionId>,
    agent_enabled: bool,
) -> String {
    // Strict `<1 ms` fail-open outside Retty or in pure terminal mode without reading stdin.
    if socket.is_none() || session_id.is_none() || !agent_enabled {
        return parsed.empty_output();
    }
    let raw_input = read_hook_input(parsed.positional.as_deref());
    execute_hook(parsed, socket, session_id, raw_input.as_deref())
}

pub(crate) fn parse_args(mut args: impl Iterator<Item = OsString>) -> io::Result<Option<HookArgs>> {
    let Some(first) = args.next() else {
        return Err(invalid_input(USAGE));
    };
    if first == "-h" || first == "--help" {
        return Ok(None);
    }
    let phase = first
        .to_str()
        .and_then(HookPhase::parse)
        .ok_or_else(|| invalid_input(&format!("unknown hook phase {first:?}\n{USAGE}")))?;

    let mut id = String::new();
    let mut name = String::new();
    let mut version: Option<String> = None;
    let mut hook_mode = String::from("turn-end-hook");
    let mut prefs_mode_override: Option<String> = None;
    let mut skill_path: Option<String> = None;
    let mut hook_path: Option<String> = None;
    let mut resume_cmd: Option<String> = None;
    let mut capabilities: Vec<String> = Vec::new();
    let mut prefs_format_override: Option<HookPrefsMode> = None;
    let mut event_override: Option<String> = None;
    let mut explicit_state: Option<AgentRunState> = None;
    let mut cwd_override: Option<PathBuf> = None;
    let mut title_override: Option<String> = None;
    let mut positional: Option<String> = None;

    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(None);
        } else if arg == "--id" {
            id = next_utf8(&mut args, "--id")?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--id=")) {
            id = v.to_owned();
        } else if arg == "--name" {
            name = next_utf8(&mut args, "--name")?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--name=")) {
            name = v.to_owned();
        } else if arg == "--version" {
            version = Some(next_utf8(&mut args, "--version")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--version=")) {
            version = Some(v.to_owned());
        } else if arg == "--hook-mode" {
            hook_mode = next_utf8(&mut args, "--hook-mode")?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--hook-mode=")) {
            hook_mode = v.to_owned();
        } else if arg == "--prefs-mode" {
            prefs_mode_override = Some(next_utf8(&mut args, "--prefs-mode")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--prefs-mode=")) {
            prefs_mode_override = Some(v.to_owned());
        } else if arg == "--skill-path" {
            skill_path = Some(next_utf8(&mut args, "--skill-path")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--skill-path=")) {
            skill_path = Some(v.to_owned());
        } else if arg == "--hook-path" {
            hook_path = Some(next_utf8(&mut args, "--hook-path")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--hook-path=")) {
            hook_path = Some(v.to_owned());
        } else if arg == "--resume-cmd" {
            resume_cmd = validate_resume_cmd(&next_utf8(&mut args, "--resume-cmd")?)?;
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--resume-cmd=")) {
            resume_cmd = validate_resume_cmd(v)?;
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
        } else if arg == "--prefs-format" || arg == "--format" {
            let raw = next_utf8(&mut args, "--prefs-format")?;
            prefs_format_override = Some(HookPrefsMode::parse(&raw)?);
        } else if let Some(v) = arg.to_str().and_then(|s| {
            s.strip_prefix("--prefs-format=")
                .or_else(|| s.strip_prefix("--format="))
        }) {
            prefs_format_override = Some(HookPrefsMode::parse(v)?);
        } else if arg == "--event" {
            event_override = Some(next_utf8(&mut args, "--event")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--event=")) {
            event_override = Some(v.to_owned());
        } else if arg == "--state" {
            let raw = next_utf8(&mut args, "--state")?;
            explicit_state = Some(AgentRunState::parse(&raw).ok_or_else(|| {
                invalid_input(&format!(
                    "unknown --state '{raw}' (expected idle|working|blocked|done)"
                ))
            })?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--state=")) {
            explicit_state = Some(AgentRunState::parse(v).ok_or_else(|| {
                invalid_input(&format!(
                    "unknown --state '{v}' (expected idle|working|blocked|done)"
                ))
            })?);
        } else if arg == "--cwd" {
            cwd_override = Some(
                args.next()
                    .map(PathBuf::from)
                    .ok_or_else(|| invalid_input("--cwd requires DIR"))?,
            );
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--cwd=")) {
            cwd_override = Some(PathBuf::from(v));
        } else if arg == "--title" {
            title_override = Some(next_utf8(&mut args, "--title")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--title=")) {
            title_override = Some(v.to_owned());
        } else if arg.to_string_lossy().starts_with('-') {
            return Err(invalid_input(&format!(
                "unexpected option: {arg:?}\n{USAGE}"
            )));
        } else if let Some(s) = arg.to_str() {
            positional = Some(s.to_owned());
        }
    }

    if name.trim().is_empty() && id.trim().is_empty() {
        return Err(invalid_input(&format!(
            "--id or --name is required\n{USAGE}"
        )));
    }
    if name.trim().is_empty() {
        name = id.clone();
    }
    if id.trim().is_empty() {
        id = slugify_id(&name);
    }
    if slugify_id(&id).is_empty() {
        return Err(invalid_input(
            "agent --id must contain alphanumeric characters",
        ));
    }

    let prefs_format = prefs_format_override.unwrap_or(match phase {
        HookPhase::Turn => HookPrefsMode::Format(PrefsHookFormat::Auto),
        HookPhase::Start | HookPhase::Stop | HookPhase::End => HookPrefsMode::None,
    });
    let prefs_mode = prefs_mode_override.unwrap_or_else(|| match prefs_format {
        HookPrefsMode::Format(_) => "hook-inject".to_owned(),
        HookPrefsMode::None => "skill-read".to_owned(),
    });

    Ok(Some(HookArgs {
        phase,
        id,
        name,
        version,
        hook_mode,
        prefs_mode,
        skill_path,
        hook_path,
        resume_cmd,
        capabilities,
        prefs_format,
        event_override,
        explicit_state,
        cwd_override,
        title_override,
        positional,
    }))
}

/// Executes `retty hook <phase> ...` with explicit `(socket, session_id, raw_input)` instead of
/// reading process-global environment variables or stdin. Used by integration contract tests to
/// drive the real Agent CLI -> Daemon edge deterministically without cross-test env contention.
pub fn execute_cli_args(
    args: impl IntoIterator<Item = OsString>,
    socket: Option<&Path>,
    session_id: Option<SessionId>,
    raw_input: Option<&str>,
) -> io::Result<String> {
    let Some(parsed) = parse_args(args.into_iter())? else {
        return Ok(USAGE.to_owned());
    };
    Ok(execute_hook(&parsed, socket, session_id, raw_input))
}

/// Core side-effect executor: always fails open and returns the exact stdout string to print.
pub(crate) fn execute_hook(
    args: &HookArgs,
    socket: Option<&Path>,
    session_id: Option<SessionId>,
    raw_input: Option<&str>,
) -> String {
    let (Some(sock), Some(sid)) = (socket, session_id) else {
        return args.empty_output();
    };

    let payload_val = raw_input
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());

    match plan_from_payload(args, payload_val.as_ref()) {
        HookPlan::NoOp => args.empty_output(),
        HookPlan::EmitPrefsOnly { format } => emit_prefs(args, sock, format, payload_val.as_ref()),
        HookPlan::EnsureRegistration {
            conversation_id,
            if_unbound,
            run_state,
            emit_prefs: maybe_prefs,
        } => {
            let payload_obj = payload_val.as_ref().and_then(Value::as_object);
            let payload_resume = payload_obj.and_then(extract_resume_cmd);
            let payload_cwd = payload_obj.and_then(extract_hook_cwd);
            let payload_env = payload_obj.and_then(extract_hook_env);
            let _ = execute_ensure(
                args,
                sock,
                sid,
                conversation_id,
                if_unbound,
                run_state,
                payload_resume,
                payload_cwd,
                payload_env,
            );
            match maybe_prefs {
                Some(format) => emit_prefs(args, sock, format, payload_val.as_ref()),
                None => args.empty_output(),
            }
        }
        HookPlan::CaptureAndUpdateState {
            conversation_id,
            explicit_state,
        } => {
            let _ = execute_stop(args, sock, sid, conversation_id, explicit_state, raw_input);
            "{}".to_owned()
        }
        HookPlan::ReleaseBinding { conversation_id } => {
            let _ = execute_end(args, sock, sid, conversation_id);
            "{}".to_owned()
        }
    }
}

fn emit_prefs(
    args: &HookArgs,
    socket: &Path,
    format: PrefsHookFormat,
    payload_val: Option<&Value>,
) -> String {
    let prefs = load_live_prefs(Some(socket));
    format_prefs_hook_output(&prefs, format, args.event_override.as_deref(), payload_val)
}

#[allow(clippy::too_many_arguments)]
fn execute_ensure(
    args: &HookArgs,
    socket: &Path,
    sid: SessionId,
    conversation_id: Option<String>,
    if_unbound: bool,
    run_state: AgentRunState,
    payload_resume: Option<String>,
    payload_cwd: Option<String>,
    payload_env: Option<std::collections::BTreeMap<String, String>>,
) -> io::Result<()> {
    let mut client = Client::connect(socket)?;
    let info = client.hello()?;
    if !info.supports_session_agents() {
        return Ok(());
    }
    let slug = args.effective_slug();
    let existing_list = client.agents().unwrap_or_default();
    let same_pty = existing_list
        .iter()
        .find(|a| a.session_id == Some(sid) && a.id == slug && a.fail_count() == 0);

    // Never downgrade an active named conversation binding to anonymous PTY-only when an
    // intermediate event (e.g. a permission/state hook) omits `conversation_id`.
    let effective_conv = match conversation_id {
        Some(conv) if info.supports_conversations() => Some(conv),
        Some(_) => None,
        None => same_pty.and_then(|a| a.agent_session_id.clone()),
    };

    // Preserve verified checks and static metadata already registered for this same PTY.
    let checks = same_pty.map(|a| a.checks.clone()).unwrap_or_default();
    let version = args
        .version
        .clone()
        .or_else(|| same_pty.and_then(|a| a.version.clone()));
    let skill_path = args
        .skill_path
        .clone()
        .or_else(|| same_pty.and_then(|a| a.skill_path.clone()));
    let hook_path = args
        .hook_path
        .clone()
        .or_else(|| same_pty.and_then(|a| a.hook_path.clone()));
    let resume_cmd = args
        .resume_cmd
        .clone()
        .or(payload_resume)
        .or_else(|| same_pty.and_then(|a| a.resume_cmd.clone()));
    let cwd = args
        .cwd_override
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .or(payload_cwd)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .or_else(|| same_pty.and_then(|a| a.cwd.clone()));
    let runtime_env = crate::freeze::capture_current_runtime_env(payload_env.as_ref())
        .or_else(|| same_pty.and_then(|a| a.runtime_env.clone()));
    let capabilities = if !args.capabilities.is_empty() {
        args.capabilities.clone()
    } else if let Some(prev) = same_pty
        && !prev.capabilities.is_empty()
    {
        prev.capabilities.clone()
    } else if effective_conv.is_some() {
        vec![
            "capture".into(),
            "prefs".into(),
            "conversation-binding".into(),
        ]
    } else {
        vec!["capture".into(), "prefs".into()]
    };

    let profile = AgentProfile {
        id: slug,
        name: args.name.clone(),
        version,
        session_id: Some(sid),
        agent_session_id: effective_conv,
        binding_id: None,
        hook_mode: args.hook_mode.clone(),
        prefs_mode: args.prefs_mode.clone(),
        skill_path,
        hook_path,
        capabilities,
        checks,
        run_state: Some(run_state),
        resume_cmd,
        cwd,
        runtime_env,
        updated_at: now_secs(),
    }
    .sanitize_and_validate()?;

    let _ = register_session_with_guard(&mut client, profile, true, if_unbound)?;
    Ok(())
}

fn execute_stop(
    args: &HookArgs,
    socket: &Path,
    sid: SessionId,
    conversation_id: Option<String>,
    explicit_state: Option<AgentRunState>,
    raw_input: Option<&str>,
) -> io::Result<()> {
    let mut client = Client::connect(socket)?;
    let info = client.hello()?;
    let slug = args.effective_slug();

    let (binding_id, matched_profile) = if let Some(thread) = conversation_id.as_deref() {
        if !info.supports_conversations() {
            return Ok(());
        }
        let matched = client.agents()?.into_iter().find(|a| {
            a.session_id == Some(sid)
                && a.id == slug
                && a.agent_session_id.as_deref() == Some(thread)
                && a.fail_count() == 0
        });
        let Some(profile) = matched else {
            // Unregistered, subagent, or superseded conversation: refuse to capture or mutate.
            return Ok(());
        };
        let Some(bid) = profile.binding_id else {
            return Ok(());
        };
        (Some(bid), Some(profile))
    } else {
        // Nameless Stop event (PTY-only harness or `retty verify` synthetic probe):
        // capture unbound and only update `run_state` if this PTY is itself PTY-only.
        let matched = if info.supports_agents() {
            client.agents().ok().and_then(|list| {
                list.into_iter().find(|a| {
                    a.session_id == Some(sid)
                        && a.id == slug
                        && a.agent_session_id.is_none()
                        && a.fail_count() == 0
                })
            })
        } else {
            None
        };
        (None, matched)
    };

    let mut captured_reply = false;
    if let Some(raw) = raw_input
        && let Some(extracted) = parse_hook_payload(raw)
    {
        let body = clamp_body(&extracted.body);
        if !body.trim().is_empty() {
            let prompt = extracted.prompt.as_deref().and_then(clamp_prompt);
            let title = match args.title_override.as_deref() {
                Some(t) if !t.trim().is_empty() => sanitize_title(t),
                _ => infer_capture_title(&body),
            };
            let base_dir = args
                .cwd_override
                .clone()
                .or(extracted.cwd)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            post_if_new(
                socket,
                title,
                Some(sid),
                binding_id,
                prompt,
                &body,
                &base_dir,
            )?;
            captured_reply = true;
        }
    }

    let next_state = explicit_state.unwrap_or(if captured_reply {
        AgentRunState::Done
    } else {
        AgentRunState::Idle
    });
    if let Some(mut profile) = matched_profile
        && profile.run_state != Some(next_state)
    {
        profile.run_state = Some(next_state);
        let _ = client.register_session_agent(profile, true);
    }
    Ok(())
}

fn execute_end(
    args: &HookArgs,
    socket: &Path,
    sid: SessionId,
    conversation_id: Option<String>,
) -> io::Result<()> {
    let mut client = Client::connect(socket)?;
    let info = client.hello()?;
    if !info.supports_session_agents() {
        return Ok(());
    }
    let slug = args.effective_slug();
    let matched = client.agents()?.into_iter().find(|a| {
        a.session_id == Some(sid) && a.id == slug && a.agent_session_id == conversation_id
    });
    if let Some(profile) = matched {
        let _ = client.unregister_binding(&slug, sid, profile.binding_id);
    }
    Ok(())
}

fn next_utf8(args: &mut impl Iterator<Item = OsString>, flag: &str) -> io::Result<String> {
    args.next()
        .and_then(|v| v.into_string().ok())
        .ok_or_else(|| invalid_input(&format!("{flag} requires UTF-8 text")))
}

fn invalid_input(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{CheckStatus, VerifyCheck};
    use crate::{CreateSpec, Size};
    use serde_json::json;

    fn obj(val: &Value) -> &serde_json::Map<String, Value> {
        val.as_object().unwrap()
    }

    #[test]
    fn parse_args_enforces_generic_contract_without_vendor_flags() {
        let turn = parse_args(
            [
                "turn",
                "--id",
                "my-agent",
                "--name",
                "My Agent",
                "--prefs-format",
                "additional-context",
            ]
            .map(OsString::from)
            .into_iter(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(turn.phase, HookPhase::Turn);
        assert_eq!(turn.id, "my-agent");
        assert_eq!(turn.name, "My Agent");
        assert_eq!(
            turn.prefs_format,
            HookPrefsMode::Format(PrefsHookFormat::AdditionalContext)
        );
        assert_eq!(turn.prefs_mode, "hook-inject");

        // `--id` alone derives `name`; `start` defaults to no prefs output.
        let start = parse_args(
            ["start", "--id", "generic-cli"]
                .map(OsString::from)
                .into_iter(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(start.phase, HookPhase::Start);
        assert_eq!(start.name, "generic-cli");
        assert_eq!(start.prefs_format, HookPrefsMode::None);
        assert_eq!(start.prefs_mode, "skill-read");

        // Missing both `--id` and `--name` fails fast.
        assert!(parse_args(["stop"].map(OsString::from).into_iter()).is_err());
        // Unknown state rejected cleanly.
        assert!(
            parse_args(
                ["turn", "--id", "x", "--state", "nonsense"]
                    .map(OsString::from)
                    .into_iter()
            )
            .is_err()
        );
    }

    #[test]
    fn pure_planner_matrix_covers_every_phase_and_guard() {
        let main_payload = json!({"conversation_id": "conv-main", "prompt": "Fix build"});
        let empty_start = json!({"conversation_id": "conv-new"});
        let sub_payload = json!({"conversation_id": "conv-sub", "is_subagent": true});
        let verify_payload =
            json!({"hookEventName": "SessionStart", "conversationId": "retty-verify"});
        let second_inv = json!({"conversationId": "conv-main", "invocationNum": 2});
        let blocked_payload = json!({"conversation_id": "conv-main", "needs_input": true});

        // 1. Subagent is ALWAYS a NoOp across all 4 phases.
        for phase in [
            HookPhase::Start,
            HookPhase::Turn,
            HookPhase::Stop,
            HookPhase::End,
        ] {
            assert_eq!(
                plan_hook_action(
                    phase,
                    HookPrefsMode::Format(PrefsHookFormat::Auto),
                    None,
                    Some(obj(&sub_payload)),
                    true,
                    false,
                ),
                HookPlan::NoOp,
                "subagent must be NoOp in phase {phase:?}"
            );
        }

        // 2. `retty-verify` probe NEVER mutates daemon state; emits prefs only when configured.
        assert_eq!(
            plan_hook_action(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::InjectSteps),
                None,
                Some(obj(&verify_payload)),
                false,
                false,
            ),
            HookPlan::EmitPrefsOnly {
                format: PrefsHookFormat::InjectSteps
            }
        );
        assert_eq!(
            plan_hook_action(
                HookPhase::Start,
                HookPrefsMode::None,
                None,
                Some(obj(&verify_payload)),
                false,
                false,
            ),
            HookPlan::NoOp
        );
        assert_eq!(
            plan_hook_action(
                HookPhase::Stop,
                HookPrefsMode::None,
                None,
                Some(obj(&verify_payload)),
                false,
                false,
            ),
            HookPlan::NoOp
        );

        // 3. `Start` without explicit user input sets `if_unbound = true`.
        assert_eq!(
            plan_hook_action(
                HookPhase::Start,
                HookPrefsMode::None,
                None,
                Some(obj(&empty_start)),
                false,
                false,
            ),
            HookPlan::EnsureRegistration {
                conversation_id: Some("conv-new".into()),
                if_unbound: true,
                run_state: AgentRunState::Idle,
                emit_prefs: None,
            }
        );

        // 4. `Start` WITH explicit user input allows explicit takeover (`if_unbound = false`).
        assert_eq!(
            plan_hook_action(
                HookPhase::Start,
                HookPrefsMode::Format(PrefsHookFormat::AdditionalContext),
                None,
                Some(obj(&main_payload)),
                false,
                true,
            ),
            HookPlan::EnsureRegistration {
                conversation_id: Some("conv-main".into()),
                if_unbound: false,
                run_state: AgentRunState::Idle,
                emit_prefs: Some(PrefsHookFormat::AdditionalContext),
            }
        );

        // 5. `Turn` ensures with `if_unbound = false` + `Working`, debounces `invocationNum > 0`,
        //    and still honors explicit/payload `Blocked` state on `invocationNum > 0`.
        assert_eq!(
            plan_hook_action(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::Auto),
                None,
                Some(obj(&main_payload)),
                false,
                true,
            ),
            HookPlan::EnsureRegistration {
                conversation_id: Some("conv-main".into()),
                if_unbound: false,
                run_state: AgentRunState::Working,
                emit_prefs: Some(PrefsHookFormat::Auto),
            }
        );
        assert_eq!(
            plan_hook_action(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::Auto),
                None,
                Some(obj(&second_inv)),
                false,
                false,
            ),
            HookPlan::NoOp
        );
        assert_eq!(
            plan_hook_action(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::Auto),
                Some(AgentRunState::Blocked),
                Some(obj(&second_inv)),
                false,
                false,
            ),
            HookPlan::EnsureRegistration {
                conversation_id: Some("conv-main".into()),
                if_unbound: false,
                run_state: AgentRunState::Blocked,
                emit_prefs: None,
            }
        );

        // 6. `Stop` extracts payload `Blocked` state and threads `conversation_id`.
        assert_eq!(
            plan_hook_action(
                HookPhase::Stop,
                HookPrefsMode::None,
                None,
                Some(obj(&blocked_payload)),
                false,
                false,
            ),
            HookPlan::CaptureAndUpdateState {
                conversation_id: Some("conv-main".into()),
                explicit_state: Some(AgentRunState::Blocked),
            }
        );

        // 7. `End` produces `ReleaseBinding`.
        assert_eq!(
            plan_hook_action(
                HookPhase::End,
                HookPrefsMode::None,
                None,
                Some(obj(&main_payload)),
                false,
                false,
            ),
            HookPlan::ReleaseBinding {
                conversation_id: Some("conv-main".into()),
            }
        );
    }

    #[test]
    fn live_daemon_hook_lifecycle_enforces_binding_subagent_and_state_invariants() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let sock_bg = sock.clone();
        std::thread::spawn(move || {
            let _ = crate::run_blocking(&sock_bg);
        });
        let mut client = loop {
            if let Ok(c) = Client::connect(&sock) {
                break c;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        client.set_prefs("1. 结论先行\n2. 说人话").unwrap();

        let pty_a = client
            .create(CreateSpec {
                cwd: Some(dir.path().to_path_buf()),
                size: Size { rows: 24, cols: 80 },
                shell: Some(PathBuf::from("/bin/sh")),
                ..Default::default()
            })
            .unwrap()
            .id;

        let make_args = |phase: HookPhase, prefs_format: HookPrefsMode| HookArgs {
            phase,
            id: "demo-agent".into(),
            name: "Demo Agent".into(),
            version: Some("1.0".into()),
            hook_mode: "turn-end-hook".into(),
            prefs_mode: "hook-inject".into(),
            skill_path: None,
            hook_path: None,
            resume_cmd: None,
            capabilities: vec![
                "capture".into(),
                "prefs".into(),
                "conversation-binding".into(),
            ],
            prefs_format,
            event_override: None,
            explicit_state: None,
            cwd_override: Some(dir.path().to_path_buf()),
            title_override: None,
            positional: None,
        };

        // Outside Retty -> immediate fail-open `{}` with zero mutations.
        let outside = execute_hook(
            &make_args(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::Auto),
            ),
            None,
            None,
            Some(r#"{"conversation_id":"conv-main"}"#),
        );
        assert_eq!(outside, "{}");
        assert!(client.agents().unwrap().is_empty());

        // Pure terminal mode (`RETTY_AGENT_INTEGRATION=0`) short-circuits hook before reading stdin or RPC.
        let pure_gate = run_with_gate(
            &make_args(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::Auto),
            ),
            Some(&sock),
            Some(pty_a),
            false,
        );
        assert_eq!(pure_gate, "{}");
        assert!(client.agents().unwrap().is_empty());

        // Daemon PTY env isolation: `RETTY_AGENT_INTEGRATION=0` omits SKILL/PREFS and exports BASE_CAPABILITIES.
        let pty_pure = client
            .create(CreateSpec {
                cwd: Some(dir.path().to_path_buf()),
                size: Size { rows: 24, cols: 80 },
                shell: Some(PathBuf::from("/bin/sh")),
                env: vec![("RETTY_AGENT_INTEGRATION".into(), "0".into())],
                ..Default::default()
            })
            .unwrap()
            .id;
        client
            .input(
                pty_pure,
                b"printf 'SK=[%s] PR=[%s] SOCK=[%s] CAPS=[%s]\\n' \"$RETTY_SKILL\" \"$RETTY_PREFS\" \"$RETTY_SOCKET\" \"$RETTY_CAPABILITIES\"\r",
            )
            .unwrap();
        let pty_agent = client
            .create(CreateSpec {
                cwd: Some(dir.path().to_path_buf()),
                size: Size { rows: 24, cols: 80 },
                shell: Some(PathBuf::from("/bin/sh")),
                env: vec![("RETTY_AGENT_INTEGRATION".into(), "1".into())],
                ..Default::default()
            })
            .unwrap()
            .id;
        client
            .input(
                pty_agent,
                b"printf 'SK=[%s] PR=[%s] SOCK=[%s] CAPS=[%s]\\n' \"$RETTY_SKILL\" \"$RETTY_PREFS\" \"$RETTY_SOCKET\" \"$RETTY_CAPABILITIES\"\r",
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let pure_vt = client.snapshot(pty_pure, 0).unwrap().vt;
            let agent_vt = client.snapshot(pty_agent, 0).unwrap().vt;
            if pure_vt.contains("SK=[]") && agent_vt.contains("SKILL.md]") {
                assert!(pure_vt.contains("PR=[]"));
                assert!(!pure_vt.contains("SOCK=[]"));
                assert!(pure_vt.contains(&format!("CAPS=[{}]", crate::skill::BASE_CAPABILITIES)));
                assert!(agent_vt.contains("PREFS.md]"));
                assert!(agent_vt.contains(&format!("CAPS=[{}]", crate::skill::CAPABILITIES)));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "env isolation mismatch:\npure={pure_vt}\nagent={agent_vt}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        // Seed verified checks on PTY A (simulating setup `retty register --verify-json`) so we
        // verify hook transitions preserve checks and binding_id.
        client
            .register_session_agent(
                AgentProfile {
                    id: "demo-agent".into(),
                    name: "Demo Agent".into(),
                    version: Some("1.0".into()),
                    session_id: Some(pty_a),
                    agent_session_id: None,
                    binding_id: None,
                    hook_mode: "turn-end-hook".into(),
                    prefs_mode: "hook-inject".into(),
                    skill_path: None,
                    hook_path: None,
                    capabilities: vec!["capture".into()],
                    checks: vec![VerifyCheck {
                        name: "hook_capture_in_retty".into(),
                        status: CheckStatus::Pass,
                        detail: "ok".into(),
                        fix_hint: None,
                    }],
                    run_state: None,
                    resume_cmd: None,
                    cwd: None,
                    runtime_env: None,
                    updated_at: 1,
                },
                false,
            )
            .unwrap();

        // 1. `hook start` binds `conv-main` with `Idle`, mints `binding_id`, preserves verified checks.
        let start_out = execute_hook(
            &make_args(HookPhase::Start, HookPrefsMode::None),
            Some(&sock),
            Some(pty_a),
            Some(r#"{"conversation_id":"conv-main"}"#),
        );
        assert_eq!(start_out, "{}");
        let agents = client.agents().unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].agent_session_id.as_deref(), Some("conv-main"));
        assert_eq!(agents[0].run_state, Some(AgentRunState::Idle));
        assert_eq!(agents[0].checks.len(), 1);
        let main_bid = agents[0].binding_id.expect("daemon must mint binding_id");

        // 2. Unverified subagent `hook start` (missing transcript) MUST NOT hijack `conv-main`.
        let sub_start = execute_hook(
            &make_args(HookPhase::Start, HookPrefsMode::None),
            Some(&sock),
            Some(pty_a),
            Some(r#"{"conversation_id":"conv-sub-unverified"}"#),
        );
        assert_eq!(sub_start, "{}");
        let agents = client.agents().unwrap();
        assert_eq!(agents[0].agent_session_id.as_deref(), Some("conv-main"));
        assert_eq!(agents[0].binding_id, Some(main_bid));

        // 3. Explicit canonical subagent `hook turn` MUST NOT hijack or emit Reply Preferences.
        let sub_turn_payload = json!({
            "hookEventName": "PreInvocation",
            "invocationNum": 0,
            "conversationId": "conv-sub-2",
            "parentConversationId": "conv-main",
            "is_subagent": true,
        })
        .to_string();
        let sub_turn_out = execute_hook(
            &make_args(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::InjectSteps),
            ),
            Some(&sock),
            Some(pty_a),
            Some(&sub_turn_payload),
        );
        assert_eq!(sub_turn_out, "{}");
        let agents = client.agents().unwrap();
        assert_eq!(agents[0].agent_session_id.as_deref(), Some("conv-main"));
        assert_eq!(agents[0].run_state, Some(AgentRunState::Idle));
        assert_eq!(agents[0].binding_id, Some(main_bid));

        // 4. `retty verify` prefs probe on `hook turn` returns formatted prefs JSON without
        //    mutating `conv-main` or changing `run_state`.
        let verify_out = execute_hook(
            &make_args(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::InjectSteps),
            ),
            Some(&sock),
            Some(pty_a),
            Some(r#"{"hookEventName":"SessionStart","conversationId":"retty-verify"}"#),
        );
        let verify_json: Value = serde_json::from_str(&verify_out).unwrap();
        assert!(
            verify_json["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap()
                .contains("结论先行")
        );
        assert_eq!(
            client.agents().unwrap()[0].run_state,
            Some(AgentRunState::Idle)
        );

        // 5. Real main `hook turn` transitions `Idle -> Working`, preserves exact `binding_id`
        //    and verified checks, and injects live `PREFS`.
        let turn_out = execute_hook(
            &make_args(
                HookPhase::Turn,
                HookPrefsMode::Format(PrefsHookFormat::AdditionalContext),
            ),
            Some(&sock),
            Some(pty_a),
            Some(
                r#"{"hook_event_name":"UserPromptSubmit","conversation_id":"conv-main","prompt":"Check status"}"#,
            ),
        );
        let turn_json: Value = serde_json::from_str(&turn_out).unwrap();
        assert!(
            turn_json["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("说人话")
        );
        let agents = client.agents().unwrap();
        assert_eq!(agents[0].run_state, Some(AgentRunState::Working));
        assert_eq!(agents[0].binding_id, Some(main_bid));
        assert_eq!(agents[0].checks.len(), 1);

        // 6. Mid-turn `hook turn --state blocked` without `conversation_id` MUST NOT downgrade
        //    `conv-main` to PTY-only; transitions `Working -> Blocked` preserving `binding_id`.
        let mut blocked_args = make_args(HookPhase::Turn, HookPrefsMode::None);
        blocked_args.explicit_state = Some(AgentRunState::Blocked);
        assert_eq!(
            execute_hook(&blocked_args, Some(&sock), Some(pty_a), Some("{}")),
            "{}"
        );
        let agents = client.agents().unwrap();
        assert_eq!(agents[0].agent_session_id.as_deref(), Some("conv-main"));
        assert_eq!(agents[0].run_state, Some(AgentRunState::Blocked));
        assert_eq!(agents[0].binding_id, Some(main_bid));

        // 7. Synthetic nameless `retty verify` `Stop` probe captures unbound (`conversation_key: None`)
        //    and NEVER mutates `conv-main`'s `run_state`!
        let probe_stop = json!({
            "hook_event_name": "Stop",
            "type": "agent-turn-complete",
            "last_assistant_message": "## Probe\n\nMarker 123",
        })
        .to_string();
        assert_eq!(
            execute_hook(
                &make_args(HookPhase::Stop, HookPrefsMode::None),
                Some(&sock),
                Some(pty_a),
                Some(&probe_stop),
            ),
            "{}"
        );
        let notes = client.notes().unwrap();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].conversation_key.is_none());
        assert_eq!(
            client.agents().unwrap()[0].run_state,
            Some(AgentRunState::Blocked)
        );

        // 8. Subagent or unregistered thread `hook stop` MUST NOT write a note or change state.
        let rogue_stop =
            r#"{"conversation_id":"conv-rogue","last_assistant_message":"Rogue reply"}"#;
        assert_eq!(
            execute_hook(
                &make_args(HookPhase::Stop, HookPrefsMode::None),
                Some(&sock),
                Some(pty_a),
                Some(rogue_stop),
            ),
            "{}"
        );
        assert_eq!(client.notes().unwrap().len(), 1);
        assert_eq!(
            client.agents().unwrap()[0].run_state,
            Some(AgentRunState::Blocked)
        );

        // 9. Authorized `conv-main` `hook stop` resolves daemon `binding_id`, captures bound note
        //    with `conversation_key`, deduplicates repeat fire, and transitions `Blocked -> Done`.
        let main_stop = json!({
            "conversation_id": "conv-main",
            "last_user_input": "Check status",
            "last_assistant_message": "## Status\n\nAll systems green.",
        })
        .to_string();
        for _ in 0..2 {
            assert_eq!(
                execute_hook(
                    &make_args(HookPhase::Stop, HookPrefsMode::None),
                    Some(&sock),
                    Some(pty_a),
                    Some(&main_stop),
                ),
                "{}"
            );
        }
        let expected_key = client.agents().unwrap()[0].conversation_key();
        let notes = client.notes().unwrap();
        assert_eq!(notes.len(), 2, "duplicate stop must deduplicate");
        assert!(
            notes.iter().any(
                |n| n.conversation_key == expected_key && n.body.contains("All systems green.")
            )
        );
        assert_eq!(
            client.agents().unwrap()[0].run_state,
            Some(AgentRunState::Done)
        );
        assert_eq!(client.agents().unwrap()[0].binding_id, Some(main_bid));

        // 10. Canceled `Stop` does not post a note and transitions `Working -> Idle`.
        execute_hook(
            &make_args(HookPhase::Turn, HookPrefsMode::None),
            Some(&sock),
            Some(pty_a),
            Some(r#"{"conversation_id":"conv-main"}"#),
        );
        assert_eq!(
            client.agents().unwrap()[0].run_state,
            Some(AgentRunState::Working)
        );
        execute_hook(
            &make_args(HookPhase::Stop, HookPrefsMode::None),
            Some(&sock),
            Some(pty_a),
            Some(
                r#"{"conversation_id":"conv-main","terminationReason":"USER_CANCELED","last_assistant_message":"Aborted"}"#,
            ),
        );
        assert_eq!(client.notes().unwrap().len(), 2);
        assert_eq!(
            client.agents().unwrap()[0].run_state,
            Some(AgentRunState::Idle)
        );

        // 11. Self-healing on `hook turn` if binding was removed/displaced, including canonical `resumeCommand`.
        client
            .unregister_binding("demo-agent", pty_a, Some(main_bid))
            .unwrap();
        assert!(client.agents().unwrap().is_empty());
        execute_hook(
            &make_args(HookPhase::Turn, HookPrefsMode::None),
            Some(&sock),
            Some(pty_a),
            Some(
                r#"{"conversation_id":"conv-main","resumeCommand":"demo-agent --resume conv-main"}"#,
            ),
        );
        let healed = client.agents().unwrap();
        assert_eq!(healed.len(), 1);
        assert_eq!(healed[0].agent_session_id.as_deref(), Some("conv-main"));
        assert_eq!(healed[0].run_state, Some(AgentRunState::Working));
        assert_eq!(
            healed[0].resume_cmd.as_deref(),
            Some("demo-agent --resume conv-main")
        );
        assert_ne!(
            healed[0].binding_id,
            Some(main_bid),
            "re-binding after deletion mints a fresh daemon binding_id"
        );

        // Subsequent turn with malformed control-char `resume_cmd` fails open and preserves prior valid command,
        // while capturing payload `cwd` + sanitized `env` (redacting secret keys).
        let mut no_cwd_args = make_args(HookPhase::Turn, HookPrefsMode::None);
        no_cwd_args.cwd_override = None;
        execute_hook(
            &no_cwd_args,
            Some(&sock),
            Some(pty_a),
            Some(
                "{\"conversation_id\":\"conv-main\",\"cwd\":\"/srv/hook-proj\",\"env\":{\"MY_STAGE\":\"canary\",\"MY_SECRET_TOKEN\":\"nope\"},\"resume_cmd\":\"bad\\ncmd\"}",
            ),
        );
        let updated = &client.agents().unwrap()[0];
        assert_eq!(
            updated.resume_cmd.as_deref(),
            Some("demo-agent --resume conv-main")
        );
        assert_eq!(updated.cwd.as_deref(), Some("/srv/hook-proj"));
        let env = updated
            .runtime_env
            .as_ref()
            .expect("hook payload env should be captured");
        assert_eq!(env.vars.get("MY_STAGE").map(String::as_str), Some("canary"));
        assert!(!env.vars.contains_key("MY_SECRET_TOKEN"));
        assert!(env.redacted_count >= 1);

        // Also cover `--resume-cmd` / `--resume-cmd=` CLI parsing paths.
        let p1 = parse_args(
            ["turn", "--id", "demo", "--resume-cmd", "demo --resume 1"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(p1.resume_cmd.as_deref(), Some("demo --resume 1"));
        let p2 = parse_args(
            ["turn", "--id=demo", "--resume-cmd=demo --resume 2"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(p2.resume_cmd.as_deref(), Some("demo --resume 2"));

        // 12. Superseded conversation `hook end` MUST NOT delete the active `conv-main` binding;
        //     matching `conv-main` `hook end` cleanly deletes it.
        execute_hook(
            &make_args(HookPhase::End, HookPrefsMode::None),
            Some(&sock),
            Some(pty_a),
            Some(r#"{"conversation_id":"conv-stale"}"#),
        );
        assert_eq!(client.agents().unwrap().len(), 1);
        execute_hook(
            &make_args(HookPhase::End, HookPrefsMode::None),
            Some(&sock),
            Some(pty_a),
            Some(r#"{"conversation_id":"conv-main"}"#),
        );
        assert!(client.agents().unwrap().is_empty());

        let _ = client.shutdown(true);
    }
}
