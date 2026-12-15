//! Detect and resolve clickable file references in terminal output:
//! explicit OSC 8 `file://` destinations and syntax-highlighted file paths
//! emitted by coding agents.

use std::ops::Range;
use std::path::Path;

use retty_net::links;

/// A clickable file target extracted from terminal cells or OSC 8 metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileLink {
    /// Clean path without `:line[:col]` or `#L...` suffixes.
    pub path: String,
    /// Optional stripped line/column locator (e.g. `":8"` or `"#L10-L20"`).
    pub location: Option<String>,
    /// Visible token clicked in the terminal.
    pub label: String,
}

/// Restrict basenames identically to `retty_daemon::Transfer::check_name` so
/// validation works on every target platform.
pub(crate) fn valid_file_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// Cells styled with foreground color, background color, or underline indicate
/// syntax-highlighted inline code or file references in agent output.
pub(crate) fn is_highlighted(cell: retty_vt::Cell) -> bool {
    cell.fgcolor() != retty_vt::Color::Default
        || cell.bgcolor() != retty_vt::Color::Default
        || cell.underline()
}

fn is_file_delimiter(c: char) -> bool {
    links::is_terminator(c) || matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '\'')
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)?;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.chars().any(|c| c.is_control() || c == '\\') {
        return None;
    }
    Some(decoded)
}

/// Splits a trailing `:line`, `:line:col`, `:line-line`, `:line:col-line:col`,
/// or `#Lline[-Lline]` suffix from a file token.
fn split_location(token: &str) -> (&str, Option<String>) {
    if let Some((head, frag)) = token.rsplit_once('#')
        && !head.is_empty()
        && is_line_fragment(frag)
    {
        return (head, Some(format!("#{frag}")));
    }
    // Walk colon-separated numeric/range suffixes from the right (at most two
    // components: `:line` or `:line:col`, optionally with `-end[:col]`).
    if let Some(pos) = colon_location_start(token)
        && pos > 0
    {
        return (&token[..pos], Some(token[pos..].to_owned()));
    }
    (token, None)
}

fn is_line_fragment(frag: &str) -> bool {
    let Some(rest) = frag.strip_prefix('L') else {
        return false;
    };
    if let Some((a, b)) = rest.split_once('-') {
        let b = b.strip_prefix('L').unwrap_or(b);
        is_line_col_part(a) && is_line_col_part(b)
    } else {
        is_line_col_part(rest)
    }
}

fn is_line_col_part(part: &str) -> bool {
    if let Some((line, col)) = part.split_once('C') {
        is_digits(line) && is_digits(col)
    } else {
        is_digits(part)
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_line_range(s: &str) -> bool {
    if let Some((a, b)) = s.split_once('-') {
        is_digits(a) && is_digits(b)
    } else {
        is_digits(s)
    }
}

fn colon_location_start(token: &str) -> Option<usize> {
    let (before_last, last) = token.rsplit_once(':')?;
    // Check `path:10:2-12:5` where the hyphen sits inside the middle segment.
    if is_digits(last)
        && let Some((before_mid, mid)) = before_last.rsplit_once(':')
    {
        if let Some((start_col, end_line)) = mid.split_once('-')
            && is_digits(start_col)
            && is_digits(end_line)
            && let Some((base, start_line)) = before_mid.rsplit_once(':')
            && is_digits(start_line)
            && !base.is_empty()
        {
            return Some(base.len());
        }
        if is_digits(mid) && !before_mid.is_empty() {
            return Some(before_mid.len());
        }
    }
    if is_line_range(last) && !before_last.is_empty() {
        return Some(before_last.len());
    }
    None
}

/// Parses an explicit `file://[host]/abs/path[#L...]` URL into a [`FileLink`].
pub(crate) fn parse_file_url(url: &str, label: &str) -> Option<FileLink> {
    let (scheme, after) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let (host, rest) = after.split_once('/')?;
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return None;
    }
    let (raw_path, fragment) = match rest.split_once('#') {
        Some((p, frag)) => (p, Some(frag)),
        None => (rest, None),
    };
    let raw_path = raw_path.split('?').next()?;
    let decoded = percent_decode(&format!("/{raw_path}"))?;
    let (path, colon_loc) = split_location(&decoded);
    let location = fragment
        .filter(|frag| is_line_fragment(frag))
        .map(|frag| format!("#{frag}"))
        .or(colon_loc);
    if !path.starts_with('/') || path.ends_with('/') {
        return None;
    }
    let normalized = normalize_absolute(path)?;
    let name = normalized.rsplit('/').next()?;
    if !valid_file_name(name) {
        return None;
    }
    let label = if label.trim().is_empty() {
        name.to_owned()
    } else {
        label.to_owned()
    };
    Some(FileLink {
        path: normalized,
        location,
        label,
    })
}

fn has_alphabetic_extension(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 12
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic())
}

