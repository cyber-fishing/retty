//! End-to-end Bootstrap diagnostic suite (`retty verify`).
//!
//! Runs real checks against the live Retty environment, daemon socket, Reply
//! Preferences channel, Scratchpad note + image bundling, turn-end auto-capture
//! hook (inside Retty + dedup + outside-Retty no-op), transcript parser, file
//! transfer, and mesh peers. Returns structured `{ ok, summary, checks }` JSON
//! with concrete `fix_hint` strings so any Agent can self-heal during bootstrap
//! and persist the final report via `retty register --verify-json`.

use crate::agents::{CheckStatus, VerifyCheck, load_live_prefs, resolve_optional_socket};
use crate::client::Client;
use crate::protocol::SessionId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Minimal valid 1×1 transparent PNG (67 bytes) for live image-bundling verification.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub ok: bool,
    pub passed: usize,
    pub warned: usize,
    pub failed: usize,
    pub skipped: usize,
    pub summary: String,
    pub checks: Vec<VerifyCheck>,
}

impl VerifyReport {
    pub fn from_checks(checks: Vec<VerifyCheck>) -> Self {
        let passed = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Pass)
            .count();
        let warned = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warn)
            .count();
        let failed = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Fail)
            .count();
        let skipped = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Skip)
            .count();
        let ok = failed == 0;
        let summary = format!(
            "{} ({passed} pass, {warned} warn, {failed} fail, {skipped} skip)",
            if ok { "PASS" } else { "FAIL" }
        );
        Self {
            session_id: None,
            ok,
            passed,
            warned,
            failed,
            skipped,
            summary,
            checks,
        }
    }
}

pub struct VerifyOptions {
    pub json: bool,
    pub hook_cmd: Option<String>,
    pub hook_argv_cmd: Option<String>,
    pub prefs_hook_cmd: Option<String>,
    pub transcript: Option<PathBuf>,
    pub skill_path: Option<PathBuf>,
    pub keep_note: bool,
    pub socket: Option<PathBuf>,
}

/// CLI entry point for `retty verify`.
pub fn run(
    mut args: impl Iterator<Item = OsString>,
    explicit_socket: Option<&Path>,
) -> io::Result<()> {
    let usage = "usage: retty verify [--json] [--skill-path PATH] [--hook-cmd CMD | --hook-argv-cmd CMD] [--prefs-hook-cmd CMD] [--transcript PATH] [--keep-note]";
    let mut json = false;
    let mut hook_cmd: Option<String> = None;
    let mut hook_argv_cmd: Option<String> = None;
    let mut prefs_hook_cmd: Option<String> = None;
    let mut transcript: Option<PathBuf> = None;
    let mut skill_path: Option<PathBuf> = None;
    let mut keep_note = false;

    while let Some(arg) = args.next() {
        if arg == "--json" {
            json = true;
        } else if arg == "--keep-note" {
            keep_note = true;
        } else if arg == "--hook-cmd" {
            hook_cmd = Some(next_utf8(&mut args, "--hook-cmd")?);
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--hook-cmd=")) {
            hook_cmd = Some(v.to_owned());
        } else if arg == "--hook-argv-cmd" {
            hook_argv_cmd = Some(next_utf8(&mut args, "--hook-argv-cmd")?);
        } else if let Some(v) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("--hook-argv-cmd="))
        {
            hook_argv_cmd = Some(v.to_owned());
        } else if arg == "--prefs-hook-cmd" {
            prefs_hook_cmd = Some(next_utf8(&mut args, "--prefs-hook-cmd")?);
        } else if let Some(v) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("--prefs-hook-cmd="))
        {
            prefs_hook_cmd = Some(v.to_owned());
        } else if arg == "--transcript" {
            transcript = Some(PathBuf::from(next_utf8(&mut args, "--transcript")?));
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--transcript=")) {
            transcript = Some(PathBuf::from(v));
        } else if arg == "--skill-path" {
            skill_path = Some(PathBuf::from(next_utf8(&mut args, "--skill-path")?));
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--skill-path=")) {
            skill_path = Some(PathBuf::from(v));
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unexpected argument: {arg:?}\n{usage}"),
            ));
        }
    }

    let report = execute(VerifyOptions {
        json,
        hook_cmd,
        hook_argv_cmd,
        prefs_hook_cmd,
        transcript,
        skill_path,
        keep_note,
        socket: resolve_optional_socket(explicit_socket),
    });

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("Retty Verify: {}", report.summary);
        for check in &report.checks {
            let tag = match check.status {
                CheckStatus::Pass => "PASS",
                CheckStatus::Warn => "WARN",
                CheckStatus::Fail => "FAIL",
                CheckStatus::Skip => "SKIP",
            };
            println!("  [{tag}] {:<24} {}", check.name, check.detail);
            if let Some(hint) = &check.fix_hint {
                println!("         fix: {hint}");
            }
        }
    }

    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

