//! Ensures spawned Unix PTYs run with a valid UTF-8 locale and `termios` `IUTF8`.
//!
//! macOS `.app` bundles launched from Finder/Spotlight/Dock inherit no `LANG` or
//! `LC_CTYPE`, causing `/bin/zsh` to fall back to `C` locale and render UTF-8
//! CJK input as raw hex bytes (e.g. `<00e4><00b8><00ad>`). Likewise, macOS SSH
//! clients forwarding `LC_CTYPE=UTF-8` to Linux or minimal non-interactive SSH
//! daemon environments fall back to 7-bit ASCII unless repaired.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::process::Command;
use std::sync::OnceLock;

use nix::sys::termios::{InputFlags, SetArg, tcgetattr, tcsetattr};
use portable_pty::{CommandBuilder, MasterPty};

/// Minimal environment edits needed so a spawned shell resolves a valid UTF-8 locale.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalePatch {
    pub remove: Vec<&'static str>,
    pub set: Vec<(&'static str, String)>,
}

impl LocalePatch {
    pub fn apply_pty(&self, cmd: &mut CommandBuilder) {
        for key in &self.remove {
            cmd.env_remove(key);
        }
        for (key, value) in &self.set {
            cmd.env(key, value);
        }
    }

    pub fn apply_std(&self, cmd: &mut Command) {
        for key in &self.remove {
            cmd.env_remove(key);
        }
        for (key, value) in &self.set {
            cmd.env(key, value);
        }
    }
}

/// Applies UTF-8 locale repair to a `portable-pty` command before explicit user
/// environment overrides are applied.
pub fn apply_to_pty_command(
    cmd: &mut CommandBuilder,
    explicit: &[(String, String)],
    preferred_tags: &[String],
) {
    let patch = plan_utf8_locale(
        |key| std::env::var(key).ok(),
        explicit,
        preferred_tags,
        available_locales(),
        cfg!(target_os = "macos"),
    );
    patch.apply_pty(cmd);
}

/// Applies UTF-8 locale repair to a standard child process (such as the local
/// `retty --daemon` process launched from a macOS `.app` bundle).
pub fn apply_to_std_command(cmd: &mut Command, preferred_tags: &[String]) {
    let patch = plan_utf8_locale(
        |key| std::env::var(key).ok(),
        &[],
        preferred_tags,
        available_locales(),
        cfg!(target_os = "macos"),
    );
    patch.apply_std(cmd);
}

/// Enables the kernel TTY `IUTF8` input flag so canonical-mode Backspace erases
/// complete UTF-8 characters instead of single bytes.
pub fn enable_pty_utf8(master: &dyn MasterPty) {
    let Some(tty) = master.tty_name() else {
        return;
    };
    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK)
        .open(tty)
    else {
        return;
    };
    if let Ok(mut termios) = tcgetattr(&file) {
        termios.input_flags.insert(InputFlags::IUTF8);
        let _ = tcsetattr(&file, SetArg::TCSANOW, &termios);
    }
}

