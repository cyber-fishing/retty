//! Embedded, version-bound Retty Skill document (`retty skill`).
//!
//! Advertises only Retty's stateless terminal companion capabilities:
//! - `retty send` / `inbox` (file delivery)
//! - `retty view` (stateless Canvas Artifact viewer: Markdown, code, tables, math, Mermaid, images)
//! - `retty peers` / `retty exec` (cross-machine mesh)

use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Crate version bound directly to Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Canonical upstream repository URL bound into `SKILL.md` frontmatter.
pub const REPOSITORY: &str = "https://github.com/isitlive/retty";

/// Stateless capabilities advertised in `RETTY_CAPABILITIES`.
pub const CAPABILITIES: &str = "send,inbox,view,peers,exec";

/// Embedded runtime `SKILL.md` kept in strict lockstep with `VERSION` and `PROTOCOL_VERSION`.
pub const SKILL_MD: &str = concat!(
    r#"---
name: retty
description: Retty terminal workspace protocol (`TERM_PROGRAM=Retty` or `RETTY_SOCKET` set). Stateless file delivery (`retty send`/`inbox`), Canvas Artifact viewing (`retty view`), and cross-machine mesh (`retty peers`/`exec`). Skip completely outside Retty.
version: "#,
    env!("CARGO_PKG_VERSION"),
    r#"
retty_version: ="#,
    env!("CARGO_PKG_VERSION"),
    r#"
protocol: 19
repository: https://github.com/isitlive/retty
---

# Retty Terminal Companion

Active **only** when `TERM_PROGRAM=Retty`, `RETTY_SOCKET`, or `RETTY_CLI` is set. Use `"${RETTY_CLI:-retty}"`. All commands are stateless—no hooks, registration, or config edits required.

## Canvas Artifact Viewer (`retty view`)

Display Markdown, tables, LaTeX math, Mermaid diagrams, code files, or images directly beside the active terminal (no browser or web server needed):

- Push a file: `"${RETTY_CLI:-retty}" view path/to/plan.md` (local relative images are bundled automatically; code files are auto-fenced with language syntax; standalone image files render inline).
- Push stdin: `cat report.md | "${RETTY_CLI:-retty}" view --title "Report"`
- Target a specific terminal: automatic inside Retty via `$RETTY_SESSION_ID`, or pass `--session UUID`.

## File Delivery (`retty send` / `inbox`)

- Send files to desktop inbox: `"${RETTY_CLI:-retty}" send [--json] -- FILE...`
- Send directly to a peer: `"${RETTY_CLI:-retty}" send --to NODE [--json] -- FILE...`
- List received desktop files: `"${RETTY_CLI:-retty}" inbox [--json]`

## Cross-Machine Mesh (`retty peers` / `exec`)

- Discover online peers: `"${RETTY_CLI:-retty}" peers [--json]`
- Run a command on a peer without SSH: `"${RETTY_CLI:-retty}" exec NODE [--cwd DIR] [--timeout SECS] [--json] -- CMD [ARGS...]`

## Diagnostics

- Inspect current environment and daemon status: `"${RETTY_CLI:-retty}" context [--json]`
- Print this guide or metadata: `"${RETTY_CLI:-retty}" skill [--json]`
"#,
);

/// Deterministic SHA-256 hex digest of [`SKILL_MD`].
pub fn skill_sha256() -> String {
    let digest = Sha256::digest(SKILL_MD.as_bytes());
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Writes `SKILL.md` atomically next to `socket` (`<dir>/SKILL.md`) so `$RETTY_SKILL` stays current.
pub fn sync_skill_file(socket: &Path) -> io::Result<PathBuf> {
    let parent = socket.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let target = parent.join("SKILL.md");
    if let Ok(existing) = fs::read_to_string(&target)
        && existing == SKILL_MD
    {
        return Ok(target);
    }
    let tmp = parent.join(format!("SKILL.md.{}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(SKILL_MD.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, &target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_md_binds_version_protocol_and_stateless_commands() {
        assert!(SKILL_MD.contains(&format!("version: {VERSION}")));
        assert!(SKILL_MD.contains(&format!("retty_version: ={VERSION}")));
        assert!(SKILL_MD.contains(&format!("protocol: {}", crate::PROTOCOL_VERSION)));
        assert!(SKILL_MD.contains(&format!("repository: {REPOSITORY}")));
        assert!(SKILL_MD.contains("retty view"));
        assert!(SKILL_MD.contains("retty send"));
        assert!(!SKILL_MD.contains("retty hook"));
        assert!(!SKILL_MD.contains("retty register"));
        assert!(!SKILL_MD.contains("PREFS.md"));
        assert!(!SKILL_MD.contains("RETTY_AGENT_INTEGRATION"));
        assert!(CAPABILITIES.contains("view"));
        assert!(CAPABILITIES.contains("send"));
        assert!(!CAPABILITIES.contains("hook"));
        assert_eq!(skill_sha256().len(), 64);
    }

    #[test]
    fn sync_skill_file_writes_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let path = sync_skill_file(&sock).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), SKILL_MD);
        let again = sync_skill_file(&sock).unwrap();
        assert_eq!(again, path);
    }
}
