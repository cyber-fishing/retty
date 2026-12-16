//! Built-in Retty Agent Skill and environment contract.
//!
//! Retty never writes into third-party agent config directories. Instead, the
//! daemon keeps one authoritative `SKILL.md` inside its own runtime directory
//! (exposed via `RETTY_SKILL` and `retty skill`), and the user can ask any
//! running agent to configure itself according to its own current conventions.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Comma-separated capability tokens advertised in `RETTY_CAPABILITIES`.
pub const CAPABILITIES: &str = "note,note-images,math,mermaid,send,inbox,mesh";

/// Authoritative Retty Skill document kept in sync with the daemon binary.
pub const SKILL_MD: &str = r#"---
name: retty
description: >
  Terminal workspace protocol when running inside Retty (`TERM_PROGRAM=Retty` or
  `RETTY_SOCKET` is set). Use `retty note` to deliver structured Markdown, LaTeX
  math, Mermaid diagrams, and local/remote images to the desktop Scratchpad
  instead of dumping long prose into the terminal or hand-writing heavy HTML.
  Also covers `retty send`/`inbox` file delivery and `retty peers`/`exec` mesh.
---

# Retty Terminal Workspace Protocol

## 1. Environment Gate (Required First Check)

Activate this skill **only** when running inside a Retty terminal session:
- Check `TERM_PROGRAM=Retty` or a non-empty `RETTY_SOCKET` / `RETTY_CLI`.
- If neither is set (for example, inside VS Code, iTerm2, Ghostty, or plain SSH), **skip this skill completely** and behave normally.

Use `"$RETTY_CLI"` (or `retty` when on `PATH`) for all commands below. You can inspect your live session context anytime with:

```sh
"$RETTY_CLI" context --json
```

## 2. Capability Map

When inside Retty, you have three native workspace channels beyond raw terminal text:

1. **Markdown Scratchpad (`"$RETTY_CLI" note`)** — Native desktop reader/editor supporting:
   - Full GFM (headings, tables, task lists, blockquotes, links, 80-language syntax-highlighted code blocks, `diff` fences).
   - Native LaTeX math: inline `$...$` / `\(...\)`, display `$$...$$`, and ```` ```math ```` / ```` ```latex ```` blocks.
   - Embedded images (`![caption](./plot.png)` or absolute paths): `retty note` automatically validates and bundles referenced local/remote images (PNG, JPEG, WebP, GIF, SVG, etc.) across SSH to the desktop with click-to-zoom.
   - Native Mermaid diagrams (```` ```mermaid ````) and structured Note blocks (```` ```facts ````, ```` ```compare ````, ```` ```steps ````, ```` ```size ````, `> [!note]` callouts).
2. **File Inbox / Outbox (`"$RETTY_CLI" send`, `inbox`, `outbox`)** — Deliver downloadable artifacts (PDFs, CSVs, logs, archives, patches) straight to the user's desktop drawer instead of asking them to run `scp`. Files the user drops into the Scratchpad or terminal are already staged as readable local paths.
3. **Cross-Machine Mesh (`"$RETTY_CLI" peers`, `exec`, `send --to`)** — Run commands or transfer files across other connected Retty daemon nodes without composing raw `ssh` invocations.

## 3. Presentation Tiers (Prefer Scratchpad Over Heavy HTML)

Choose the lightest channel that communicates clearly:

- **Tier 1 — Terminal only**: Short 1–3 line acknowledgments, clarifying questions, or terse command results. Do **not** spam the Scratchpad for trivial replies.
- **Tier 2 — Retty Scratchpad (`retty note`, default choice for substantive output)**:
  - Architecture or implementation plans, code reviews, debugging/root-cause reports, multi-option comparison tables, mathematical derivations, experiment plots/screenshots, diagrams, or any structured answer longer than ~15 lines.
  - Combine concise prose + LaTeX math + images + GFM tables/Mermaid in one Markdown note. **Do not write throwaway HTML pages just for layout or displaying charts/formulas.**
- **Tier 3 — Standalone HTML / Web UI (fallback only)**: Only when true custom interactivity is required (for example interactive sliders, live WebGL/Canvas prototypes, or multi-view web apps) that static Markdown + images + math cannot express.

## 4. Conciseness & Terminal Summary Discipline

- **Lead with the conclusion**, then concise evidence, tables, formulas, figures, and concrete next actions. Cut filler, repetition, and pleasantries.
- **Self-check before posting**: verify headings, table columns, LaTeX syntax, and that every referenced image path exists on disk.
- **Never duplicate the full note in the terminal**: after `"$RETTY_CLI" note` succeeds, print only **2–4 crisp lines** in the terminal stating that the full write-up is in the Retty Scratchpad, the headline conclusion, and any decision needed from the user.

## 5. Command Recipes

### Push a Markdown note (with math & auto-bundled images)

```sh
"$RETTY_CLI" note --title "Experiment Summary" <<'EOF'
## Conclusion
Loss converged 18% faster with cosine warm restarts ($\eta_{\min} = 10^{-5}$).

$$
\mathcal{L}(\theta) = \mathcal{L}_{\text{CE}}(\theta) + \lambda \|\theta\|_2^2
$$

![Training Curve](./plots/loss_curve.png)

| Run | Top-1 | Latency |
| --- | ----: | ------: |
| Baseline | 78.2% | 14.1 ms |
| Cosine | **81.6%** | **12.8 ms** |
EOF
```

### Push an existing Markdown file

```sh
"$RETTY_CLI" note --title "Design Review" --file ./docs/review.md
```

### Deliver downloadable artifacts to the desktop Inbox

```sh
"$RETTY_CLI" send -- ./report.pdf ./metrics.csv
"$RETTY_CLI" inbox --json
```

### Run commands or transfer files on peer servers

```sh
"$RETTY_CLI" peers --json
"$RETTY_CLI" exec gpu-2 --cwd /workspace -- nvidia-smi
"$RETTY_CLI" send --to gpu-2 -- ./checkpoint.pt
```
"#;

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
        assert!(SKILL_MD.contains("retty note"));
        assert!(SKILL_MD.contains("LaTeX"));
    }
}
