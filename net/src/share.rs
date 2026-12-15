//! Optional sharing of the local machine's network with a remote machine
//! (design §10).
//!
//! When backed by [`crate::proxy::MixedProxy`], the remote loopback port
//! (`-R 127.0.0.1:REMOTE_PORT:127.0.0.1:LOCAL_PROXY_PORT`) simultaneously speaks
//! HTTP `CONNECT` (HTTPS/TLS/gRPC/WebSocket), plain HTTP forward proxying,
//! SOCKS5 (`socks5h://` & `socks5://`), and SOCKS4/4a on one port, while
//! transparently chaining through any active desktop system proxy.
//!
//! Proxy-aware tools started by Retty get standard `HTTP_PROXY`/`HTTPS_PROXY`
//! (`http://127.0.0.1:PORT`) and `ALL_PROXY` (`socks5h://127.0.0.1:PORT`)
//! environment variables so every ecosystem (curl, git, pip/uv/requests,
//! npm/node, go, cargo, apt, wget, java) works out of the box.

use std::ops::Range;

/// Ports used by [`default_share_port`].
pub const SHARE_PORT_RANGE: Range<u16> = 20000..30000;

/// Network sharing for one remote machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NetworkShare {
    /// Port of the multi-protocol proxy entry on the remote machine's loopback interface.
    pub remote_port: u16,
    /// Optional local [`crate::proxy::MixedProxy`] port on this desktop.
    /// When `Some(port)`, OpenSSH forwards `127.0.0.1:remote_port -> 127.0.0.1:port`
    /// so HTTP, HTTPS CONNECT, SOCKS5, and SOCKS4/4a all work on `remote_port`.
    /// When `None`, falls back to OpenSSH reverse dynamic SOCKS (`-R 127.0.0.1:remote_port`).
    pub local_proxy_port: Option<u16>,
}

impl NetworkShare {
    pub fn new(remote_port: u16) -> Self {
        Self {
            remote_port,
            local_proxy_port: None,
        }
    }

    pub fn with_local_proxy(remote_port: u16, local_proxy_port: u16) -> Self {
        Self {
            remote_port,
            local_proxy_port: Some(local_proxy_port),
        }
    }

    /// A share on the machine's [`default_share_port`].
    pub fn for_machine(machine_id: &str) -> Self {
        Self::new(default_share_port(machine_id))
    }

    /// Returns a copy bound to a specific local [`crate::proxy::MixedProxy`] port.
    pub fn bound_to(mut self, local_proxy_port: u16) -> Self {
        self.local_proxy_port = Some(local_proxy_port);
        self
    }

    /// Remote listen spec, `127.0.0.1:PORT`.
    pub fn listen_spec(&self) -> String {
        format!("127.0.0.1:{}", self.remote_port)
    }

    /// OpenSSH `-R` argument value (`127.0.0.1:REMOTE:127.0.0.1:LOCAL` when backed by
    /// [`crate::proxy::MixedProxy`], or `127.0.0.1:REMOTE` for legacy dynamic SOCKS).
    pub fn forward_spec(&self) -> String {
        match self.local_proxy_port {
            Some(local) => format!("127.0.0.1:{}:127.0.0.1:{local}", self.remote_port),
            None => self.listen_spec(),
        }
    }

    /// Standard HTTP/HTTPS proxy URL (`http://127.0.0.1:PORT`).
    pub fn http_proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.remote_port)
    }

    /// SOCKS5 URL with local-side DNS resolution (`socks5h://127.0.0.1:PORT`).
    pub fn socks_proxy_url(&self) -> String {
        format!("socks5h://127.0.0.1:{}", self.remote_port)
    }

    /// Primary proxy URL (`http://127.0.0.1:PORT`, accepted alongside `socks5h://` on the same port).
    pub fn proxy_url(&self) -> String {
        self.http_proxy_url()
    }

    /// Arguments for the `ssh` command that owns the connection (normally
    /// the ControlMaster). A failed forward (port taken, `AllowTcpForwarding
    /// no`) only produces a warning instead of killing the session.
    pub fn ssh_args(&self) -> Vec<String> {
        vec![
            "-R".into(),
            self.forward_spec(),
            "-o".into(),
            "ExitOnForwardFailure=no".into(),
        ]
    }

    /// Arguments to add (`enable == true`) or cancel the forward on an
    /// already running ControlMaster, e.g.
    /// `ssh -o ControlPath=… <args> destination`.
    pub fn control_args(&self, enable: bool) -> Vec<String> {
        vec![
            "-O".into(),
            if enable { "forward" } else { "cancel" }.into(),
            "-R".into(),
            self.forward_spec(),
        ]
    }

    /// Proxy environment for processes on the remote machine. Both cases are
    /// set because tools disagree (`curl` honours lower-case `http_proxy`,
    /// while many SDKs read upper-case `HTTPS_PROXY`). `HTTP_PROXY`/`HTTPS_PROXY`
    /// use standard `http://` (compatible with Python `pip`/`requests`, Node/`npm`,
    /// `apt`, `wget`, Go, Rust, Java), while `ALL_PROXY` advertises `socks5h://`
    /// on the exact same mixed port.
    pub fn env(&self) -> Vec<(String, String)> {
        let http = self.http_proxy_url();
        let socks = self.socks_proxy_url();
        let no_proxy = "localhost,127.0.0.1,::1".to_string();
        let mut vars = Vec::with_capacity(8);
        for name in ["HTTP_PROXY", "HTTPS_PROXY"] {
            vars.push((name.to_string(), http.clone()));
            vars.push((name.to_ascii_lowercase(), http.clone()));
        }
        vars.push(("ALL_PROXY".to_string(), socks.clone()));
        vars.push(("all_proxy".to_string(), socks));
        vars.push(("NO_PROXY".to_string(), no_proxy.clone()));
        vars.push(("no_proxy".to_string(), no_proxy));
        vars
    }

    /// `export K='V'; export K2='V2'; ` — POSIX shell (sh, bash, zsh, fish ≥
    /// 3.0) commands with a trailing `"; "`, ready to prefix a remote command.
    pub fn shell_exports(&self) -> String {
        self.env()
            .into_iter()
            .map(|(k, v)| format!("export {k}={}; ", shell_quote(&v)))
            .collect()
    }
}

