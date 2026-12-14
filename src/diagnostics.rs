//! Privacy-preserving connection diagnostics.
//!
//! Raw transport errors can contain destinations, commands, authentication
//! URLs or environment values. Keep only a stage, an OS error category and
//! process exit metadata. A redacted summary is produced only on demand.

use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionStage {
    AddressResolution,
    PortUnreachable,
    SshAuthentication,
    ServiceStart,
    VersionMismatch,
    ChannelInterrupted,
    SessionMissing,
    ProcessExit,
}

impl ConnectionStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::AddressResolution => "address_resolution",
            Self::PortUnreachable => "port_unreachable",
            Self::SshAuthentication => "ssh_authentication",
            Self::ServiceStart => "service_start",
            Self::VersionMismatch => "version_mismatch",
            Self::ChannelInterrupted => "channel_interrupted",
            Self::SessionMissing => "session_missing",
            Self::ProcessExit => "process_exit",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::AddressResolution => "SSH address resolution failed",
            Self::PortUnreachable => "SSH port is unreachable",
            // Keep this standard phrase recognizable to the existing recovery
            // policy, which must stop automatic retries for login failures.
            Self::SshAuthentication => "SSH authentication failed: Permission denied",
            Self::ServiceStart => "session service could not be started",
            Self::VersionMismatch => "session service version mismatch",
            Self::ChannelInterrupted => "session channel interrupted",
            Self::SessionMissing => "session no longer exists",
            Self::ProcessExit => "session process exited",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryAction {
    Retry,
    Authenticate,
    NewSession,
}

