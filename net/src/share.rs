//! Optional sharing of the local machine's network with a remote machine
//! (design §10).
//!
//! The remote side gets a SOCKS5 entry on its own loopback interface via
//! OpenSSH reverse dynamic forwarding (`-R 127.0.0.1:PORT` without a target,
//! OpenSSH ≥ 7.6 on the client). Proxy-aware tools started by Retty are
//! pointed at it through environment variables. These are pure helpers; the
//! GUI decides when to add the arguments and environment.

use std::ops::Range;

/// Ports used by [`default_share_port`].
pub const SHARE_PORT_RANGE: Range<u16> = 20000..30000;

/// Network sharing for one remote machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NetworkShare {
    /// Port of the SOCKS entry on the remote machine's loopback interface.
    pub remote_port: u16,
}

impl NetworkShare {
    pub fn new(remote_port: u16) -> Self {
        Self { remote_port }
    }

    /// A share on the machine's [`default_share_port`].
    pub fn for_machine(machine_id: &str) -> Self {
        Self::new(default_share_port(machine_id))
    }

    /// Remote listen spec, `127.0.0.1:PORT`.
    pub fn listen_spec(&self) -> String {
        format!("127.0.0.1:{}", self.remote_port)
    }

    /// `socks5h://127.0.0.1:PORT` (`h`: names are resolved by the local side).
    pub fn proxy_url(&self) -> String {
        format!("socks5h://127.0.0.1:{}", self.remote_port)
    }

    /// Arguments for the `ssh` command that owns the connection (normally
    /// the ControlMaster). A failed forward (port taken, `AllowTcpForwarding
    /// no`) only produces a warning instead of killing the session.
    pub fn ssh_args(&self) -> Vec<String> {
        vec![
            "-R".into(),
            self.listen_spec(),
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
            self.listen_spec(),
        ]
    }

    /// Proxy environment for processes on the remote machine. Both cases are
    /// set because tools disagree (curl only honours lower-case
    /// `http_proxy`); curl and most libcurl/Go/Python clients accept a
    /// `socks5h://` URL in the HTTP(S) proxy variables.
    pub fn env(&self) -> Vec<(String, String)> {
        let proxy = self.proxy_url();
        let no_proxy = "localhost,127.0.0.1,::1".to_string();
        let mut vars = Vec::with_capacity(8);
        for name in ["ALL_PROXY", "HTTP_PROXY", "HTTPS_PROXY"] {
            vars.push((name.to_string(), proxy.clone()));
            vars.push((name.to_ascii_lowercase(), proxy.clone()));
        }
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
    fn ssh_args_request_reverse_dynamic_forward() {
        let share = NetworkShare::new(21080);
        assert_eq!(
            share.ssh_args(),
            ["-R", "127.0.0.1:21080", "-o", "ExitOnForwardFailure=no"]
        );
        assert_eq!(
            share.control_args(true),
            ["-O", "forward", "-R", "127.0.0.1:21080"]
        );
        assert_eq!(
            share.control_args(false),
            ["-O", "cancel", "-R", "127.0.0.1:21080"]
        );
        assert_eq!(share.proxy_url(), "socks5h://127.0.0.1:21080");
    }

    #[test]
    fn env_sets_both_cases() {
        let env = NetworkShare::new(20001).env();
        let get = |k: &str| {
            env.iter()
                .find(|(name, _)| name == k)
                .map(|(_, v)| v.as_str())
                .unwrap_or_else(|| panic!("missing {k}"))
        };
        for k in [
            "ALL_PROXY",
            "all_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
        ] {
            assert_eq!(get(k), "socks5h://127.0.0.1:20001");
        }
        assert_eq!(get("NO_PROXY"), "localhost,127.0.0.1,::1");
        assert_eq!(get("no_proxy"), "localhost,127.0.0.1,::1");
        assert_eq!(env.len(), 8);
    }

    #[test]
    fn shell_exports_are_quoted() {
        let exports = NetworkShare::new(20001).shell_exports();
        assert!(exports.starts_with("export ALL_PROXY='socks5h://127.0.0.1:20001'; "));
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
                "{}printf '%s|%s' \"$ALL_PROXY\" \"$no_proxy\"",
                NetworkShare::new(23456).shell_exports()
            ))
            .output()
            .expect("run sh");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "socks5h://127.0.0.1:23456|localhost,127.0.0.1,::1"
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
            let mut h: u64 = 0xcbf29ce484222325;
            for b in b"devbox" {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x100000001b3);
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