pub fn execute(opts: VerifyOptions) -> VerifyReport {
    let session_id: Option<SessionId> = std::env::var("RETTY_SESSION_ID")
        .ok()
        .and_then(|raw| raw.parse().ok());
    let mut checks = Vec::new();

    checks.push(check_env_contract(opts.socket.as_deref(), session_id));
    let (rpc_check, daemon_ok, supports_notes, supports_agents) =
        check_daemon_rpc(opts.socket.as_deref(), session_id);
    checks.push(rpc_check);

    checks.push(check_reply_prefs(
        opts.socket.as_deref(),
        daemon_ok && supports_agents,
        opts.prefs_hook_cmd.as_deref(),
    ));

    checks.push(check_note_delivery(
        opts.socket.as_deref(),
        daemon_ok && supports_notes,
        session_id,
        opts.keep_note,
    ));

    let hook_spec = opts
        .hook_cmd
        .as_deref()
        .map(|cmd| (cmd, false))
        .or_else(|| opts.hook_argv_cmd.as_deref().map(|cmd| (cmd, true)));

    checks.push(check_hook_capture_in_retty(
        opts.socket.as_deref(),
        daemon_ok && supports_notes,
        session_id,
        hook_spec,
    ));

    checks.push(check_hook_noop_outside_retty(
        opts.socket.as_deref(),
        daemon_ok && supports_notes,
        hook_spec,
    ));

    checks.push(check_skill_version(
        opts.skill_path.as_deref(),
        opts.socket.as_deref(),
        session_id,
        daemon_ok,
    ));

    checks.push(check_transcript(opts.transcript.as_deref()));
    checks.push(check_file_transfer(opts.socket.as_deref(), daemon_ok));
    checks.push(check_mesh_peers(opts.socket.as_deref(), daemon_ok));

    VerifyReport {
        session_id,
        ..VerifyReport::from_checks(checks)
    }
}

fn check_env_contract(socket: Option<&Path>, session_id: Option<SessionId>) -> VerifyCheck {
    if !crate::skill::agent_integration_enabled() {
        return VerifyCheck {
            name: "env_contract".into(),
            status: CheckStatus::Warn,
            detail:
                "Pure terminal mode active (RETTY_AGENT_INTEGRATION=0); Agent/Scratchpad env vars omitted"
                    .into(),
            fix_hint: Some(
                "Enable Settings -> Agent in Retty and open a fresh tab to verify Agent/Scratchpad integration."
                    .into(),
            ),
        };
    }
    let term_ok = std::env::var("TERM_PROGRAM").ok().as_deref() == Some("Retty");
    let cli_ok = std::env::var_os("RETTY_CLI")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .is_some_and(|p| p.is_file());
    let skill_ok = std::env::var_os("RETTY_SKILL")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .is_some_and(|p| p.is_file());
    let prefs_set = std::env::var_os("RETTY_PREFS").is_some_and(|v| !v.is_empty());

    let Some(sock) = socket else {
        return VerifyCheck {
            name: "env_contract".into(),
            status: CheckStatus::Fail,
            detail: "RETTY_SOCKET is not set".into(),
            fix_hint: Some(
                "Run inside a Retty terminal tab (or pass --socket PATH to verify a specific daemon)."
                    .into(),
            ),
        };
    };

    let mut missing = Vec::new();
    if !term_ok {
        missing.push("TERM_PROGRAM=Retty");
    }
    if !cli_ok {
        missing.push("RETTY_CLI");
    }
    if session_id.is_none() {
        missing.push("RETTY_SESSION_ID");
    }
    if !skill_ok {
        missing.push("RETTY_SKILL");
    }
    if !prefs_set {
        missing.push("RETTY_PREFS");
    }

    if missing.is_empty() {
        VerifyCheck {
            name: "env_contract".into(),
            status: CheckStatus::Pass,
            detail: format!("All Retty env vars present (socket={})", sock.display()),
            fix_hint: None,
        }
    } else {
        VerifyCheck {
            name: "env_contract".into(),
            status: CheckStatus::Warn,
            detail: format!(
                "Socket set ({}) but missing env: {}",
                sock.display(),
                missing.join(", ")
            ),
            fix_hint: Some(
                "Open a fresh tab or reconnect so the upgraded daemon exports all RETTY_* env vars."
                    .into(),
            ),
        }
    }
}

