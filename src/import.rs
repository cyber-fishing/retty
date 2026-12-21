//! Discover explicit OpenSSH aliases without executing Match/ProxyCommand or copying secrets.
//! Keep the alias itself so OpenSSH resolves Include, User, keys and jump hosts at login.
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::{AppConfig, Machine, home_dir};
use crate::terminal::{SharedWaker, wake};
use rune::TextEdit;
use std::sync::mpsc;

pub const PAGE_SIZE: usize = 40;
pub const FILTER_AT: usize = 8;

pub(super) struct Discovery(mpsc::Receiver<Result<Source, String>>);

pub struct Candidate {
    pub machine: Machine,
    pub selected: bool,
}

#[derive(Default)]
pub struct ImportForm {
    pub input: TextEdit,
    pub pasting: bool,
    pub rows: Vec<Candidate>,
    pub summary: String,
    pub direct: bool,
    pub previewed: String,
    pub filter: TextEdit,
    pub limit: usize,
    pub(super) pending: Option<Discovery>,
}

impl ImportForm {
    fn add(&mut self, config: &AppConfig, machines: Vec<Machine>, skipped: usize) {
        self.filter = TextEdit::default();
        self.limit = PAGE_SIZE;
        let key = |m: &Machine| {
            (
                m.host.as_deref().unwrap_or_default().to_ascii_lowercase(),
                m.user.clone(),
                m.port,
            )
        };
        let mut seen: HashSet<_> = config.machines.iter().map(key).collect();
        let total = machines.len();
        self.rows = machines
            .into_iter()
            .filter(|m| seen.insert(key(m)))
            .map(|machine| Candidate {
                machine,
                selected: true,
            })
            .collect();
        self.summary = tr!(
            "import.summary",
            ready = self.rows.len(),
            duplicates = total - self.rows.len(),
            skipped = skipped
        );
    }

    pub fn load(&mut self, base: PathBuf, waker: SharedWaker) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(Discovery(rx));
        self.rows.clear();
        self.input = TextEdit::default();
        self.previewed.clear();
        self.summary = tr!("import.loading").into();
        std::thread::spawn(move || {
            let path = base.join("config");
            let mut source = Source::default();
            let result = source
                .read(&base, &path, 0)
                .map(|()| source)
                .map_err(|e| tr!("import.readError", path = path.display(), error = e));
            if tx.send(result).is_ok() {
                wake(&waker);
            }
        });
    }

    pub fn poll(&mut self, config: &AppConfig) -> bool {
        let Some(job) = &self.pending else {
            return false;
        };
        if !self.input.text.is_empty() {
            // Pasted addresses take precedence even if discovery finishes late.
            self.pending = None;
            self.summary = tr!("import.previewHint").into();
            return true;
        }
        let result = match job.0.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err(tr!("import.interrupted").into()),
        };
        self.pending = None;
        match result {
            Ok(source) => self.add(config, source.hosts, source.skipped),
            Err(reason) => self.summary = reason,
        }
        true
    }

    pub fn matching(&self) -> impl Iterator<Item = (usize, &Candidate)> {
        let query = self.filter.text.trim().to_lowercase();
        self.rows.iter().enumerate().filter(move |(_, c)| {
            query.is_empty() || c.machine.name.to_lowercase().contains(&query)
        })
    }

    pub fn select_results(&mut self) {
        let query = self.filter.text.trim().to_lowercase();
        let select_all = !self.rows.iter().all(|r| r.selected);
        for row in &mut self.rows {
            row.selected = if query.is_empty() {
                select_all
            } else {
                row.machine.name.to_lowercase().contains(&query)
            };
        }
    }

    pub fn parse(&mut self, config: &AppConfig) {
        self.pending = None;
        self.previewed.clone_from(&self.input.text);
        let mut hosts = Vec::new();
        let mut skipped = 0;
        for line in self
            .input
            .text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            match parse_address(line) {
                Some(m) if hosts.len() < 1024 => hosts.push(m),
                _ => skipped += 1,
            }
        }
        self.add(config, hosts, skipped);
    }
}

