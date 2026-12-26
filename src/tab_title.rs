//! Compact, lossless-at-rest titles for terminal tabs.
//!
//! This module only formats public session metadata. It never reads the screen,
//! shell history or input, and custom titles never pass through OSC heuristics.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path};

#[derive(Default)]
pub(crate) struct TabTitleCache {
    pub(crate) page_id: String,
    pub(crate) key: Vec<(usize, u64, u64)>,
    pub(crate) titles: HashMap<usize, String>,
}

#[derive(Clone, Copy)]
pub(crate) struct TitleInput<'a> {
    pub shell: &'a str,
    pub program: Option<&'a str>,
    pub cwd: &'a Path,
    pub home: &'a Path,
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub id: usize,
    pub custom: Option<String>,
    automatic: Automatic,
}

#[derive(Clone, Debug)]
struct Automatic {
    program: String,
    base: String,
    path: Vec<String>,
    qualifier: String,
}

fn clean(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_leading_indicator(ch: char) -> bool {
    matches!(
        ch,
        '\u{2800}'..='\u{28FF}' // Braille spinners (⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ etc.)
            | '\u{2300}'..='\u{23FF}' // Technical symbols (⏳ ⏱)
            | '\u{2500}'..='\u{27BF}' // Geometric shapes, misc symbols, dingbats (● ◐ ✦ ✳ ✓ ✗)
            | '\u{1F300}'..='\u{1FAFF}' // Emoji and pictographs
            | '\u{FE0E}'
            | '\u{FE0F}'
            | '\u{200D}'
    )
}

/// Strips leading spinner glyphs, status icons and symbol-only tokens (e.g.
/// `"⠇ agy"`, `"✳ Claude Code"`, `"⠋ Working"`) so decorative terminal title
/// indicators never become the tab's program name.
fn strip_decorative_prefix(title: &str) -> &str {
    let mut rest =
        title.trim_start_matches(|ch: char| ch.is_whitespace() || is_leading_indicator(ch));
    while let Some(word) = rest.split_whitespace().next() {
        if word.chars().any(char::is_alphanumeric) {
            break;
        }
        rest = rest[word.len()..].trim_start();
    }
    rest
}

fn shell_name(shell: &str) -> String {
    let shell = clean(shell);
    let mut words = shell.split_whitespace();
    let executable = words.next().unwrap_or("shell");
    let program = Path::new(executable)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(executable);
    if program.eq_ignore_ascii_case("ssh") {
        if let Some(destination) = shell.split_whitespace().last()
            && destination != executable
        {
            let host = destination
                .rsplit_once('@')
                .map_or(destination, |(_, host)| host);
            if !host.is_empty() {
                return format!("ssh {host}");
            }
        }
        return "ssh".into();
    }
    if program.is_empty() { "shell" } else { program }.into()
}

fn looks_like_context(title: &str, cwd: &Path, home: &Path) -> bool {
    let candidate = title.strip_prefix("Select ").unwrap_or(title);
    let after_label = candidate
        .split_once(": ")
        .map_or(candidate, |(_, rest)| rest.trim_start());
    for probe in [candidate, after_label] {
        let first = probe.split_whitespace().next().unwrap_or_default();
        if first.starts_with(['/', '~', '\\']) || first.contains(":\\") {
            return true;
        }
    }
    // The widespread `user@host: ~/directory` shell title identifies a place,
    // not the foreground program. Keep the host from the launch target instead.
    if title
        .split_once(':')
        .is_some_and(|(prefix, _)| prefix.contains('@'))
    {
        return true;
    }
    let cwd = cwd.display().to_string();
    let relative = cwd
        .strip_prefix(&home.display().to_string())
        .map(|path| format!("~{path}"))
        .unwrap_or_default();
    title == cwd || (!relative.is_empty() && title == relative)
}

fn path_parts(cwd: &Path, home: &Path) -> Vec<String> {
    let relative = cwd.strip_prefix(home).ok();
    let path = relative.unwrap_or(cwd);
    let mut parts = Vec::new();
    if relative.is_some() {
        parts.push("~".into());
    }
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                parts.push(prefix.as_os_str().to_string_lossy().into_owned())
            }
            Component::RootDir => parts.push("/".into()),
            Component::CurDir => {}
            Component::ParentDir => parts.push("..".into()),
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
        }
    }
    if parts.is_empty() {
        parts.push("~".into());
    }
    parts
}