fn check_daemon_rpc(
    socket: Option<&Path>,
    session_id: Option<SessionId>,
) -> (VerifyCheck, bool, bool, bool) {
    let Some(sock) = socket else {
        return (
            VerifyCheck {
                name: "daemon_rpc".into(),
                status: CheckStatus::Fail,
                detail: "Cannot connect without RETTY_SOCKET".into(),
                fix_hint: Some("Ensure RETTY_SOCKET points to a running retty-daemon.".into()),
            },
            false,
            false,
            false,
        );
    };
    let mut client = match Client::connect(sock) {
        Ok(c) => c,
        Err(err) => {
            return (
                VerifyCheck {
                    name: "daemon_rpc".into(),
                    status: CheckStatus::Fail,
                    detail: format!("Failed to connect to {}: {err}", sock.display()),
                    fix_hint: Some(
                        "Check that retty-daemon is running and the sandbox allows Unix socket access."
                            .into(),
                    ),
                },
                false,
                false,
                false,
            );
        }
    };
    let info = match client.hello() {
        Ok(info) => info,
        Err(err) => {
            return (
                VerifyCheck {
                    name: "daemon_rpc".into(),
                    status: CheckStatus::Fail,
                    detail: format!("Daemon handshake failed: {err}"),
                    fix_hint: Some("Restart or reconnect to refresh the Retty daemon.".into()),
                },
                false,
                false,
                false,
            );
        }
    };
    let mut live = false;
    let session_note = if let Some(sid) = session_id {
        live = client.list().ok().is_some_and(|list| {
            list.iter()
                .any(|s| s.id == sid && s.status == crate::Status::Running)
        });
        if live {
            format!(", session {sid} live")
        } else {
            format!(", session {sid} not in list")
        }
    } else {
        String::new()
    };
    let supports_notes = info.supports_notes();
    let supports_agents = info.supports_agents();
    let status = if !live || !info.supports_session_agents() {
        CheckStatus::Fail
    } else if supports_notes && supports_agents {
        CheckStatus::Pass
    } else {
        CheckStatus::Warn
    };
    let fix_hint = if !live {
        Some(
            "Verify from inside a running managed Retty terminal with its own RETTY_SESSION_ID."
                .into(),
        )
    } else if !info.supports_session_agents() {
        Some("Reconnect to a daemon with session registration (protocol 15 or later).".into())
    } else {
        None
    };
    (
        VerifyCheck {
            name: "daemon_rpc".into(),
            status,
            detail: format!(
                "Connected ({} · protocol {}{})",
                crate::short_build_id(&info.build),
                info.protocol,
                session_note
            ),
            fix_hint,
        },
        true,
        supports_notes,
        supports_agents,
    )
}

fn check_reply_prefs(
    socket: Option<&Path>,
    rpc_ready: bool,
    prefs_hook_cmd: Option<&str>,
) -> VerifyCheck {
    let prefs = if rpc_ready {
        load_live_prefs(socket)
    } else {
        load_live_prefs(None)
    };

    if let Some(cmd) = prefs_hook_cmd {
        let sample_in = r#"{"hookEventName":"SessionStart","hook_event_name":"SessionStart","conversationId":"retty-verify"}"#;
        let in_retty = run_shell_hook(cmd, Some(sample_in.as_bytes()), None, false);
        match in_retty {
            Ok((0, stdout, stderr, _)) => {
                let trimmed = stdout.trim();
                let valid_out = if prefs.trim().is_empty() {
                    trimmed.is_empty() || trimmed == "{}"
                } else if trimmed.starts_with('{') {
                    serde_json::from_str::<Value>(trimmed).is_ok()
                } else {
                    !trimmed.is_empty()
                };
                if !valid_out {
                    return VerifyCheck {
                        name: "reply_prefs".into(),
                        status: CheckStatus::Fail,
                        detail: format!(
                            "Prefs hook output invalid (stdout={trimmed:?}, stderr={})",
                            stderr.trim()
                        ),
                        fix_hint: Some(
                            "Use `[ -n \"$RETTY_SOCKET\" ] && [ -x \"$RETTY_CLI\" ] && \"$RETTY_CLI\" prefs --hook || printf '{}\\n'`."
                                .into(),
                        ),
                    };
                }
            }
            Ok((code, _stdout, stderr, _)) => {
                return VerifyCheck {
                    name: "reply_prefs".into(),
                    status: CheckStatus::Fail,
                    detail: format!("Prefs hook exited {code}: {}", stderr.trim()),
                    fix_hint: Some(
                        "Ensure the prefs hook always exits 0 and falls back to `printf '{}\\n'`."
                            .into(),
                    ),
                };
            }
            Err(err) => {
                return VerifyCheck {
                    name: "reply_prefs".into(),
                    status: CheckStatus::Fail,
                    detail: format!("Failed to spawn prefs hook: {err}"),
                    fix_hint: Some("Verify shell command quoting and executable path.".into()),
                };
            }
        }

        // Also test outside-Retty safety.
        match run_shell_hook(cmd, Some(sample_in.as_bytes()), None, true) {
            Ok((0, stdout, _, elapsed))
                if elapsed < Duration::from_millis(1000)
                    && (stdout.trim().is_empty() || stdout.trim() == "{}") =>
            {
                return VerifyCheck {
                    name: "reply_prefs".into(),
                    status: CheckStatus::Pass,
                    detail: format!(
                        "Prefs hook verified in Retty + outside-Retty no-op ({} ms, {} B live prefs)",
                        elapsed.as_millis(),
                        prefs.len()
                    ),
                    fix_hint: None,
                };
            }
            Ok((code, stdout, stderr, _)) => {
                return VerifyCheck {
                    name: "reply_prefs".into(),
                    status: CheckStatus::Fail,
                    detail: format!(
                        "Prefs hook unsafe outside Retty (exit={code}, stdout={:?}, stderr={})",
                        stdout.trim(),
                        stderr.trim()
                    ),
                    fix_hint: Some(
                        "Guard with `[ -n \"$RETTY_SOCKET\" ] && [ -x \"$RETTY_CLI\" ] && ... || printf '{}\\n'`."
                            .into(),
                    ),
                };
            }
            Err(err) => {
                return VerifyCheck {
                    name: "reply_prefs".into(),
                    status: CheckStatus::Fail,
                    detail: format!("Failed to run prefs hook outside Retty: {err}"),
                    fix_hint: Some("Check shell syntax of --prefs-hook-cmd.".into()),
                };
            }
        }
    }

    if !rpc_ready {
        return VerifyCheck {
            name: "reply_prefs".into(),
            status: CheckStatus::Warn,
            detail: "Daemon does not expose protocol v14 prefs RPC yet".into(),
            fix_hint: Some("Upgrade retty-daemon to enable live Settings -> PREFS.md sync.".into()),
        };
    }

    let detail = if prefs.trim().is_empty() {
        "Live prefs channel ready (currently empty; edits in Retty Settings sync automatically)"
            .into()
    } else {
        format!(
            "Live prefs synced ({} B; readable via `$RETTY_PREFS` or `retty prefs --hook`)",
            prefs.len()
        )
    };
    VerifyCheck {
        name: "reply_prefs".into(),
        status: CheckStatus::Pass,
        detail,
        fix_hint: None,
    }
}

