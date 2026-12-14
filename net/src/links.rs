//! Finding URLs in terminal text and deciding whether they point at a
//! loopback service on the machine that printed them.
//!
//! Detection is deliberately conservative and allocation-light so it can run
//! on hover or click without caching:
//!
//! * hierarchical URLs `scheme://…` for any scheme of two or more characters
//!   (`http`, `https`, `file`, `ftp`, `ssh`, `git`, `ws`, `vscode`, …);
//! * a few opaque schemes without `//` (`mailto:`, `magnet:`, `tel:`, …);
//! * a URL ends at whitespace, control characters, `<`, `>`, `"`, backtick,
//!   `|`, `\`, box drawing characters (TUI borders) and full-width CJK
//!   punctuation;
//! * trailing `. , ; : ! ? *` and unpaired quotes are dropped. Unmatched
//!   closing brackets end a URL,
//!   so `(see https://en.wikipedia.org/wiki/Rust_(programming_language))`
//!   yields the Wikipedia URL with its own parentheses intact.

use std::net::{Ipv4Addr, Ipv6Addr};

/// A URL found in a line of terminal text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    /// Byte offset of the first byte of the URL within the line.
    pub start: usize,
    /// Byte offset one past the last byte of the URL within the line.
    pub end: usize,
}

/// Schemes recognised without a following `//`.
const OPAQUE_SCHEMES: &[&str] = &["mailto", "magnet", "tel", "sms", "news", "urn"];

fn is_scheme_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
}

/// A hard boundary between a URL and the surrounding terminal text.
pub fn is_terminator(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '<' | '>' | '"' | '`' | '\\' | '|')
        // Box drawing and block elements: borders drawn by TUIs.
        || ('\u{2500}'..='\u{259F}').contains(&c)
        // Full-width / CJK punctuation that never belongs to a URL in practice.
        || matches!(
            c,
            '，' | '。'
                | '、'
                | '；'
                | '：'
                | '！'
                | '？'
                | '（'
                | '）'
                | '【'
                | '】'
                | '「'
                | '」'
                | '『'
                | '』'
                | '《'
                | '》'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '…'
        )
}

/// Returns the link covering the character at `column` (a char index into
/// `line`; the caller maps terminal cells to chars).
pub fn link_at(line: &str, column: usize) -> Option<Link> {
    let (byte, _) = line.char_indices().nth(column)?;
    iter_links(line).find(|link| link.start <= byte && byte < link.end)
}

/// Returns every link in `line`, left to right, non-overlapping.
pub fn links_in(line: &str) -> Vec<Link> {
    iter_links(line).collect()
}

fn iter_links(line: &str) -> impl Iterator<Item = Link> + '_ {
    let mut floor = 0;
    line.match_indices(':').filter_map(move |(colon, _)| {
        if colon < floor {
            return None;
        }
        let link = link_with_colon(line, floor, colon)?;
        floor = link.end;
        Some(link)
    })
}

/// Tries to read a link whose scheme ends at the `:` at byte `colon`.
fn link_with_colon(line: &str, floor: usize, colon: usize) -> Option<Link> {
    let bytes = line.as_bytes();
    let mut start = colon;
    while start > floor && is_scheme_byte(bytes[start - 1]) {
        start -= 1;
    }
    // A scheme starts with a letter: `1http://x` → `http://x`.
    while start < colon && !bytes[start].is_ascii_alphabetic() {
        start += 1;
    }
    if start == colon {
        return None;
    }
    let scheme = &line[start..colon];
    let after = colon + 1;
    let hierarchical = line[after..].starts_with("//");
    let body = if hierarchical {
        if scheme.len() < 2 {
            // `C://` and similar are not URLs.
            return None;
        }
        after + 2
    } else if OPAQUE_SCHEMES
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
    {
        after
    } else {
        return None;
    };

    // Reject missing hosts before scanning the body. Otherwise repeated
    // `http:///` prefixes would each rescan the rest of the line.
    if hierarchical
        && !scheme.eq_ignore_ascii_case("file")
        && line[body..].starts_with(['/', '?', '#'])
    {
        return None;
    }

    // Advance exactly once per character, remembering the last usable end.
    // Never walk backwards over closing punctuation or recount the prefix.
    let mut end = body;
    let (mut parens, mut brackets, mut braces) = (0usize, 0usize, 0usize);
    let mut quoted = false;
    for (offset, c) in line[body..].char_indices() {
        if is_terminator(c) {
            break;
        }
        match c {
            '(' => parens += 1,
            '[' => brackets += 1,
            '{' => braces += 1,
            ')' if parens > 0 => parens -= 1,
            ']' if brackets > 0 => brackets -= 1,
            '}' if braces > 0 => braces -= 1,
            ')' | ']' | '}' => break,
            '\'' => {
                quoted = !quoted;
                if quoted {
                    continue;
                }
            }
            '.' | ',' | ';' | ':' | '!' | '?' | '*' => continue,
            _ => {}
        }
        end = body + offset + c.len_utf8();
    }
    if end == body {
        return None;
    }
    Some(Link {
        url: line[start..end].to_string(),
        start,
        end,
    })
}

