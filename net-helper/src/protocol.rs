//! Minimal JSON-line Unix domain socket RPC protocol between unprivileged
//! `retty-daemon` and the optional Linux privileged `retty-net-helper`.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use serde::{Deserialize, Serialize};

pub const DEFAULT_HELPER_SOCKET: &str = "/run/retty-net-helper/helper.sock";
pub const DEFAULT_CGROUP_ROOT: &str = "/sys/fs/cgroup/retty.slice";
pub const DEFAULT_BPF_PIN_DIR: &str = "/sys/fs/bpf/retty_net";
pub const DEFAULT_BPF_OBJ_PATH: &str = "/usr/lib/retty-net-helper/retty_cgroup_redirect.o";

/// Stable source-hashed build identity (`<semver>+helper.<proto>+<sha256>`).
pub fn build_id() -> &'static str {
    concat!(
        env!("CARGO_PKG_VERSION"),
        "+helper.2+",
        env!("RETTY_HELPER_BUILD_FINGERPRINT")
    )
}

/// Maximum accepted JSON-line request length (bytes) to defend against memory exhaustion.
pub const MAX_RPC_LINE_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HelperRequest {
    Ping,
    AttachSession {
        session_id: String,
        pid: u32,
        bridge_port: u16,
        dns_port: u16,
        #[serde(default)]
        bridge6_port: u16,
        #[serde(default)]
        dns6_port: u16,
        #[serde(default)]
        block_ipv6: bool,
    },
    DetachSession {
        session_id: String,
    },
    LookupOrigDst {
        client_port: u16,
        #[serde(default)]
        family: Option<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HelperResponse {
    Pong {
        version: String,
        #[serde(default)]
        build: String,
        ebpf_ready: bool,
        #[serde(default)]
        ipv6_ready: bool,
        cgroup_root: String,
    },
    Attached {
        cgroup_id: u64,
        #[serde(default)]
        ipv6_active: bool,
    },
    Detached,
    OrigDst {
        ip: String,
        port: u16,
        #[serde(default)]
        cgroup_id: u64,
    },
    Error {
        message: String,
    },
}

/// Validates a session ID before embedding it in a cgroup leaf directory name.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_validation_blocks_path_traversal_and_empty_ids() {
        assert!(valid_session_id("550e8400-e29b-41d4-a716-446655440000"));
        assert!(valid_session_id("sess_1"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("../etc"));
        assert!(!valid_session_id("a/b"));
        assert!(!valid_session_id("a b"));
        assert!(!valid_session_id(&"x".repeat(65)));
    }

    #[test]
    fn rpc_messages_round_trip_json_and_remain_backwards_compatible() {
        let req = HelperRequest::AttachSession {
            session_id: "sess-1".into(),
            pid: 1234,
            bridge_port: 41000,
            dns_port: 41001,
            bridge6_port: 41002,
            dns6_port: 41003,
            block_ipv6: false,
        };
        let wire = serde_json::to_string(&req).unwrap();
        assert_eq!(serde_json::from_str::<HelperRequest>(&wire).unwrap(), req);

        // Older v1 AttachSession JSON without IPv6 fields still decodes cleanly.
        let legacy = r#"{"op":"attach_session","session_id":"s1","pid":42,"bridge_port":41000,"dns_port":41001}"#;
        let parsed: HelperRequest = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            parsed,
            HelperRequest::AttachSession {
                session_id: "s1".into(),
                pid: 42,
                bridge_port: 41000,
                dns_port: 41001,
                bridge6_port: 0,
                dns6_port: 0,
                block_ipv6: false,
            }
        );

        let resp = HelperResponse::OrigDst {
            ip: "2001:2:0:7e77::1".into(),
            port: 443,
            cgroup_id: 99,
        };
        let rwire = serde_json::to_string(&resp).unwrap();
        assert_eq!(
            serde_json::from_str::<HelperResponse>(&rwire).unwrap(),
            resp
        );
        assert!(build_id().contains("+helper.2+"));
    }
}