fn join_path(parts: &[String]) -> String {
    if parts.first().is_some_and(|part| part == "/") {
        format!("/{}", parts[1..].join("/"))
    } else {
        parts.join("/")
    }
}

impl Automatic {
    fn new(input: TitleInput<'_>) -> Self {
        let shell = shell_name(input.shell);
        let title = input.program.map(clean).filter(|title| !title.is_empty());
        let basename = input
            .cwd
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && *name != "~")
            .map(clean);
        let program = title
            .as_deref()
            .filter(|title| !looks_like_context(title, input.cwd, input.home))
            .map(strip_decorative_prefix)
            .filter(|title| {
                !title.is_empty()
                    && !looks_like_context(title, input.cwd, input.home)
                    && basename.as_deref() != Some(*title)
            })
            .and_then(|title| title.split_whitespace().next())
            .map(|word| word.trim_end_matches(':'))
            .filter(|word| !word.is_empty() && word.chars().any(char::is_alphanumeric))
            .unwrap_or(&shell)
            .to_owned();
        let at_home = input.cwd == input.home || input.cwd == Path::new("~");
        let directory = (!at_home).then(|| {
            basename.unwrap_or_else(|| match input.cwd.components().next() {
                Some(Component::RootDir) => "/".into(),
                _ => input.cwd.display().to_string(),
            })
        });
        let base = match directory {
            Some(directory) if !directory.is_empty() && directory != program => {
                format!("{program} · {directory}")
            }
            Some(directory) if !directory.is_empty() => directory,
            _ => program.clone(),
        };
        Self {
            program,
            base,
            path: path_parts(input.cwd, input.home),
            qualifier: clean(input.shell),
        }
    }

    fn with_path_depth(&self, depth: usize) -> String {
        let count = depth.min(self.path.len());
        let path = join_path(&self.path[self.path.len() - count..]);
        if path.is_empty() || path == "~" && self.base == self.program {
            return self.base.clone();
        }
        format!("{} · {path}", self.program)
    }
}

pub(crate) fn entry(id: usize, input: TitleInput<'_>, custom: Option<&str>) -> Entry {
    Entry {
        id,
        custom: custom.map(clean).filter(|name| !name.is_empty()),
        automatic: Automatic::new(input),
    }
}