fn check_note_delivery(
    socket: Option<&Path>,
    ready: bool,
    session_id: Option<SessionId>,
    keep_note: bool,
) -> VerifyCheck {
    let (Some(sock), true) = (socket, ready) else {
        return VerifyCheck {
            name: "note_delivery".into(),
            status: CheckStatus::Skip,
            detail: "Skipped (daemon notes RPC unavailable)".into(),
            fix_hint: None,
        };
    };

    let tmp = match tempfile::tempdir() {
        Ok(d) => d,
        Err(err) => {
            return VerifyCheck {
                name: "note_delivery".into(),
                status: CheckStatus::Fail,
                detail: format!("Failed to create temp dir: {err}"),
                fix_hint: Some("Check temporary directory write permissions.".into()),
            };
        }
    };
    let png_path = tmp.path().join("verify.png");
    if let Err(err) = fs::write(&png_path, TINY_PNG) {
        return VerifyCheck {
            name: "note_delivery".into(),
            status: CheckStatus::Fail,
            detail: format!("Failed to stage test PNG: {err}"),
            fix_hint: Some("Check temporary directory write permissions.".into()),
        };
    }

    let body = "# Retty Bootstrap Verified\n\n\
        Markdown, LaTeX ($E = mc^2$), Mermaid, and bundled image round-trip verified.\n\n\
        ![verify](./verify.png)\n";
    let (mut bundled, warnings) = crate::cli::bundle_note_images(body, tmp.path());
    if bundled.len() != 1 {
        return VerifyCheck {
            name: "note_delivery".into(),
            status: CheckStatus::Fail,
            detail: format!("Image bundler failed: warnings={warnings:?}"),
            fix_hint: Some("Ensure temporary files are regular non-symlink PNGs.".into()),
        };
    }

    let posted = match Client::post_note(
        sock,
        "Retty Bootstrap Verified".into(),
        session_id,
        body,
        &mut bundled,
    ) {
        Ok(note) => note,
        Err(err) => {
            return VerifyCheck {
                name: "note_delivery".into(),
                status: CheckStatus::Fail,
                detail: format!("post_note failed: {err}"),
                fix_hint: Some(
                    "Verify daemon socket permissions and protocol version >= 13.".into(),
                ),
            };
        }
    };

    let verify_result = (|| -> io::Result<()> {
        let mut client = Client::connect(sock)?;
        let notes = client.notes()?;
        let found = notes
            .iter()
            .find(|n| n.id == posted.id)
            .ok_or_else(|| io::Error::other("posted note missing from daemon list"))?;
        if found.session_id != session_id {
            return Err(io::Error::other("posted note session_id mismatch"));
        }
        let img = found
            .images
            .first()
            .ok_or_else(|| io::Error::other("bundled image missing from stored note"))?;
        let fetched = Client::fetch_note_image(sock, found.id, &img.sha256, img.bytes)?;
        if fetched.as_slice() != TINY_PNG {
            return Err(io::Error::other(
                "fetched image bytes differ from uploaded PNG",
            ));
        }
        if !keep_note {
            client.delete_note(found.id)?;
        }
        Ok(())
    })();

    match verify_result {
        Ok(()) => VerifyCheck {
            name: "note_delivery".into(),
            status: CheckStatus::Pass,
            detail: format!(
                "Note + bundled PNG + SHA-256 round-trip verified{}",
                if keep_note {
                    " (kept in Scratchpad)"
                } else {
                    ""
                }
            ),
            fix_hint: None,
        },
        Err(err) => VerifyCheck {
            name: "note_delivery".into(),
            status: CheckStatus::Fail,
            detail: format!("Note round-trip failed: {err}"),
            fix_hint: Some("Check daemon note storage directory permissions (~/.retty).".into()),
        },
    }
}