/// What a URL points at, from the point of view of the machine that printed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An `http`/`https` URL whose host is a loopback (or unspecified)
    /// address on the printing machine.
    Loopback {
        /// Lower-case `http` or `https`.
        scheme: String,
        /// Host as written, lower-cased, without IPv6 brackets
        /// (`localhost`, `127.0.0.1`, `0.0.0.0`, `::1`, …).
        host: String,
        /// Explicit port, or 80 / 443 by scheme.
        port: u16,
        /// Everything after the authority, verbatim: path, query and
        /// fragment. Usually begins with `/`; may begin with `?` or `#` when
        /// the URL has an empty path; empty when there is nothing after the
        /// authority.
        rest: String,
    },
    /// Anything else (public URLs, `file:`, unparsable URLs, …).
    Other,
}

impl Target {
    /// The host to dial on the remote machine: unspecified addresses
    /// (`0.0.0.0`, `::`) are mapped to the matching loopback address.
    pub fn connect_host(&self) -> Option<&str> {
        match self {
            Target::Loopback { host, .. } => Some(match host.as_str() {
                "0.0.0.0" => "127.0.0.1",
                "::" => "::1",
                other => other,
            }),
            Target::Other => None,
        }
    }

    /// The remote port, for loopback targets.
    pub fn port(&self) -> Option<u16> {
        match self {
            Target::Loopback { port, .. } => Some(*port),
            Target::Other => None,
        }
    }
}

/// Classifies a URL. Only `http` and `https` URLs to `localhost`,
/// `127.0.0.0/8`, `0.0.0.0`, `::1`, `::` and `::ffff:127.x.x.x` are
/// [`Target::Loopback`].
pub fn classify(url: &str) -> Target {
    classify_inner(url).unwrap_or(Target::Other)
}

fn classify_inner(url: &str) -> Option<Target> {
    let (scheme, after) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (authority, rest) = after.split_at(authority_end);
    let host_port = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };

    let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let close = bracketed.find(']')?;
        let host = &bracketed[..close];
        let tail = &bracketed[close + 1..];
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':')?)
        };
        (host, port)
    } else if host_port.matches(':').count() > 1 {
        // Unbracketed IPv6 is not valid URL syntax, but `http://::1:8080/`
        // gets printed by some tools. Only `::1` is understood.
        if host_port == "::1" {
            ("::1", None)
        } else {
            let port = host_port.strip_prefix("::1:")?;
            ("::1", Some(port))
        }
    } else {
        match host_port.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        }
    };

    let port = match port {
        None | Some("") => default_port,
        Some(text) => {
            if !text.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            match text.parse::<u16>() {
                Ok(0) | Err(_) => return None,
                Ok(port) => port,
            }
        }
    };

    let host = host.to_ascii_lowercase();
    if !is_loopback_host(&host) {
        return None;
    }
    Some(Target::Loopback {
        scheme,
        host,
        port,
        rest: rest.to_string(),
    })
}

fn is_loopback_host(host: &str) -> bool {
    if host == "localhost" || host == "localhost." {
        return true;
    }
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return v4.is_loopback() || v4.is_unspecified();
    }
    if let Ok(v6) = host.parse::<Ipv6Addr>() {
        return v6.is_loopback()
            || v6.is_unspecified()
            || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback());
    }
    false
}

/// Builds the local URL for a loopback target forwarded to `local_port`:
/// `scheme://127.0.0.1:<local_port><rest>`. Path, query and fragment are
/// kept byte-for-byte; user info is dropped.
pub fn rewrite(url_target: &Target, local_port: u16) -> Option<String> {
    match url_target {
        Target::Loopback { scheme, rest, .. } => {
            Some(format!("{scheme}://127.0.0.1:{local_port}{rest}"))
        }
        Target::Other => None,
    }
}