/// Resolves repeated automatic names with the shortest unique trailing path.
/// Deliberately identical custom names are left untouched: a manual name is
/// authoritative and is never rewritten to follow a background program.
pub(crate) fn titles(entries: &[Entry]) -> HashMap<usize, String> {
    let mut result: HashMap<usize, String> = entries
        .iter()
        .filter_map(|entry| Some((entry.id, entry.custom.clone()?)))
        .collect();
    let mut repeated: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry.custom.is_none() {
            repeated
                .entry(entry.automatic.base.as_str())
                .or_default()
                .push(index);
        }
    }
    for group in repeated.values() {
        let mut unresolved = Vec::new();
        if group.len() == 1 {
            let entry = &entries[group[0]];
            result.insert(entry.id, entry.automatic.base.clone());
            continue;
        }
        let max_depth = group
            .iter()
            .map(|&index| entries[index].automatic.path.len())
            .max()
            .unwrap_or(1);
        for &index in group {
            let automatic = &entries[index].automatic;
            let unique = (2..=max_depth).find(|&depth| {
                let candidate = automatic.with_path_depth(depth);
                group.iter().all(|&other| {
                    other == index || entries[other].automatic.with_path_depth(depth) != candidate
                })
            });
            if let Some(depth) = unique {
                result.insert(entries[index].id, automatic.with_path_depth(depth));
            } else {
                unresolved.push(index);
            }
        }
        let qualified: HashMap<usize, String> = unresolved
            .iter()
            .map(|&index| {
                let automatic = &entries[index].automatic;
                let full = automatic.with_path_depth(max_depth);
                let depth = (1..=max_depth)
                    .find(|&d| {
                        let candidate = if d == 1 {
                            automatic.base.clone()
                        } else {
                            automatic.with_path_depth(d)
                        };
                        group.iter().all(|&other| {
                            let other_auto = &entries[other].automatic;
                            other_auto.with_path_depth(max_depth) == full || {
                                let other_cand = if d == 1 {
                                    other_auto.base.clone()
                                } else {
                                    other_auto.with_path_depth(d)
                                };
                                other_cand != candidate
                            }
                        })
                    })
                    .unwrap_or(max_depth);
                let base = if depth == 1 {
                    automatic.base.clone()
                } else {
                    automatic.with_path_depth(depth)
                };
                let distinct_qualifiers = unresolved.iter().any(|&other| {
                    let other_auto = &entries[other].automatic;
                    other_auto.with_path_depth(max_depth) == full
                        && other_auto.qualifier != automatic.qualifier
                });
                let label = if distinct_qualifiers {
                    format!("{base} · {}", automatic.qualifier)
                } else {
                    base
                };
                (index, label)
            })
            .collect();
        let mut counts = HashMap::new();
        for index in unresolved {
            let title = qualified[&index].clone();
            let count = counts.entry(title.clone()).or_insert(0usize);
            *count += 1;
            result.insert(
                entries[index].id,
                if *count == 1 {
                    title
                } else {
                    format!("{title} · {count}")
                },
            );
        }
    }
    result
}