fn check_hook_capture_in_retty(
    socket: Option<&Path>,
    ready: bool,
    session_id: Option<SessionId>,
    hook_spec: Option<(&str, bool)>,
) -> VerifyCheck {
    let Some((cmd, pass_as_argv)) = hook_spec else {
        return VerifyCheck {
            name: "hook_capture_in_retty".into(),
            status: CheckStatus::Skip,
            detail: "No --hook-cmd or --hook-argv-cmd supplied (using manual `retty note` fallback)"
                .into(),
            fix_hint: Some(
                "Pass --hook-cmd '...' (or --hook-argv-cmd '...' for Codex notify) to test turn-end auto-capture."
                    .into(),
            ),
        };
    };
    let (Some(sock), true) = (socket, ready) else {
        return VerifyCheck {
            name: "hook_capture_in_retty".into(),
            status: CheckStatus::Skip,
            detail: "Skipped (daemon unavailable)".into(),
            fix_hint: None,
        };
    };

    let marker = format!("retty-verify-{}", uuid::Uuid::new_v4());
    let payload = serde_json::json!({
        "hook_event_name": "Stop",
        "type": "agent-turn-complete",
        "last_assistant_message": format!("## Retty Hook Probe\n\nMarker `{marker}`"),
    })
    .to_string();

    for attempt in 1..=2 {
        let res = if pass_as_argv {
            run_shell_hook(cmd, None, Some(&payload), false)
        } else {
            run_shell_hook(cmd, Some(payload.as_bytes()), None, false)
        };
        match res {
            Ok((0, stdout, stderr, _)) => {
                let trimmed = stdout.trim();
                let ok_json = trimmed == "{}"
                    || serde_json::from_str::<Value>(trimmed)
                        .ok()
                        .and_then(|v| v.as_object().map(|o| o.is_empty()))
                        .unwrap_or(false);
                if !ok_json {
                    return VerifyCheck {
                        name: "hook_capture_in_retty".into(),
                        status: CheckStatus::Fail,
                        detail: format!(
                            "Hook run #{attempt} printed non-`{{}}` stdout: {trimmed:?} (stderr={})",
                            stderr.trim()
                        ),
                        fix_hint: Some(
                            "Ensure the hook prints ONLY `{}` on stdout so strict hook parsers (Antigravity/Claude) accept it."
                                .into(),
                        ),
                    };
                }
            }
            Ok((code, _stdout, stderr, _)) => {
                return VerifyCheck {
                    name: "hook_capture_in_retty".into(),
                    status: CheckStatus::Fail,
                    detail: format!("Hook run #{attempt} exited {code}: {}", stderr.trim()),
                    fix_hint: Some(
                        "Wrap the command with `|| printf '{}\\n'` and ensure `$RETTY_CLI` is executable."
                            .into(),
                    ),
                };
            }
            Err(err) => {
                return VerifyCheck {
                    name: "hook_capture_in_retty".into(),
                    status: CheckStatus::Fail,
                    detail: format!("Failed to spawn hook command: {err}"),
                    fix_hint: Some("Check shell quoting in your hook command.".into()),
                };
            }
        }
    }

    let mut client = match Client::connect(sock) {
        Ok(c) => c,
        Err(err) => {
            return VerifyCheck {
                name: "hook_capture_in_retty".into(),
                status: CheckStatus::Fail,
                detail: format!("Failed to reconnect after hook test: {err}"),
                fix_hint: None,
            };
        }
    };
    let notes = client.notes().unwrap_or_default();
    let matched: Vec<_> = notes.iter().filter(|n| n.body.contains(&marker)).collect();
    let matched_count = matched.len();
    let session_ok = matched.iter().all(|n| n.session_id == session_id);
    for note in &matched {
        let _ = client.delete_note(note.id);
    }

    if matched_count == 0 {
        return VerifyCheck {
            name: "hook_capture_in_retty".into(),
            status: CheckStatus::Fail,
            detail: "Hook exited 0 with `{}` but no note arrived in daemon".into(),
            fix_hint: Some(
                "Ensure your hook forwards stdin (or `\"$@\"` for argv hooks) to `\"$RETTY_CLI\" capture` and that `RETTY_SOCKET` & `RETTY_CLI` are visible to the hook."
                    .into(),
            ),
        };
    }
    if matched_count > 1 {
        return VerifyCheck {
            name: "hook_capture_in_retty".into(),
            status: CheckStatus::Warn,
            detail: format!(
                "Hook delivered note, but posted {matched_count} duplicates on repeat fire"
            ),
            fix_hint: Some(
                "Upgrade retty-daemon so `retty capture` deduplicates identical replies.".into(),
            ),
        };
    }
    if !session_ok {
        return VerifyCheck {
            name: "hook_capture_in_retty".into(),
            status: CheckStatus::Warn,
            detail: "Hook delivered note, but RETTY_SESSION_ID did not match current session"
                .into(),
            fix_hint: Some(
                "Ensure the hook inherits RETTY_SESSION_ID from the terminal environment.".into(),
            ),
        };
    }

    VerifyCheck {
        name: "hook_capture_in_retty".into(),
        status: CheckStatus::Pass,
        detail: "Live capture + strict `{}` stdout + idempotent deduplication verified".into(),
        fix_hint: None,
    }
}