pub fn valid_host(host: &str) -> bool {
    if host.contains(':') {
        let (address, scope) = host.split_once('%').unwrap_or((host, ""));
        return address.parse::<std::net::Ipv6Addr>().is_ok()
            && (!host.contains('%') || valid_user(scope));
    }
    valid_user(host) && host.len() <= 255
}

pub fn valid_user(user: &str) -> bool {
    !user.is_empty()
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_alphanumeric() || "._-+".contains(c))
}

/// Validates an OpenSSH `-J` / `ProxyJump` hop specification (`[user@]host[:port][,...]`).
pub fn valid_proxy_jump(jump: &str) -> bool {
    !jump.is_empty()
        && jump.len() <= 512
        && !jump.chars().any(|c| c.is_whitespace() || c.is_control())
        && jump.split(',').all(|hop| {
            if hop.is_empty() || hop.starts_with('-') {
                return false;
            }
            let (user, rest) = match hop.split_once('@') {
                Some((u, r)) => (Some(u), r),
                None => (None, hop),
            };
            if user.is_some_and(|u| !valid_user(u)) {
                return false;
            }
            let host = if let Some(bracketed) = rest.strip_prefix('[') {
                let Some((addr, after)) = bracketed.split_once(']') else {
                    return false;
                };
                if let Some(port) = after.strip_prefix(':') {
                    if !port.parse::<u16>().is_ok_and(|p| p > 0) {
                        return false;
                    }
                } else if !after.is_empty() {
                    return false;
                }
                addr
            } else if let Some((h, port)) = rest.rsplit_once(':')
                && !h.contains(':')
            {
                if !port.parse::<u16>().is_ok_and(|p| p > 0) {
                    return false;
                }
                h
            } else {
                rest
            };
            valid_host(host)
        })
}

pub fn expand_home(path: &Path) -> PathBuf {
    path.strip_prefix("~")
        .map(|rest| home_dir().join(rest))
        .unwrap_or_else(|_| path.into())
}