/// Single-quotes `s` for a POSIX shell: `it's` → `'it'\''s'`.
pub fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// A port in [`SHARE_PORT_RANGE`] derived from `machine_id` with FNV-1a, so
/// it is stable across runs, builds and platforms.
pub fn default_share_port(machine_id: &str) -> u16 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in machine_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let span = u64::from(SHARE_PORT_RANGE.end - SHARE_PORT_RANGE.start);
    SHARE_PORT_RANGE.start + (hash % span) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_args_support_mixed_proxy_and_legacy_dynamic_forward() {
        let legacy = NetworkShare::new(21080);
        assert_eq!(
            legacy.ssh_args(),
            ["-R", "127.0.0.1:21080", "-o", "ExitOnForwardFailure=no"]
        );
        assert_eq!(
            legacy.control_args(true),
            ["-O", "forward", "-R", "127.0.0.1:21080"]
        );

        let mixed = NetworkShare::with_local_proxy(21080, 39123);
        assert_eq!(
            mixed.ssh_args(),
            [
                "-R",
                "127.0.0.1:21080:127.0.0.1:39123",
                "-o",
                "ExitOnForwardFailure=no"
            ]
        );
        assert_eq!(
            mixed.control_args(true),
            ["-O", "forward", "-R", "127.0.0.1:21080:127.0.0.1:39123"]
        );
        assert_eq!(
            mixed.control_args(false),
            ["-O", "cancel", "-R", "127.0.0.1:21080:127.0.0.1:39123"]
        );
        assert_eq!(mixed.http_proxy_url(), "http://127.0.0.1:21080");
        assert_eq!(mixed.socks_proxy_url(), "socks5h://127.0.0.1:21080");
        assert_eq!(mixed.proxy_url(), "http://127.0.0.1:21080");
    }

    #[test]
    fn env_sets_http_for_http_vars_and_socks5h_for_all_proxy() {
        let env = NetworkShare::new(20001).env();
        let get = |k: &str| {
            env.iter()
                .find(|(name, _)| name == k)
                .map(|(_, v)| v.as_str())
                .unwrap_or_else(|| panic!("missing {k}"))
        };
        for k in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"] {
            assert_eq!(get(k), "http://127.0.0.1:20001");
        }
        for k in ["ALL_PROXY", "all_proxy"] {
            assert_eq!(get(k), "socks5h://127.0.0.1:20001");
        }
        assert_eq!(get("NO_PROXY"), "localhost,127.0.0.1,::1");
        assert_eq!(get("no_proxy"), "localhost,127.0.0.1,::1");
        assert_eq!(env.len(), 8);
    }

    #[test]
    fn shell_exports_are_quoted() {
        let exports = NetworkShare::new(20001).shell_exports();
        assert!(exports.contains("export HTTP_PROXY='http://127.0.0.1:20001'; "));
        assert!(exports.contains("export HTTPS_PROXY='http://127.0.0.1:20001'; "));
        assert!(exports.contains("export ALL_PROXY='socks5h://127.0.0.1:20001'; "));
        assert!(exports.contains("export no_proxy='localhost,127.0.0.1,::1'; "));
        assert!(exports.ends_with("; "));
        assert_eq!(exports.matches("export ").count(), 8);
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("$HOME `x` \"y\""), "'$HOME `x` \"y\"'");
    }

    #[cfg(unix)]
    #[test]
    fn shell_exports_evaluate_in_sh() {
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "{}printf '%s|%s|%s' \"$HTTP_PROXY\" \"$ALL_PROXY\" \"$no_proxy\"",
                NetworkShare::new(23456).shell_exports()
            ))
            .output()
            .expect("run sh");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "http://127.0.0.1:23456|socks5h://127.0.0.1:23456|localhost,127.0.0.1,::1"
        );
        let quoted = shell_quote("a'b c\\d");
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf '%s' {quoted}"))
            .output()
            .expect("run sh");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "a'b c\\d");
    }

    #[test]
    fn default_port_is_stable_and_in_range() {
        let a = default_share_port("devbox");
        assert_eq!(a, default_share_port("devbox"));
        assert!(SHARE_PORT_RANGE.contains(&a));
        assert!(SHARE_PORT_RANGE.contains(&default_share_port("")));
        // FNV-1a of "devbox" is fixed; guard against accidental algorithm changes.
        let expected = {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in b"devbox" {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            20000 + (h % 10000) as u16
        };
        assert_eq!(a, expected);
        let distinct: std::collections::HashSet<u16> = (0..50)
            .map(|i| default_share_port(&format!("machine-{i}")))
            .collect();
        assert!(distinct.len() > 40);
        assert_eq!(NetworkShare::for_machine("devbox").remote_port, a);
    }
}