impl RecoveryAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Authenticate => "authenticate",
            Self::NewSession => "new_session",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessExit {
    pub code: Option<u32>,
    pub signal: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectionDiagnostic {
    stage: ConnectionStage,
    io_category: Option<&'static str>,
    exit: Option<ProcessExit>,
}

impl ConnectionDiagnostic {
    pub(crate) fn new(stage: ConnectionStage) -> Self {
        Self {
            stage,
            io_category: None,
            exit: None,
        }
    }

    pub(crate) fn from_io(stage: ConnectionStage, error: &io::Error) -> Self {
        let io_category = match error.kind() {
            io::ErrorKind::NotFound => "not_found",
            io::ErrorKind::PermissionDenied => "permission_denied",
            io::ErrorKind::ConnectionRefused => "connection_refused",
            io::ErrorKind::ConnectionReset => "connection_reset",
            io::ErrorKind::ConnectionAborted => "connection_aborted",
            io::ErrorKind::NotConnected => "not_connected",
            io::ErrorKind::TimedOut => "timed_out",
            io::ErrorKind::UnexpectedEof => "unexpected_eof",
            io::ErrorKind::BrokenPipe => "broken_pipe",
            _ => "other",
        };
        Self {
            stage,
            io_category: Some(io_category),
            exit: None,
        }
    }

    /// Classifies an external error without retaining its potentially sensitive text.
    pub(crate) fn from_message(message: &str) -> Self {
        let text = message.to_ascii_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
        let stage = if has(&[
            "permission denied",
            "authentication failed",
            "authentication failures",
            "host key verification failed",
            "remote host identification has changed",
            "sign_and_send_pubkey",
            "no supported authentication methods",
        ]) {
            ConnectionStage::SshAuthentication
        } else if has(&[
            "could not resolve",
            "name or service not known",
            "temporary failure in name resolution",
            "nodename nor servname",
            "address resolution failed",
        ]) {
            ConnectionStage::AddressResolution
        } else if has(&[
            "version mismatch",
            "compatible protocol",
            "daemon build",
            "older version of retty",
            "protocol version",
        ]) {
            ConnectionStage::VersionMismatch
        } else if has(&["session process exited"]) {
            ConnectionStage::ProcessExit
        } else if has(&[
            "session no longer",
            "session missing",
            "session lost",
            "no longer available in the daemon",
        ]) {
            ConnectionStage::SessionMissing
        } else if has(&[
            "connection refused",
            "no route to host",
            "network is unreachable",
            "connection timed out",
            "operation timed out",
            "port is unreachable",
        ]) {
            ConnectionStage::PortUnreachable
        } else if has(&[
            "could not start",
            "startup failed",
            "startup timed out",
            "service could not be started",
            "installation failed",
            "no such file or directory",
        ]) {
            ConnectionStage::ServiceStart
        } else {
            ConnectionStage::ChannelInterrupted
        };
        Self::new(stage)
    }

    pub(crate) fn for_status(
        status: &crate::terminal::SessionStatus,
        remote: bool,
    ) -> Option<Self> {
        use crate::terminal::SessionStatus;
        match status {
            SessionStatus::Lost(message) => Some(Self::from_message(message)),
            SessionStatus::Exited(code) => Some(Self::process_exit(remote, *code, None)),
            SessionStatus::Missing => Some(Self::new(ConnectionStage::SessionMissing)),
            SessionStatus::Running | SessionStatus::Connecting(_) | SessionStatus::Dormant => None,
        }
    }

    pub(crate) fn process_exit(remote: bool, code: Option<u32>, signal: Option<&str>) -> Self {
        let stage = if remote && code == Some(255) {
            ConnectionStage::ChannelInterrupted
        } else {
            ConnectionStage::ProcessExit
        };
        let signal = signal.filter(|signal| {
            !signal.is_empty()
                && signal.len() <= 32
                && signal
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        });
        Self {
            stage,
            io_category: None,
            exit: Some(ProcessExit {
                code,
                signal: signal.map(str::to_owned),
            }),
        }
    }

    pub(crate) fn stage(&self) -> ConnectionStage {
        self.stage
    }

    pub(crate) fn exit(&self) -> Option<&ProcessExit> {
        self.exit.as_ref()
    }

    pub(crate) fn actions(&self) -> &'static [RecoveryAction] {
        const RETRY: &[RecoveryAction] = &[RecoveryAction::Retry];
        const AUTHENTICATE: &[RecoveryAction] = &[RecoveryAction::Authenticate];
        const NEW_SESSION: &[RecoveryAction] = &[RecoveryAction::NewSession];
        match self.stage {
            ConnectionStage::SshAuthentication => AUTHENTICATE,
            ConnectionStage::SessionMissing | ConnectionStage::ProcessExit => NEW_SESSION,
            _ => RETRY,
        }
    }

    /// Safe for displaying as connection details. No source error is retained.
    pub(crate) fn message(&self) -> String {
        let mut message = self.stage.message().to_owned();
        if let Some(category) = self.io_category {
            message.push_str(&format!(" ({category})"));
        }
        if let Some(exit) = &self.exit {
            if let Some(code) = exit.code {
                message.push_str(&format!(" (exit code {code})"));
            }
            if let Some(signal) = &exit.signal {
                message.push_str(&format!(" (signal {signal})"));
            }
        }
        message
    }

    /// Explicit, user-initiated export payload. It contains no free-form source text.
    pub(crate) fn redacted_summary(&self) -> String {
        let actions = self
            .actions()
            .iter()
            .map(|action| action.as_str())
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "stage={}; io={}; exit_code={}; signal={}; actions={actions}",
            self.stage.as_str(),
            self.io_category.unwrap_or("none"),
            self.exit
                .as_ref()
                .and_then(|exit| exit.code)
                .map_or_else(|| "none".into(), |code| code.to_string()),
            self.exit
                .as_ref()
                .and_then(|exit| exit.signal.as_deref())
                .unwrap_or("none"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_stages_without_keeping_sensitive_source_text() {
        let secret = "test-token-7f3c";
        let url = "https://example.test/authorize?token=test-token-7f3c";
        let cases = [
            (
                "Could not resolve hostname example.test",
                ConnectionStage::AddressResolution,
            ),
            (
                "ssh: connect to host example.test port 22: Connection refused",
                ConnectionStage::PortUnreachable,
            ),
            (
                "user@example.test: Permission denied (publickey)",
                ConnectionStage::SshAuthentication,
            ),
            ("PTY holder startup failed", ConnectionStage::ServiceStart),
            ("session process exited", ConnectionStage::ProcessExit),
            (
                "The server did not respond with a compatible protocol",
                ConnectionStage::VersionMismatch,
            ),
            (
                "Connection reset by peer",
                ConnectionStage::ChannelInterrupted,
            ),
            (
                "Session no longer available in the daemon",
                ConnectionStage::SessionMissing,
            ),
        ];
        for (source, stage) in cases {
            let diagnostic = ConnectionDiagnostic::from_message(&format!("{source}: {url}"));
            assert_eq!(diagnostic.stage(), stage);
            assert!(!diagnostic.message().contains(secret));
            assert!(!diagnostic.redacted_summary().contains(secret));
            assert!(!diagnostic.redacted_summary().contains("https://"));
        }
    }

    #[test]
    fn authentication_requires_action_instead_of_automatic_retry() {
        let diagnostic = ConnectionDiagnostic::from_message("Too many authentication failures");
        assert_eq!(diagnostic.stage(), ConnectionStage::SshAuthentication);
        assert_eq!(diagnostic.actions(), &[RecoveryAction::Authenticate]);
        assert!(crate::deploy::needs_login(&diagnostic.message()));
    }

    #[test]
    fn exit_and_transport_details_are_bounded_and_redacted() {
        let exited = ConnectionDiagnostic::process_exit(false, Some(17), Some("SIGTERM"));
        assert_eq!(exited.stage(), ConnectionStage::ProcessExit);
        assert_eq!(exited.actions(), &[RecoveryAction::NewSession]);
        assert_eq!(exited.exit().unwrap().code, Some(17));
        assert_eq!(exited.exit().unwrap().signal.as_deref(), Some("SIGTERM"));
        assert!(exited.redacted_summary().contains("exit_code=17"));

        let disconnected = ConnectionDiagnostic::process_exit(true, Some(255), None);
        assert_eq!(disconnected.stage(), ConnectionStage::ChannelInterrupted);
        assert_eq!(disconnected.actions(), &[RecoveryAction::Retry]);

        let unsafe_signal = ConnectionDiagnostic::process_exit(
            false,
            None,
            Some("SIGTERM https://example.test/?token=test-token-7f3c"),
        );
        assert_eq!(unsafe_signal.exit().unwrap().signal, None);
        assert!(!unsafe_signal.redacted_summary().contains("test-token"));

        let io = ConnectionDiagnostic::from_io(
            ConnectionStage::PortUnreachable,
            &io::Error::new(io::ErrorKind::ConnectionRefused, "token must not survive"),
        );
        assert_eq!(io.message(), "SSH port is unreachable (connection_refused)");
        assert!(!io.redacted_summary().contains("token"));
    }
}