/// Full details remain available on hover even when the visible label fades.
pub(crate) fn full_title(input: TitleInput<'_>) -> String {
    let program = input
        .program
        .map(clean)
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| clean(input.shell));
    format!("{program}\n{}", input.cwd.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(
        id: usize,
        shell: &str,
        program: Option<&str>,
        cwd: &str,
        custom: Option<&str>,
    ) -> Entry {
        entry(
            id,
            TitleInput {
                shell,
                program,
                cwd: Path::new(cwd),
                home: Path::new("/home/test"),
            },
            custom,
        )
    }

    #[test]
    fn context_prefixes_yield_to_program_and_directory() {
        let titles = titles(&[
            make(
                1,
                "ssh an-extremely-long-user@build.example.test",
                Some("an-extremely-long-user@build.example.test: ~/项目🚀"),
                "/home/test/项目🚀",
                None,
            ),
            make(2, "/bin/zsh", Some("vim Cargo.toml"), "/work/应用", None),
        ]);
        assert_eq!(titles[&1], "ssh build.example.test · 项目🚀");
        assert_eq!(titles[&2], "vim · 应用");
        assert!(!titles[&1].contains("extremely-long-user"));
    }

    #[test]
    fn repeated_directories_use_only_the_distinguishing_parents() {
        let titles = titles(&[
            make(1, "zsh", None, "/work/alpha/project", None),
            make(2, "zsh", None, "/work/beta/project", None),
            make(3, "zsh", None, "/else/gamma/非常长的项目🚀", None),
            make(4, "zsh", None, "/else/delta/非常长的项目🚀", None),
        ]);
        assert_eq!(titles[&1], "zsh · alpha/project");
        assert_eq!(titles[&2], "zsh · beta/project");
        assert_eq!(titles[&3], "zsh · gamma/非常长的项目🚀");
        assert_eq!(titles[&4], "zsh · delta/非常长的项目🚀");
    }

    #[test]
    fn manual_names_are_authoritative_and_unresolved_titles_are_numbered() {
        let original = titles(&[
            make(1, "zsh", Some("npm run dev"), "/a/project", Some("发布 🚀")),
            make(2, "zsh", None, "/a/project", None),
            make(3, "zsh", None, "/a/project", None),
        ]);
        let updated = titles(&[
            make(
                1,
                "zsh",
                Some("a background title"),
                "/changed",
                Some("发布 🚀"),
            ),
            make(2, "zsh", None, "/a/project", None),
            make(3, "zsh", None, "/a/project", None),
        ]);
        assert_eq!(original[&1], "发布 🚀");
        assert_eq!(updated[&1], "发布 🚀");
        assert_ne!(original[&2], original[&3]);
        assert!(original.values().all(|title| !title.contains("extremely")));
    }

    #[test]
    fn leading_spinner_and_status_glyphs_are_stripped_from_program_titles() {
        let titles = titles(&[
            make(
                1,
                "zsh",
                Some("⠇ agy"),
                "/work/chinese-visual-phonetics",
                None,
            ),
            make(2, "zsh", Some("✳ Claude Code"), "/work/app", None),
            make(
                3,
                "zsh",
                Some("⠇ chinese-visual-phonetics"),
                "/work/chinese-visual-phonetics",
                None,
            ),
            make(4, "zsh", Some("⠋"), "/work/demo", None),
            make(5, "zsh", Some("⠐ 审查讲稿"), "/work/docs", None),
            make(6, "zsh", Some("⚡ vite"), "/work/web", None),
            make(7, "zsh", Some("⠇ ~/retty"), "/home/test/retty", None),
        ]);
        assert_eq!(titles[&1], "agy · chinese-visual-phonetics");
        assert_eq!(titles[&2], "Claude · app");
        assert_eq!(titles[&3], "zsh · chinese-visual-phonetics");
        assert_eq!(titles[&4], "zsh · demo");
        assert_eq!(titles[&5], "审查讲稿 · docs");
        assert_eq!(titles[&6], "vite · web");
        assert_eq!(titles[&7], "zsh · retty");
    }

    #[test]
    fn windows_console_prefix_paths_are_treated_as_context() {
        let titles = titles(&[
            make(
                1,
                r"C:\Windows\system32\cmd.exe",
                Some(r"Administrator: C:\Windows\system32\cmd.exe"),
                "/work/alpha",
                None,
            ),
            make(
                2,
                r"C:\Windows\system32\cmd.exe",
                Some(r"Select C:\Windows\system32\cmd.exe"),
                "/work/beta",
                None,
            ),
            make(
                3,
                r"C:\Windows\system32\cmd.exe",
                Some(r"管理员: C:\Windows\system32\cmd.exe"),
                "/work/gamma",
                None,
            ),
        ]);
        assert!(!titles[&1].starts_with("Administrator"));
        assert!(!titles[&2].starts_with("Select"));
        assert!(!titles[&3].starts_with("管理员"));
        assert!(titles[&1].contains("alpha"));
        assert!(titles[&2].contains("beta"));
        assert!(titles[&3].contains("gamma"));
    }

    #[test]
    fn identical_directory_and_shell_tabs_keep_compact_base_when_numbered() {
        let deep = "/var/folders/lr/439_fwvd3m76p9k50d59k6500000gn/T";
        let same_shell = titles(&[
            make(1, "/bin/sh", None, deep, None),
            make(2, "/bin/sh", None, deep, None),
            make(3, "/bin/sh", None, deep, None),
        ]);
        assert_eq!(same_shell[&1], "sh · T");
        assert_eq!(same_shell[&2], "sh · T · 2");
        assert_eq!(same_shell[&3], "sh · T · 3");

        let diff_shells = titles(&[
            make(1, "/bin/zsh", Some("vim"), deep, None),
            make(2, "/bin/bash", Some("vim"), deep, None),
        ]);
        assert_eq!(diff_shells[&1], "vim · T · /bin/zsh");
        assert_eq!(diff_shells[&2], "vim · T · /bin/bash");
    }
}