fn available_locales() -> &'static [String] {
    static LOCALES: OnceLock<Vec<String>> = OnceLock::new();
    LOCALES.get_or_init(|| {
        let Ok(output) = Command::new("locale").arg("-a").output() else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

fn canonical_charset(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn split_locale(raw: &str) -> (&str, Option<&str>, Option<&str>) {
    let (main, modifier) = match raw.split_once('@') {
        Some((m, md)) => (m, Some(md)),
        None => (raw, None),
    };
    match main.split_once('.') {
        Some((base, charset)) => (base, Some(charset), modifier),
        None => (main, None, modifier),
    }
}

fn canonical_key(raw: &str) -> (String, Option<String>, Option<String>) {
    let trimmed = raw.trim();
    let (base, charset, modifier) = split_locale(trimmed);
    let mod_norm = modifier.map(|m| m.to_ascii_lowercase());
    if charset.is_none() && canonical_charset(base) == "utf8" {
        // Standalone "UTF-8" (macOS LC_CTYPE) has no language/country base.
        return (String::new(), Some("utf8".to_owned()), mod_norm);
    }
    (
        base.to_ascii_lowercase(),
        charset.map(canonical_charset),
        mod_norm,
    )
}

fn is_utf8_name(raw: &str) -> bool {
    let (_, charset, _) = canonical_key(raw);
    charset.as_deref() == Some("utf8")
}

fn is_installed(candidate: &str, available: &[String]) -> bool {
    let target = canonical_key(candidate);
    available.iter().any(|entry| canonical_key(entry) == target)
}

fn is_valid_utf8(raw: &str, available: &[String], is_macos: bool) -> bool {
    let (base, charset, _) = canonical_key(raw);
    if charset.as_deref() != Some("utf8") {
        return false;
    }
    // Standalone "UTF-8" is a macOS/BSD LC_CTYPE extension; Linux glibc rejects it.
    if base.is_empty() && !is_macos {
        return false;
    }
    available.is_empty() || is_installed(raw, available)
}

fn has_explicit_locale(explicit: &[(String, String)]) -> bool {
    explicit
        .iter()
        .any(|(key, _)| matches!(key.as_str(), "LC_ALL" | "LC_CTYPE" | "LANG"))
}

/// Converts a BCP 47 language tag (e.g. `zh-Hans-CN`, `en-US`, `ja`) into
/// ordered POSIX `<lang>_<REGION>.UTF-8` candidates.
fn bcp47_to_posix_candidates(tag: &str) -> Vec<String> {
    let parts: Vec<&str> = tag
        .trim()
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .collect();
    let Some(first) = parts.first() else {
        return Vec::new();
    };
    let lang = first.to_ascii_lowercase();
    if lang.len() < 2 || lang.len() > 3 || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Vec::new();
    }
    let mut script: Option<String> = None;
    let mut region: Option<String> = None;
    for part in &parts[1..] {
        if part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()) && script.is_none() {
            script = Some(part.to_ascii_lowercase());
        } else if part.len() == 2
            && part.bytes().all(|b| b.is_ascii_alphabetic())
            && region.is_none()
        {
            region = Some(part.to_ascii_uppercase());
        }
    }
    let mut out = Vec::new();
    if let Some(region) = region {
        out.push(format!("{lang}_{region}.UTF-8"));
    }
    let fallbacks: &[&str] = match (lang.as_str(), script.as_deref()) {
        ("zh", Some("hant")) => &["TW", "HK", "CN"],
        ("zh", _) => &["CN", "SG", "TW"],
        ("en", _) => &["US"],
        ("ja", _) => &["JP"],
        ("ko", _) => &["KR"],
        _ => &[],
    };
    for r in fallbacks {
        let candidate = format!("{lang}_{r}.UTF-8");
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

fn pick_utf8_locale(
    inherited_values: &[Option<&str>],
    preferred_tags: &[String],
    available: &[String],
    is_macos: bool,
) -> String {
    let pick_if_installed = |candidate: &str| -> Option<String> {
        if available.is_empty() || is_installed(candidate, available) {
            Some(candidate.to_owned())
        } else {
            None
        }
    };

    // 1. Preserve the user's existing language/region base if it had one (e.g. zh_CN -> zh_CN.UTF-8).
    for value in inherited_values.iter().flatten() {
        let (base, _, _) = split_locale(value.trim());
        let lower = base.to_ascii_lowercase();
        if !base.is_empty() && !matches!(lower.as_str(), "c" | "posix" | "utf-8" | "utf8") {
            let upgraded = format!("{base}.UTF-8");
            if let Some(found) = pick_if_installed(&upgraded) {
                return found;
            }
        }
    }

    // 2. Match OS preferred languages (e.g. macOS NSLocale.preferredLanguages()).
    for tag in preferred_tags {
        for candidate in bcp47_to_posix_candidates(tag) {
            if let Some(found) = pick_if_installed(&candidate) {
                return found;
            }
        }
        if let Some(lang) = tag
            .split(['-', '_'])
            .next()
            .map(str::to_ascii_lowercase)
            .filter(|l| l.len() >= 2)
        {
            let prefix = format!("{lang}_");
            if let Some(entry) = available.iter().find(|entry| {
                is_utf8_name(entry) && entry.to_ascii_lowercase().starts_with(&prefix)
            }) {
                return normalize_utf8_spelling(entry);
            }
        }
    }

    // 3. Portable OS-appropriate defaults.
    let defaults: &[&str] = if is_macos {
        &["en_US.UTF-8", "UTF-8"]
    } else {
        &["C.UTF-8", "en_US.UTF-8"]
    };
    for candidate in defaults {
        if let Some(found) = pick_if_installed(candidate) {
            return found;
        }
    }

    // 4. Any installed UTF-8 locale on the host.
    if let Some(entry) = available.iter().find(|entry| is_utf8_name(entry)) {
        return normalize_utf8_spelling(entry);
    }

    if is_macos {
        "en_US.UTF-8".to_owned()
    } else {
        "C.UTF-8".to_owned()
    }
}

fn normalize_utf8_spelling(entry: &str) -> String {
    let (base, charset, modifier) = split_locale(entry.trim());
    if charset.is_none() && canonical_charset(base) == "utf8" {
        return "UTF-8".to_owned();
    }
    match (charset, modifier) {
        (Some(cs), Some(md)) if canonical_charset(cs) == "utf8" => {
            format!("{base}.UTF-8@{md}")
        }
        (Some(cs), None) if canonical_charset(cs) == "utf8" => format!("{base}.UTF-8"),
        _ => entry.trim().to_owned(),
    }
}

/// Computes the minimal environment changes required to guarantee a working
/// UTF-8 locale without overriding explicit workspace settings or valid UTF-8
/// environments.
pub fn plan_utf8_locale(
    inherited: impl Fn(&str) -> Option<String>,
    explicit: &[(String, String)],
    preferred_tags: &[String],
    available: &[String],
    is_macos: bool,
) -> LocalePatch {
    if has_explicit_locale(explicit) {
        return LocalePatch::default();
    }

    let lc_all = inherited("LC_ALL").filter(|v| !v.trim().is_empty());
    let lc_ctype = inherited("LC_CTYPE").filter(|v| !v.trim().is_empty());
    let lang = inherited("LANG").filter(|v| !v.trim().is_empty());

    let effective = lc_all
        .as_deref()
        .or(lc_ctype.as_deref())
        .or(lang.as_deref());
    if effective.is_some_and(|value| is_valid_utf8(value, available, is_macos)) {
        return LocalePatch::default();
    }

    let mut patch = LocalePatch::default();
    if lc_all
        .as_deref()
        .is_some_and(|value| !is_valid_utf8(value, available, is_macos))
    {
        patch.remove.push("LC_ALL");
    }

    let lang_valid = lang
        .as_deref()
        .is_some_and(|value| is_valid_utf8(value, available, is_macos));

    // If LANG is already valid UTF-8 and only LC_CTYPE/LC_ALL was broken
    // (e.g. macOS forwarding LC_CTYPE=UTF-8 over SSH to a Linux server with
    // LANG=en_US.UTF-8), removing the invalid override restores LANG cleanly.
    if lang_valid {
        if lc_ctype
            .as_deref()
            .is_some_and(|value| !is_valid_utf8(value, available, is_macos))
        {
            patch.remove.push("LC_CTYPE");
        }
        return patch;
    }

    let chosen = pick_utf8_locale(
        &[lc_all.as_deref(), lc_ctype.as_deref(), lang.as_deref()],
        preferred_tags,
        available,
        is_macos,
    );

    if chosen == "UTF-8" {
        // Standalone "UTF-8" on macOS is valid for LC_CTYPE, not full LANG.
        patch.set.push(("LC_CTYPE", chosen));
    } else {
        if lc_ctype
            .as_deref()
            .is_some_and(|value| !is_valid_utf8(value, available, is_macos))
        {
            patch.remove.push("LC_CTYPE");
        }
        patch.set.push(("LANG", chosen));
    }

    patch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn env_map<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn macos_app_without_locale_picks_preferred_utf8_lang() {
        let mac_locales = list(&["C", "POSIX", "UTF-8", "en_US.UTF-8", "zh_CN.UTF-8"]);
        let patch = plan_utf8_locale(
            env_map(&[]),
            &[],
            &list(&["zh-Hans-CN", "en-US"]),
            &mac_locales,
            true,
        );
        assert!(patch.remove.is_empty());
        assert_eq!(patch.set, vec![("LANG", "zh_CN.UTF-8".to_owned())]);

        let patch_en = plan_utf8_locale(env_map(&[]), &[], &list(&["en-US"]), &mac_locales, true);
        assert_eq!(patch_en.set, vec![("LANG", "en_US.UTF-8".to_owned())]);
    }

    #[test]
    fn linux_repairs_macos_forwarded_utf8_lc_ctype() {
        let linux_locales = list(&["C", "C.utf8", "POSIX", "en_US.utf8"]);

        // Server already has valid LANG=en_US.UTF-8; macOS SSH forwarded LC_CTYPE=UTF-8.
        let patch = plan_utf8_locale(
            env_map(&[("LANG", "en_US.UTF-8"), ("LC_CTYPE", "UTF-8")]),
            &[],
            &[],
            &linux_locales,
            false,
        );
        assert_eq!(patch.remove, vec!["LC_CTYPE"]);
        assert!(patch.set.is_empty());

        // Minimal non-interactive SSH environment with only LC_CTYPE=UTF-8 and no LANG.
        let patch_minimal = plan_utf8_locale(
            env_map(&[("LC_CTYPE", "UTF-8")]),
            &[],
            &[],
            &linux_locales,
            false,
        );
        assert_eq!(patch_minimal.remove, vec!["LC_CTYPE"]);
        assert_eq!(patch_minimal.set, vec![("LANG", "C.UTF-8".to_owned())]);
        // Even when `locale -a` is unavailable (e.g. minimal Linux container),
        // standalone macOS `LC_CTYPE=UTF-8` is still rejected and repaired.
        let patch_empty_avail =
            plan_utf8_locale(env_map(&[("LC_CTYPE", "UTF-8")]), &[], &[], &[], false);
        assert_eq!(patch_empty_avail.remove, vec!["LC_CTYPE"]);
        assert_eq!(patch_empty_avail.set, vec![("LANG", "C.UTF-8".to_owned())]);
    }

    #[test]
    fn repairs_c_locale_and_preserves_valid_or_explicit_overrides() {
        let linux_locales = list(&["C", "C.utf8", "POSIX", "zh_CN.utf8"]);

        // Inherited LC_ALL=C is cleared and replaced with C.UTF-8.
        let patch = plan_utf8_locale(env_map(&[("LC_ALL", "C")]), &[], &[], &linux_locales, false);
        assert_eq!(patch.remove, vec!["LC_ALL"]);
        assert_eq!(patch.set, vec![("LANG", "C.UTF-8".to_owned())]);

        // Valid inherited UTF-8 locale is left completely untouched.
        let unchanged = plan_utf8_locale(
            env_map(&[("LANG", "zh_CN.UTF-8")]),
            &[],
            &[],
            &linux_locales,
            false,
        );
        assert_eq!(unchanged, LocalePatch::default());

        // Explicit workspace override is never touched, even if set to C.
        let explicit = vec![("LC_ALL".to_owned(), "C".to_owned())];
        let respected = plan_utf8_locale(
            env_map(&[]),
            &explicit,
            &list(&["zh-Hans-CN"]),
            &linux_locales,
            true,
        );
        assert_eq!(respected, LocalePatch::default());
    }

    #[test]
    fn enables_iutf8_on_real_pty() {
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        enable_pty_utf8(&*pair.master);
        let termios = pair.master.get_termios().unwrap();
        assert!(
            termios.input_flags.contains(InputFlags::IUTF8),
            "expected IUTF8 on PTY termios input_flags"
        );
    }

    #[test]
    fn patched_child_command_resolves_utf8_charmap_even_from_broken_env() {
        // Simulate a process running under LC_ALL=C / LC_CTYPE=UTF-8 (Linux)
        // and verify LocalePatch::apply_std restores UTF-8 charmap in the child.
        let patch = plan_utf8_locale(
            env_map(&[("LC_ALL", "C"), ("LC_CTYPE", "UTF-8")]),
            &[],
            &[],
            available_locales(),
            cfg!(target_os = "macos"),
        );
        let mut cmd = Command::new("locale");
        cmd.arg("charmap")
            .env("LC_ALL", "C")
            .env("LC_CTYPE", "UTF-8")
            .env_remove("LANG");
        patch.apply_std(&mut cmd);
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "locale charmap failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "UTF-8");
    }
}