fn is_known_extensionless_file(name: &str) -> bool {
    matches!(
        name,
        "Makefile"
            | "GNUmakefile"
            | "Dockerfile"
            | "Containerfile"
            | "Justfile"
            | "Rakefile"
            | "Gemfile"
            | "Podfile"
            | "Procfile"
            | "Vagrantfile"
            | "LICENSE"
            | "README"
            | "CHANGELOG"
            | "NOTICE"
            | "AUTHORS"
            | "CODEOWNERS"
    )
}

/// Curated extensions for single-segment highlighted filenames (without `/`).
/// Excludes common TLDs (`.com`, `.org`, `.net`, `.io`, `.ai`, `.dev`, `.app`)
/// and arbitrary struct field names so code identifiers do not false-positive.
fn is_known_bare_extension(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || stem.starts_with('.') {
        return false;
    }
    let ext = ext.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "rs" | "py"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "tex"
            | "bib"
            | "sty"
            | "cls"
            | "pdf"
            | "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "zst"
            | "7z"
            | "rar"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "svg"
            | "bmp"
            | "ico"
            | "tiff"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "ndjson"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "less"
            | "md"
            | "mdx"
            | "rst"
            | "txt"
            | "log"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hpp"
            | "hh"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "rb"
            | "php"
            | "lua"
            | "zig"
            | "nim"
            | "sql"
            | "r"
            | "rmd"
            | "jl"
            | "ipynb"
            | "xlsx"
            | "xls"
            | "docx"
            | "doc"
            | "pptx"
            | "ppt"
            | "odt"
            | "ods"
            | "parquet"
            | "feather"
            | "arrow"
            | "h5"
            | "hdf5"
            | "npy"
            | "npz"
            | "pt"
            | "pth"
            | "ckpt"
            | "safetensors"
            | "onnx"
            | "pkl"
            | "pickle"
            | "bin"
            | "dat"
            | "whl"
            | "deb"
            | "rpm"
            | "dmg"
            | "pkg"
            | "apk"
            | "exe"
            | "msi"
            | "appimage"
            | "mp4"
            | "mov"
            | "mkv"
            | "webm"
            | "mp3"
            | "wav"
            | "flac"
            | "ogg"
            | "eps"
            | "ps"
            | "fig"
            | "dot"
            | "lock"
            | "cfg"
            | "conf"
            | "ini"
            | "env"
            | "diff"
            | "patch"
            | "pem"
            | "crt"
    )
}