fn check_hook_noop_outside_retty(
    socket: Option<&Path>,
    ready: bool,
    hook_spec: Option<(&str, bool)>,
) -> VerifyCheck {
    let Some((cmd, pass_as_argv)) = hook_spec else {
        return VerifyCheck {
            name: "hook_noop_outside_retty".into(),
            status: CheckStatus::Skip,
            detail: "Skipped (no hook command supplied)".into(),
            fix_hint: None,
        };
    };

    let marker = format!("retty-outside-{}", uuid::Uuid::new_v4());
    let payload = serde_json::json!({
        "hook_event_name": "Stop",
        "last_assistant_message": format!("Should never post: {marker}"),
    })
    .to_string();

    let res = if pass_as_argv {
        run_shell_hook(cmd, None, Some(&payload), true)
    } else {
        run_shell_hook(cmd, Some(payload.as_bytes()), None, true)
    };
    let (code, stdout, stderr, elapsed) = match res {
        Ok(tuple) => tuple,
        Err(err) => {
            return VerifyCheck {
                name: "hook_noop_outside_retty".into(),
                status: CheckStatus::Fail,
                detail: format!("Failed to spawn hook outside Retty: {err}"),
                fix_hint: Some("Check shell quoting in your hook command.".into()),
            };
        }
    };

    if ready
        && let Some(sock) = socket
        && let Ok(mut client) = Client::connect(sock)
        && let Ok(notes) = client.notes()
    {
        let leaked: Vec<_> = notes.iter().filter(|n| n.body.contains(&marker)).collect();
        if !leaked.is_empty() {
            for note in leaked {
                let _ = client.delete_note(note.id);
            }
            return VerifyCheck {
                name: "hook_noop_outside_retty".into(),
                status: CheckStatus::Fail,
                detail: "Hook still posted a note when RETTY_SOCKET was unset".into(),
                fix_hint: Some(
                    "Guard with `[ -n \"$RETTY_SOCKET\" ] && [ -x \"$RETTY_CLI\" ] && \"$RETTY_CLI\" capture || printf '{}\\n'`."
                        .into(),
                ),
            };
        }
    }

    let trimmed = stdout.trim();
    if code != 0 || (trimmed != "{}" && !trimmed.is_empty()) {
        return VerifyCheck {
            name: "hook_noop_outside_retty".into(),
            status: CheckStatus::Fail,
            detail: format!(
                "Outside-Retty run failed (exit={code}, stdout={trimmed:?}, stderr={})",
                stderr.trim()
            ),
            fix_hint: Some(
                "Use `[ -n \"$RETTY_SOCKET\" ] && [ -x \"$RETTY_CLI\" ] && \"$RETTY_CLI\" capture || printf '{}\\n'`."
                    .into(),
            ),
        };
    }

    VerifyCheck {
        name: "hook_noop_outside_retty".into(),
        status: CheckStatus::Pass,
        detail: format!(
            "Clean no-op outside Retty (exit 0, `{{}}`, {} ms)",
            elapsed.as_millis()
        ),
        fix_hint: None,
    }
}

fn expand_tilde(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty())
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