/// Like [`rewrite`], but keeps the host name `localhost` when the original
/// URL used it (useful when a page or an HTTPS certificate is tied to that
/// name). The local listener only binds `127.0.0.1`, so this relies on the
/// browser falling back from `::1` to `127.0.0.1`, which all mainstream
/// browsers do.
pub fn rewrite_preserving_host(url_target: &Target, local_port: u16) -> Option<String> {
    match url_target {
        Target::Loopback {
            scheme, host, rest, ..
        } if host.trim_end_matches('.') == "localhost" => {
            Some(format!("{scheme}://localhost:{local_port}{rest}"))
        }
        other => rewrite(other, local_port),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(line: &str) -> Vec<String> {
        links_in(line).into_iter().map(|l| l.url).collect()
    }

    fn one(line: &str) -> String {
        let found = urls(line);
        assert_eq!(found.len(), 1, "{line:?} → {found:?}");
        found.into_iter().next().unwrap()
    }

    #[test]
    fn finds_plain_urls_with_byte_ranges() {
        let line = "Server at http://127.0.0.1:5173/ ready";
        let links = links_in(line);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "http://127.0.0.1:5173/");
        assert_eq!(&line[links[0].start..links[0].end], links[0].url);
    }

    #[test]
    fn jupyter_url_is_kept_whole() {
        let line = "    http://localhost:8888/lab?token=abc#section";
        assert_eq!(one(line), "http://localhost:8888/lab?token=abc#section");
        let line = "Or copy and paste: http://127.0.0.1:8888/tree?token=0f1e2d3c4b5a.";
        assert_eq!(one(line), "http://127.0.0.1:8888/tree?token=0f1e2d3c4b5a");
    }

    #[test]
    fn strips_trailing_prose_punctuation() {
        assert_eq!(one("see https://example.com."), "https://example.com");
        assert_eq!(one("see https://example.com/a,"), "https://example.com/a");
        assert_eq!(one("go to https://example.com/x;"), "https://example.com/x");
        assert_eq!(one("really https://example.com/?!"), "https://example.com/");
        assert_eq!(one("**https://example.com/b**"), "https://example.com/b");
        assert_eq!(one("'https://example.com/q'"), "https://example.com/q");
        assert_eq!(one("\"https://example.com/q\""), "https://example.com/q");
        assert_eq!(one("<https://example.com/q>"), "https://example.com/q");
        assert_eq!(one("`https://example.com/q`"), "https://example.com/q");
        assert_eq!(one("at http://localhost:3000:"), "http://localhost:3000");
    }

    #[test]
    fn balanced_parentheses_are_kept() {
        let wiki = "https://en.wikipedia.org/wiki/Rust_(programming_language)";
        assert_eq!(one(wiki), wiki);
        assert_eq!(one(&format!("(see {wiki})")), wiki);
        assert_eq!(one(&format!("(see {wiki}).")), wiki);
        assert_eq!(
            one("[docs](https://example.com/docs)"),
            "https://example.com/docs"
        );
        assert_eq!(one("(https://example.com/a)"), "https://example.com/a");
        assert_eq!(one("[https://example.com/a]"), "https://example.com/a");
        assert_eq!(one("{https://example.com/a}"), "https://example.com/a");
        assert_eq!(one("https://example.com/a[1]"), "https://example.com/a[1]");
        assert_eq!(
            urls("(https://a.test/a(b))(see)[https://b.test/]"),
            ["https://a.test/a(b)", "https://b.test/"]
        );
        assert_eq!(
            one("x https://example.com/it's ok"),
            "https://example.com/it's"
        );
    }

    #[test]
    fn closing_punctuation_at_column_zero_and_long_malformed_lines() {
        for text in [
            ">",
            ")",
            "]",
            "}",
            "'",
            "）",
            "】",
            ">>>",
            "http://)",
            "http://?x",
        ] {
            assert!(links_in(text).is_empty(), "{text}");
            assert_eq!(link_at(text, 0), None);
        }
        let line = format!(
            "{}https://example.org/x{}",
            "http:///".repeat(16_384),
            ")".repeat(65_536)
        );
        assert_eq!(one(&line), "https://example.org/x");
        assert_eq!(link_at(&line, line.len() - 1), None);
    }

    #[test]
    fn ipv6_literals() {
        assert_eq!(
            one("listening on http://[::1]:8080/ now"),
            "http://[::1]:8080/"
        );
        assert_eq!(one("(http://[::1]:8080)"), "http://[::1]:8080");
    }

    #[test]
    fn other_schemes() {
        assert_eq!(
            one("open file:///tmp/report.html"),
            "file:///tmp/report.html"
        );
        assert_eq!(
            one("ftp://ftp.example.org/pub"),
            "ftp://ftp.example.org/pub"
        );
        assert_eq!(
            one("clone ssh://git@host:22/repo.git"),
            "ssh://git@host:22/repo.git"
        );
        assert_eq!(one("ws://localhost:9229/abc"), "ws://localhost:9229/abc");
        assert_eq!(
            one("vscode://file/tmp/x.rs:10"),
            "vscode://file/tmp/x.rs:10"
        );
        assert_eq!(one("mail mailto:me@example.com."), "mailto:me@example.com");
        assert_eq!(one("git+ssh://host/repo"), "git+ssh://host/repo");
    }

    #[test]
    fn rejects_non_urls() {
        assert!(urls("std::io::Result<()>").is_empty());
        assert!(urls("C://not a url").is_empty());
        assert!(urls("time 12:30:45 and key: value").is_empty());
        assert!(urls("http://").is_empty());
        assert!(urls("http:// space").is_empty());
        assert!(urls("http:///nohost").is_empty());
        assert!(urls("localhost:8080").is_empty());
        assert!(urls("mailto:").is_empty());
    }

    #[test]
    fn multiple_links_and_boundaries() {
        let line = "a http://a.example/x, b https://b.example/y; c";
        assert_eq!(urls(line), ["http://a.example/x", "https://b.example/y"]);
        assert_eq!(urls("xhttp://a.b"), ["xhttp://a.b"]);
        assert_eq!(urls("1http://a.b"), ["http://a.b"]);
        assert_eq!(urls("url=http://a.b/c"), ["http://a.b/c"]);
        assert_eq!(
            urls("http://a.example/r?u=http://b.example"),
            ["http://a.example/r?u=http://b.example"]
        );
    }

    #[test]
    fn terminal_decorations_end_urls() {
        assert_eq!(one("│ http://localhost:3000 │"), "http://localhost:3000");
        assert_eq!(one("| http://localhost:3000 |"), "http://localhost:3000");
        assert_eq!(
            one("访问http://localhost:3000，然后刷新。"),
            "http://localhost:3000"
        );
        assert_eq!(one("（http://localhost:3000）"), "http://localhost:3000");
        assert_eq!(one("x\thttp://a.b/c\x1b"), "http://a.b/c");
    }

    #[test]
    fn non_ascii_paths_are_kept() {
        assert_eq!(
            one("https://example.com/文档/页面 next"),
            "https://example.com/文档/页面"
        );
    }

    #[test]
    fn link_at_uses_char_columns() {
        let line = "启动 http://localhost:8888/lab 完成";
        // "启动 " is 3 chars (7 bytes).
        assert_eq!(link_at(line, 2), None);
        let link = link_at(line, 3).unwrap();
        assert_eq!(link.url, "http://localhost:8888/lab");
        assert_eq!(link.start, 7);
        let last = 3 + "http://localhost:8888/lab".len() - 1;
        assert!(link_at(line, last).is_some());
        assert_eq!(link_at(line, last + 1), None);
        assert_eq!(link_at(line, 1000), None);
        assert_eq!(link_at("", 0), None);
    }

    fn loopback(scheme: &str, host: &str, port: u16, rest: &str) -> Target {
        Target::Loopback {
            scheme: scheme.into(),
            host: host.into(),
            port,
            rest: rest.into(),
        }
    }

    #[test]
    fn classify_loopback_hosts() {
        assert_eq!(
            classify("http://localhost:8888/lab?token=abc#section"),
            loopback("http", "localhost", 8888, "/lab?token=abc#section")
        );
        assert_eq!(
            classify("http://127.0.0.1:5173/"),
            loopback("http", "127.0.0.1", 5173, "/")
        );
        assert_eq!(
            classify("https://127.1.2.3"),
            loopback("https", "127.1.2.3", 443, "")
        );
        assert_eq!(
            classify("http://0.0.0.0:8000/x"),
            loopback("http", "0.0.0.0", 8000, "/x")
        );
        assert_eq!(
            classify("http://[::1]:3000/"),
            loopback("http", "::1", 3000, "/")
        );
        assert_eq!(classify("http://[::1]/"), loopback("http", "::1", 80, "/"));
        assert_eq!(
            classify("http://::1:3000/"),
            loopback("http", "::1", 3000, "/")
        );
        assert_eq!(classify("http://::1/"), loopback("http", "::1", 80, "/"));
        assert_eq!(
            classify("http://[::]:9000"),
            loopback("http", "::", 9000, "")
        );
        assert_eq!(
            classify("http://[::ffff:127.0.0.1]:81/"),
            loopback("http", "::ffff:127.0.0.1", 81, "/")
        );
        assert_eq!(
            classify("HTTP://LocalHost:80"),
            loopback("http", "localhost", 80, "")
        );
        assert_eq!(
            classify("http://localhost./a"),
            loopback("http", "localhost.", 80, "/a")
        );
        assert_eq!(
            classify("http://localhost:/a"),
            loopback("http", "localhost", 80, "/a")
        );
        assert_eq!(
            classify("http://user:pw@localhost:8080/p"),
            loopback("http", "localhost", 8080, "/p")
        );
        assert_eq!(
            classify("http://localhost:8888?token=x"),
            loopback("http", "localhost", 8888, "?token=x")
        );
        assert_eq!(
            classify("http://localhost:8888#frag"),
            loopback("http", "localhost", 8888, "#frag")
        );
    }

    #[test]
    fn classify_other() {
        for url in [
            "https://example.com/",
            "http://10.0.0.1:8080/",
            "http://192.168.1.2/",
            "http://localhost.example.com/",
            "http://app.localhost:3000/",
            "http://[::2]:80/",
            "ws://localhost:9229/",
            "file:///tmp/x",
            "ftp://127.0.0.1/",
            "http://localhost:0/",
            "http://localhost:65536/",
            "http://localhost:80a/",
            "http://localhost:+80/",
            "http://[::1/",
            "http://[::1]x/",
            "localhost:8080",
            "",
        ] {
            assert_eq!(classify(url), Target::Other, "{url}");
        }
    }

    #[test]
    fn connect_host_maps_unspecified() {
        assert_eq!(
            classify("http://0.0.0.0:1/").connect_host(),
            Some("127.0.0.1")
        );
        assert_eq!(classify("http://[::]:1/").connect_host(), Some("::1"));
        assert_eq!(
            classify("http://localhost:1/").connect_host(),
            Some("localhost")
        );
        assert_eq!(classify("http://localhost:7/").port(), Some(7));
        assert_eq!(Target::Other.connect_host(), None);
        assert_eq!(Target::Other.port(), None);
    }

    #[test]
    fn rewrite_keeps_path_query_fragment() {
        let t = classify("http://localhost:8888/lab?token=abc#section");
        assert_eq!(
            rewrite(&t, 8889).as_deref(),
            Some("http://127.0.0.1:8889/lab?token=abc#section")
        );
        let t = classify("https://[::1]:8443/a%20b/?q=1&r=%2F#x/y");
        assert_eq!(
            rewrite(&t, 50000).as_deref(),
            Some("https://127.0.0.1:50000/a%20b/?q=1&r=%2F#x/y")
        );
        let t = classify("http://127.0.0.1:5173");
        assert_eq!(rewrite(&t, 5173).as_deref(), Some("http://127.0.0.1:5173"));
        assert_eq!(rewrite(&Target::Other, 1), None);
    }

    #[test]
    fn rewrite_preserving_host_keeps_localhost() {
        let t = classify("https://localhost:8443/app?x#y");
        assert_eq!(
            rewrite_preserving_host(&t, 9000).as_deref(),
            Some("https://localhost:9000/app?x#y")
        );
        let t = classify("http://0.0.0.0:8000/");
        assert_eq!(
            rewrite_preserving_host(&t, 8000).as_deref(),
            Some("http://127.0.0.1:8000/")
        );
        assert_eq!(rewrite_preserving_host(&Target::Other, 1), None);
    }

    #[test]
    fn found_links_round_trip_through_classify() {
        let line = "  ➜  Local:   http://localhost:5173/";
        let link = links_in(line).pop().unwrap();
        let target = classify(&link.url);
        assert_eq!(target.port(), Some(5173));
        assert_eq!(rewrite(&target, 5174).unwrap(), "http://127.0.0.1:5174/");
    }
}