fn is_plausible_file_path(path: &str, has_location: bool) -> bool {
    if path.is_empty()
        || path.len() > 4096
        || path.ends_with('/')
        || path.starts_with('-')
        || path.contains("://")
        || path.contains("//")
        || path.chars().any(|c| c.is_control() || c == '\\')
    {
        return false;
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    if !valid_file_name(basename) {
        return false;
    }
    if path.starts_with('/')
        || path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with("~/")
    {
        let body = path
            .strip_prefix("~/")
            .or_else(|| path.strip_prefix("../"))
            .or_else(|| path.strip_prefix("./"))
            .or_else(|| path.strip_prefix('/'))
            .unwrap_or(path);
        return !body.is_empty() && body.chars().any(|c| c.is_alphabetic() || !c.is_ascii());
    }
    if path.contains('/') {
        let segments: Vec<&str> = path.split('/').collect();
        if segments.iter().any(|s| s.is_empty()) {
            return false;
        }
        // Reject ratios and dates such as `0/24` or `2026/12/15`.
        if segments
            .iter()
            .all(|s| s.bytes().all(|b| b.is_ascii_digit()))
        {
            return false;
        }
        return has_location
            || has_alphabetic_extension(basename)
            || is_known_extensionless_file(basename);
    }
    is_known_bare_extension(basename)
}

/// Finds a syntax-highlighted file link covering `(row, col)` on `screen`.
/// Soft-wrapped rows are joined; hard line breaks always terminate the token.
pub(crate) fn styled_file_at_cell(
    screen: &retty_vt::Screen,
    row: u16,
    col: u16,
) -> Option<(FileLink, Range<u16>)> {
    let (rows, cols) = screen.size();
    let col = if screen.cell(row, col)?.is_wide_continuation() {
        col.checked_sub(1)?
    } else {
        col
    };
    let clicked = screen.cell(row, col)?;
    if !clicked.has_contents() || !is_highlighted(clicked) {
        return None;
    }

    let mut first = row;
    while first > 0 && screen.row_wrapped(first - 1) {
        first -= 1;
    }
    let mut line = String::new();
    let mut positions = Vec::new();
    let mut spans: Vec<(usize, usize, bool)> = Vec::new();
    let mut target_byte = None;
    let mut wraps = false;
    for r in first..rows.get() {
        if usize::from(r - first + 1) * usize::from(cols.get()) > 16384 {
            return None;
        }
        for c in 0..cols.get() {
            let cell = screen.cell(r, c)?;
            if cell.is_wide_continuation()
                || (c + 1 == cols.get()
                    && !cell.has_contents()
                    && screen.row_wrapped(r)
                    && screen.cell(r + 1, 0).is_some_and(|next| next.is_wide()))
            {
                continue;
            }
            let value = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            let start = line.len();
            let end = start + value.len();
            if (r, c) == (row, col) {
                target_byte = Some(start);
            }
            if r == row {
                positions.push((c, start, end));
            }
            spans.push((start, end, cell.has_contents() && is_highlighted(cell)));
            line.push_str(value);
        }
        wraps = screen.row_wrapped(r);
        if !wraps {
            break;
        }
    }
    let target = target_byte?;

    // Discard a clipped wrapped tail so a partially offscreen path never matches
    // a truncated filename.
    let usable_end = if wraps {
        line.rfind(is_file_delimiter)?
    } else {
        line.len()
    };
    if target >= usable_end {
        return None;
    }

    // Locate the contiguous highlighted, delimiter-free token covering `target`.
    let target_idx = spans
        .iter()
        .position(|(start, end, _)| *start <= target && target < *end)?;
    if !spans[target_idx].2 {
        return None;
    }
    let span_breaks = |idx: usize| -> bool {
        let (start, end, highlighted) = spans[idx];
        !highlighted || end > usable_end || line[start..end].chars().any(is_file_delimiter)
    };
    if span_breaks(target_idx) {
        return None;
    }
    let mut start_idx = target_idx;
    while start_idx > 0 && !span_breaks(start_idx - 1) {
        start_idx -= 1;
    }
    let mut end_idx = target_idx + 1;
    while end_idx < spans.len() && !span_breaks(end_idx) {
        end_idx += 1;
    }
    let tok_start = spans[start_idx].0;
    let mut tok_end = spans[end_idx - 1].1;

    // Trim trailing sentence punctuation (`src/app.rs.`, `main.tex:`) while
    // keeping `:line` suffixes intact.
    while tok_end > tok_start {
        let Some(last) = line[tok_start..tok_end].chars().next_back() else {
            break;
        };
        if matches!(last, '.' | ':' | '!' | '?' | '*') {
            tok_end -= last.len_utf8();
        } else {
            break;
        }
    }
    if target < tok_start || target >= tok_end {
        return None;
    }

    let raw_token = &line[tok_start..tok_end];
    let file = if raw_token
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        parse_file_url(raw_token, raw_token)?
    } else {
        let (path_part, location) = split_location(raw_token);
        if !is_plausible_file_path(path_part, location.is_some()) {
            return None;
        }
        FileLink {
            path: path_part.to_owned(),
            location,
            label: raw_token.to_owned(),
        }
    };

    let mut cells = positions
        .into_iter()
        .filter(|(_, start, end)| *start < tok_end && *end > tok_start);
    let start_col = cells.next()?.0;
    let last_col = cells.next_back().map_or(start_col, |c| c.0);
    let end_col = last_col
        + if screen.cell(row, last_col)?.is_wide() {
            2
        } else {
            1
        };
    Some((file, start_col..end_col))
}