fn frontmatter_version(markdown: &str) -> Option<String> {
    let mut lines = markdown.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if let Some(val) = trimmed.strip_prefix("version:") {
            let clean = val.trim().trim_matches('"').trim_matches('\'');
            if !clean.is_empty() {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn check_skill_version(
    explicit_path: Option<&Path>,
    socket: Option<&Path>,
    session_id: Option<SessionId>,
    daemon_ok: bool,
) -> VerifyCheck {
    let resolved = explicit_path.map(expand_tilde).or_else(|| {
        let (Some(sock), true, Some(sid)) = (socket, daemon_ok, session_id) else {
            return None;
        };
        let mut client = Client::connect(sock).ok()?;
        let agents = client.agents().ok()?;
        agents
            .into_iter()
            .find(|a| a.session_id == Some(sid))
            .and_then(|a| a.skill_path)
            .map(|p| expand_tilde(Path::new(&p)))
    });
    let Some(path) = resolved else {
        return VerifyCheck {
            name: "skill_version".into(),
            status: CheckStatus::Skip,
            detail: "Skipped (pass --skill-path PATH or register skill_path to check parity)"
                .into(),
            fix_hint: None,
        };
    };
    let display = path.display().to_string();
    let expected = crate::skill::VERSION;
    let refresh_hint = format!(
        "Sync the current Retty v{expected} skill: cp \"$RETTY_SKILL\" \"{display}\" || \"$RETTY_CLI\" skill > \"{display}\""
    );
    let Ok(bytes) = fs::read(&path) else {
        return VerifyCheck {
            name: "skill_version".into(),
            status: CheckStatus::Warn,
            detail: format!("Installed SKILL.md not readable at {display}"),
            fix_hint: Some(refresh_hint),
        };
    };
    let actual_hash = sha256_hex(&bytes);
    let expected_hash = crate::skill::skill_sha256();
    if actual_hash == expected_hash {
        return VerifyCheck {
            name: "skill_version".into(),
            status: CheckStatus::Pass,
            detail: format!("Installed SKILL.md matches Retty v{expected} ({display})"),
            fix_hint: None,
        };
    }
    let found_ver = std::str::from_utf8(&bytes)
        .ok()
        .and_then(frontmatter_version)
        .unwrap_or_else(|| "unversioned".into());
    VerifyCheck {
        name: "skill_version".into(),
        status: CheckStatus::Warn,
        detail: format!(
            "Installed SKILL.md drift at {display}: found {found_ver} ({}), expected v{expected} ({})",
            &actual_hash[..8],
            &expected_hash[..8]
        ),
        fix_hint: Some(refresh_hint),
    }
}

fn check_transcript(path: Option<&Path>) -> VerifyCheck {
    let Some(path) = path else {
        return VerifyCheck {
            name: "hook_transcript".into(),
            status: CheckStatus::Skip,
            detail: "Skipped (no --transcript PATH supplied)".into(),
            fix_hint: None,
        };
    };

    if !path.is_file() {
        return VerifyCheck {
            name: "hook_transcript".into(),
            status: CheckStatus::Fail,
            detail: format!("Transcript file not found: {}", path.display()),
            fix_hint: Some("Pass the active session's real JSONL transcript path.".into()),
        };
    }

    if let Some(reply) = crate::capture::extract_from_transcript(path) {
        let title = crate::capture::infer_capture_title(&reply);
        return VerifyCheck {
            name: "hook_transcript".into(),
            status: CheckStatus::Pass,
            detail: format!(
                "Extracted {} B from transcript (title: \"{title}\")",
                reply.len()
            ),
            fix_hint: None,
        };
    }

    // Mid-turn check: during bootstrap, the latest entry is often USER_INPUT + active tool calls.
    if transcript_has_recognized_schema(path) {
        return VerifyCheck {
            name: "hook_transcript".into(),
            status: CheckStatus::Pass,
            detail:
                "Recognized JSONL transcript schema verified (currently mid-turn; user boundary active)"
                    .into(),
            fix_hint: None,
        };
    }

    VerifyCheck {
        name: "hook_transcript".into(),
        status: CheckStatus::Warn,
        detail: format!(
            "Transcript readable ({}) but no recognized assistant/user JSONL schema found",
            path.display()
        ),
        fix_hint: Some(
            "Inspect the transcript JSONL keys; if this harness uses a custom format, wrap extraction before piping `{ \"last_assistant_message\": ... }` to `retty capture`."
                .into(),
        ),
    }
}

fn transcript_has_recognized_schema(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > 256 * 1024 {
        let _ = file.seek(SeekFrom::Start(len - 256 * 1024));
    }
    let mut buf = Vec::new();
    if file.take(256 * 1024).read_to_end(&mut buf).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev().take(64) {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if matches!(
            obj.get("type").and_then(Value::as_str),
            Some("PLANNER_RESPONSE" | "USER_INPUT" | "assistant" | "user")
        ) || matches!(
            obj.get("role").and_then(Value::as_str),
            Some("assistant" | "model" | "user")
        ) {
            return true;
        }
    }
    false
}

fn check_file_transfer(socket: Option<&Path>, ready: bool) -> VerifyCheck {
    let (Some(sock), true) = (socket, ready) else {
        return VerifyCheck {
            name: "file_transfer".into(),
            status: CheckStatus::Skip,
            detail: "Skipped (daemon unavailable)".into(),
            fix_hint: None,
        };
    };
    let outbox = match Client::connect(sock).and_then(|mut c| c.outbox()) {
        Ok(items) => items.len(),
        Err(err) => {
            return VerifyCheck {
                name: "file_transfer".into(),
                status: CheckStatus::Fail,
                detail: format!("outbox RPC failed: {err}"),
                fix_hint: Some("Check daemon connection and ~/.retty permissions.".into()),
            };
        }
    };
    let inbox = crate::cache::inbox().map(|v| v.len()).unwrap_or(0);
    VerifyCheck {
        name: "file_transfer".into(),
        status: CheckStatus::Pass,
        detail: format!("send/inbox ready (outbox={outbox}, inbox={inbox})"),
        fix_hint: None,
    }
}

fn check_mesh_peers(socket: Option<&Path>, ready: bool) -> VerifyCheck {
    let (Some(sock), true) = (socket, ready) else {
        return VerifyCheck {
            name: "mesh_peers".into(),
            status: CheckStatus::Skip,
            detail: "Skipped (daemon unavailable)".into(),
            fix_hint: None,
        };
    };
    match Client::connect(sock).and_then(|mut c| c.mesh_peers()) {
        Ok(peers) if !peers.is_empty() => VerifyCheck {
            name: "mesh_peers".into(),
            status: CheckStatus::Pass,
            detail: format!("{} online daemon peer(s) reachable", peers.len()),
            fix_hint: None,
        },
        Ok(_) => VerifyCheck {
            name: "mesh_peers".into(),
            status: CheckStatus::Skip,
            detail: "No relay peers configured (standalone host)".into(),
            fix_hint: None,
        },
        Err(err) => VerifyCheck {
            name: "mesh_peers".into(),
            status: CheckStatus::Warn,
            detail: format!("mesh_peers query returned: {err}"),
            fix_hint: None,
        },
    }
}

fn run_shell_hook(
    cmd: &str,
    stdin_bytes: Option<&[u8]>,
    argv_arg: Option<&str>,
    strip_retty_env: bool,
) -> io::Result<(i32, String, String, Duration)> {
    let started = Instant::now();
    let mut proc = Command::new("/bin/sh");
    if let Some(arg) = argv_arg {
        // Wrap as `sh -c '<cmd>' _ <arg>` so `"$@"` inside the user's hook sees the payload.
        proc.arg("-c").arg(cmd).arg("_").arg(arg);
    } else {
        proc.arg("-c").arg(cmd);
    }
    if strip_retty_env {
        for key in [
            "RETTY_SOCKET",
            "RETTY_CLI",
            "RETTY_SESSION_ID",
            "RETTY_SKILL",
            "RETTY_PREFS",
            "RETTY_CAPABILITIES",
            "RETTY_AGENT_INTEGRATION",
            "TERM_PROGRAM",
        ] {
            proc.env_remove(key);
        }
    }
    proc.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    proc.stdout(Stdio::piped());
    proc.stderr(Stdio::piped());
    let mut child = proc.spawn()?;
    if let Some(bytes) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(bytes);
    }
    let output = child.wait_with_output()?;
    let code = output.status.code().unwrap_or(-1);
    Ok((
        code,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        started.elapsed(),
    ))
}

fn next_utf8(args: &mut impl Iterator<Item = OsString>, flag: &str) -> io::Result<String> {
    args.next()
        .and_then(|v| v.into_string().ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{flag} requires UTF-8 text"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_png_has_valid_png_signature() {
        assert_eq!(
            &TINY_PNG[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
        );
    }

    #[test]
    fn report_counts_statuses_and_ok_flag() {
        let ok_report = VerifyReport::from_checks(vec![
            VerifyCheck {
                name: "a".into(),
                status: CheckStatus::Pass,
                detail: "ok".into(),
                fix_hint: None,
            },
            VerifyCheck {
                name: "b".into(),
                status: CheckStatus::Warn,
                detail: "warn".into(),
                fix_hint: None,
            },
            VerifyCheck {
                name: "c".into(),
                status: CheckStatus::Skip,
                detail: "skip".into(),
                fix_hint: None,
            },
        ]);
        assert!(ok_report.ok);
        assert_eq!(
            (
                ok_report.passed,
                ok_report.warned,
                ok_report.failed,
                ok_report.skipped
            ),
            (1, 1, 0, 1)
        );

        let bad_report = VerifyReport::from_checks(vec![VerifyCheck {
            name: "a".into(),
            status: CheckStatus::Fail,
            detail: "broken".into(),
            fix_hint: Some("fix it".into()),
        }]);
        assert!(!bad_report.ok);
        assert_eq!(bad_report.failed, 1);
    }

    #[test]
    fn check_skill_version_detects_matching_drifted_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("SKILL.md");

        let missing = check_skill_version(Some(&path), None, None, false);
        assert_eq!(missing.status, CheckStatus::Warn);
        let hint = missing.fix_hint.unwrap();
        assert!(hint.contains("Retty") && hint.contains("RETTY_SKILL"));

        fs::write(&path, crate::skill::SKILL_MD).unwrap();
        let ok = check_skill_version(Some(&path), None, None, false);
        assert_eq!(ok.status, CheckStatus::Pass);
        assert!(ok.detail.contains(crate::skill::VERSION));

        fs::write(&path, "---\nname: retty\nversion: \"1.6.1\"\n---\nold\n").unwrap();
        let drifted = check_skill_version(Some(&path), None, None, false);
        assert_eq!(drifted.status, CheckStatus::Warn);
        assert!(drifted.detail.contains("1.6.1"));
        assert!(drifted.detail.contains(crate::skill::VERSION));
        assert!(drifted.fix_hint.unwrap().contains("SKILL.md"));
    }
}