/// Accept only destinations, never arbitrary ssh flags or remote commands.
pub(crate) fn parse_address(line: &str) -> Option<Machine> {
    let mut parts = line.split_whitespace();
    let mut addr = parts.next()?;
    let mut port = None;
    if addr == "ssh" {
        addr = parts.next()?;
        if let Some(number) = addr.strip_prefix("-p") {
            let number = if number.is_empty() {
                parts.next()?
            } else {
                number
            };
            port = Some(number.parse::<u16>().ok()?);
            addr = parts.next()?;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    let addr = addr
        .strip_prefix("ssh://")
        .unwrap_or(addr)
        .trim_end_matches('/');
    let (user, host) = match addr.split_once('@') {
        Some((u, h)) if valid_user(u) => (Some(u.to_owned()), h),
        Some(_) => return None,
        None => (None, addr),
    };
    let (host, extra) = if let Some(bracket) = host.strip_prefix('[') {
        let (ipv6, tail) = bracket.split_once(']')?;
        if !ipv6.contains(':') || !valid_host(ipv6) {
            return None;
        }
        (
            ipv6,
            if tail.is_empty() {
                None
            } else {
                Some(tail.strip_prefix(':')?)
            },
        )
    } else if host.matches(':').count() == 1 {
        let (host, number) = host.split_once(':')?;
        (host, Some(number))
    } else {
        (host, None)
    };
    if let Some(number) = extra {
        if port.is_some() {
            return None;
        }
        port = Some(number.parse().ok()?);
    }
    if !valid_host(host) || port == Some(0) {
        return None;
    }
    let display = match port {
        Some(p) if extra.is_none() => format!("{addr}:{p}"),
        _ => addr.to_owned(),
    };
    let mut machine = Machine::ssh(&display, host);
    machine.port = port;
    machine.user = user;
    Some(machine)
}

#[derive(Default)]
struct Source {
    visited: HashSet<PathBuf>,
    hosts: Vec<Machine>,
    skipped: usize,
}

impl Source {
    fn read(&mut self, base: &Path, path: &Path, depth: usize) -> std::io::Result<()> {
        if depth > 12 || self.visited.len() >= 128 || !self.visited.insert(path.canonicalize()?) {
            self.skipped += 1;
            return Ok(());
        }
        let meta = path.metadata()?;
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            return Err(std::io::Error::other(tr!("import.fileType")));
        }
        for line in std::fs::read_to_string(path)?.lines() {
            let Some((key, tail)) = line
                .trim()
                .split_once(|c: char| c.is_whitespace() || c == '=')
            else {
                continue;
            };
            if !key.eq_ignore_ascii_case("host") && !key.eq_ignore_ascii_case("include") {
                continue;
            }
            let values = tail.trim_start().trim_start_matches('=');
            for token in words(values) {
                if key.eq_ignore_ascii_case("host") {
                    if valid_host(&token) && self.hosts.len() < 1024 {
                        self.hosts.push(Machine::ssh(&token, &token));
                    } else {
                        self.skipped += 1;
                    }
                } else if !token.contains("**") {
                    let pattern = base.join(expand_home(Path::new(&token)));
                    if let Ok(paths) = glob::glob(&pattern.to_string_lossy()) {
                        for included in paths.flatten().take(128) {
                            if self.read(base, &included, depth + 1).is_err() {
                                self.skipped += 1;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn words(line: &str) -> Vec<String> {
    let mut token = String::new();
    let mut tokens = Vec::new();
    let mut quoted = false;
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            token.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if !quoted && c == '#' {
            break;
        } else if !quoted && c.is_whitespace() {
            if !token.is_empty() {
                tokens.push(std::mem::take(&mut token));
            }
        } else {
            token.push(c);
        }
    }
    if !quoted && !escaped && !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_destinations_only() {
        let host = parse_address("ssh://alice@[2001:db8::1]:2201/").unwrap();
        assert_eq!(host.host.as_deref(), Some("2001:db8::1"));
        assert_eq!(host.user.as_deref(), Some("alice"));
        assert_eq!(host.port, Some(2201));
        assert_eq!(
            parse_address("ssh -p 2022 user@gpu").unwrap().port,
            Some(2022)
        );
        let compact = parse_address("ssh -p2202 dev@host").unwrap();
        assert_eq!(compact.port, Some(2202));
        assert_eq!(compact.name, "dev@host:2202");
        assert_eq!(
            parse_address("ssh://[fe80::1%eth0]:2022")
                .unwrap()
                .host
                .as_deref(),
            Some("fe80::1%eth0")
        );
        for rejected in [
            "[host]:2222",
            "[fe80::1%]:22",
            "-o",
            "user@-i",
            "x:0",
            "x:99999",
            "ssh x ls",
            "u:pass@host",
            "ssh -o foo x",
            "x;cmd",
            "a@b@c",
            "x:",
            "ssh://x/path",
        ] {
            assert!(parse_address(rejected).is_none(), "{rejected}");
        }
    }

    #[test]
    fn late_ssh_config_results_do_not_replace_pasted_addresses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config"), "Host from-disk").unwrap();
        let mut form = ImportForm::default();
        form.load(dir.path().into(), Default::default());
        let config = AppConfig::default();
        form.input = TextEdit::new("ssh -p 2222 dev@pasted");
        assert!(form.poll(&config));
        form.parse(&config);
        assert!(!form.poll(&config));
        assert_eq!(form.rows.len(), 1);
        assert_eq!(form.rows[0].machine.name, "dev@pasted:2222");
    }

    #[test]
    fn config_deduplicates_preserves_aliases_and_limits_include_cycles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        std::fs::write(path.join("config"),"Host * !skip *.example\nHost = gpu GPU a # note\n HostName real\nInclude \"hosts dir/*.conf\"\nMatch exec \"false\"").unwrap();
        std::fs::create_dir(path.join("hosts dir")).unwrap();
        std::fs::write(
            path.join("hosts dir/dev.conf"),
            "Include config\nhOsT=dev \"db\"\n",
        )
        .unwrap();
        let mut cfg = AppConfig::default();
        cfg.upsert_machine(Machine::ssh("old", "a"));
        let mut form = ImportForm::default();
        form.load(path.into(), Default::default());
        let start = std::time::Instant::now();
        while !form.poll(&cfg) {
            assert!(start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            form.rows
                .iter()
                .map(|c| c.machine.name.as_str())
                .collect::<Vec<_>>(),
            ["gpu", "dev", "db"]
        );
        assert_eq!(form.rows[0].machine.destination().unwrap(), "gpu");
    }
}