fn normalize_absolute(path: &str) -> Option<String> {
    if !path.starts_with('/') || path.chars().any(|c| c.is_control() || c == '\\') {
        return None;
    }
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            part => stack.push(part),
        }
    }
    if stack.is_empty() {
        return None;
    }
    Some(format!("/{}", stack.join("/")))
}

fn normalize_home_relative(rest: &str) -> Option<String> {
    if rest.chars().any(|c| c.is_control() || c == '\\') {
        return None;
    }
    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            part => stack.push(part),
        }
    }
    if stack.is_empty() {
        return None;
    }
    Some(format!("~/{}", stack.join("/")))
}

/// Resolves a clicked file path against the terminal's working directory and
/// home directory, returning `(resolved_path, basename)`.
pub(crate) fn resolve_file_path(
    raw: &str,
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> Option<(String, String)> {
    let home_str = home.and_then(|h| h.to_str()).filter(|h| h.starts_with('/'));
    let resolved = if raw.starts_with('/') {
        normalize_absolute(raw)?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(h) = home_str {
            normalize_absolute(&format!("{h}/{rest}"))?
        } else {
            normalize_home_relative(rest)?
        }
    } else {
        let dir = cwd?.to_str()?;
        if dir.starts_with('/') {
            normalize_absolute(&format!("{dir}/{raw}"))?
        } else if let Some(dir_rest) = dir.strip_prefix("~/") {
            if let Some(h) = home_str {
                normalize_absolute(&format!("{h}/{dir_rest}/{raw}"))?
            } else {
                normalize_home_relative(&format!("{dir_rest}/{raw}"))?
            }
        } else if dir == "~" {
            if let Some(h) = home_str {
                normalize_absolute(&format!("{h}/{raw}"))?
            } else {
                normalize_home_relative(raw)?
            }
        } else {
            return None;
        }
    };
    let name = resolved.rsplit('/').next()?.to_owned();
    if !valid_file_name(&name) {
        return None;
    }
    Some((resolved, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser(rows: u16, cols: u16) -> retty_vt::Parser {
        retty_vt::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 0)
    }

    #[test]
    fn styled_agent_file_paths_match_across_cjk_punctuation_and_line_numbers() {
        let mut p = parser(4, 120);
        p.process(
            concat!(
                "• 终端内部（\x1b[34msrc/ui/panes.rs\x1b[0m、\x1b[34msrc/render.rs\x1b[0m）\r\n",
                "\x1b[36;4mcogsci2027/main.tex:8\x1b[0m 以及 \x1b[48;5;236mCargo.toml\x1b[0m。\r\n",
                "plain src/ui/panes.rs and file:///tmp/x\r\n",
                "\x1b[34mread/write\x1b[0m \x1b[34m0/24\x1b[0m \x1b[34mv1.0.0\x1b[0m ",
                "\x1b[34mself.link_hover\x1b[0m \x1b[34mcogsci2027/backup_6story/\x1b[0m",
            )
            .as_bytes(),
        );

        // Row 0: blue `src/ui/panes.rs` starts after `• 终端内部（` (1 + 1 + 8 + 2 = 12 cols).
        let (file, cols) = styled_file_at_cell(p.screen(), 0, 14).unwrap();
        assert_eq!(file.path, "src/ui/panes.rs");
        assert_eq!(file.location, None);
        assert_eq!(cols, 12..27);

        // Row 1: underlined blue `cogsci2027/main.tex:8` strips `:8` but highlights full token.
        let (file, cols) = styled_file_at_cell(p.screen(), 1, 5).unwrap();
        assert_eq!(file.path, "cogsci2027/main.tex");
        assert_eq!(file.location.as_deref(), Some(":8"));
        assert_eq!(cols, 0..21);

        // Row 1: background-highlighted bare filename `Cargo.toml` excludes trailing `。`.
        let (file, _) = styled_file_at_cell(p.screen(), 1, 29).unwrap();
        assert_eq!(file.path, "Cargo.toml");

        // Row 2: unstyled plain paths never match.
        assert!(styled_file_at_cell(p.screen(), 2, 8).is_none());
        assert!(styled_file_at_cell(p.screen(), 2, 30).is_none());

        // Row 3: highlighted prose ratios, versions, struct fields, and directories are rejected.
        for col in [2, 12, 18, 28, 45] {
            assert!(
                styled_file_at_cell(p.screen(), 3, col).is_none(),
                "col {col} should not match"
            );
        }
    }

    #[test]
    fn styled_file_paths_follow_soft_wraps_and_reject_clipped_tails() {
        let mut p = parser(3, 20);
        p.process(b"see \x1b[34mcogsci2027/backup_6story/main.pdf\x1b[0m done");
        let (file, cols) = styled_file_at_cell(p.screen(), 0, 10).unwrap();
        assert_eq!(file.path, "cogsci2027/backup_6story/main.pdf");
        assert_eq!(cols, 4..20);
        let (file2, cols2) = styled_file_at_cell(p.screen(), 1, 5).unwrap();
        assert_eq!(file2.path, "cogsci2027/backup_6story/main.pdf");
        assert_eq!(cols2, 0..17);

        // If the wrapped token runs off the bottom edge, do not match a truncated path.
        let mut clipped = retty_vt::Parser::new(2.try_into().unwrap(), 20.try_into().unwrap(), 10);
        clipped.process(b"first\r\nsee \x1b[34mcogsci2027/main.pdf\x1b[0m");
        assert!(styled_file_at_cell(clipped.screen(), 0, 10).is_some());
        clipped.screen_mut().set_scrollback(1);
        assert!(styled_file_at_cell(clipped.screen(), 1, 10).is_none());
    }

    #[test]
    fn file_url_parsing_and_path_resolution() {
        let link = parse_file_url("file://forgets/home/hw/my%20doc.pdf#L12-L20", "doc").unwrap();
        assert_eq!(link.path, "/home/hw/my doc.pdf");
        assert_eq!(link.location.as_deref(), Some("#L12-L20"));

        assert!(parse_file_url("file:///tmp/dir/", "dir").is_none());
        assert!(parse_file_url("file://hostonly", "x").is_none());
        assert!(parse_file_url("file:///tmp/a%00b", "x").is_none());

        assert_eq!(
            resolve_file_path(
                "cogsci2027/main.tex",
                Some(Path::new("/home/hw/aicog")),
                Some(Path::new("/home/hw")),
            ),
            Some((
                "/home/hw/aicog/cogsci2027/main.tex".into(),
                "main.tex".into()
            ))
        );
        assert_eq!(
            resolve_file_path(
                "../other/report.pdf",
                Some(Path::new("/home/hw/aicog")),
                None,
            ),
            Some(("/home/hw/other/report.pdf".into(), "report.pdf".into()))
        );
        assert_eq!(
            resolve_file_path("~/notes/todo.md", None, Some(Path::new("/home/hw"))),
            Some(("/home/hw/notes/todo.md".into(), "todo.md".into()))
        );
        assert_eq!(
            resolve_file_path("~/notes/todo.md", None, None),
            Some(("~/notes/todo.md".into(), "todo.md".into()))
        );
        assert_eq!(resolve_file_path("relative/only.rs", None, None), None);
    }
}
