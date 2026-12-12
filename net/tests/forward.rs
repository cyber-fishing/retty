//! Integration tests for `retty_net::forward`, using local TCP servers.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use retty_net::{Connector, ForwardManager, Mapping, RemoteStream, TcpConnector};

const LONG: Duration = Duration::from_secs(3600);

/// Echo server: echoes until EOF, then closes.
fn echo_server() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            thread::spawn(move || {
                let mut reader = stream.try_clone().unwrap();
                let _ = io::copy(&mut reader, &mut stream);
            });
        }
    });
    port
}

/// A port that nothing listens on (bound and released).
fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Pretends to be a remote machine: every target is served by `to`.
struct Redirect {
    to: SocketAddr,
}

impl Connector for Redirect {
    fn connect(&self, _host: &str, _port: u16) -> io::Result<RemoteStream> {
        RemoteStream::from_tcp(TcpStream::connect(self.to)?)
    }
}

fn redirect_to(port: u16) -> Arc<dyn Connector> {
    Arc::new(Redirect {
        to: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
    })
}

fn connect(mapping: &Mapping) -> TcpStream {
    let stream = TcpStream::connect(mapping.local_addr()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
}

fn round_trip(stream: &mut TcpStream, message: &[u8]) {
    stream.write_all(message).unwrap();
    let mut got = vec![0u8; message.len()];
    stream.read_exact(&mut got).unwrap();
    assert_eq!(got, message);
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn refused(port: u16) -> bool {
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err()
}

/// The peer closed or reset: reads give EOF or an error other than a timeout.
fn assert_closed(stream: &mut TcpStream) {
    let mut buf = [0u8; 16];
    match stream.read(&mut buf) {
        Ok(0) => {}
        Ok(n) => panic!("unexpected {n} bytes"),
        Err(e) => assert!(
            !matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ),
            "connection still open: {e}"
        ),
    }
}

#[test]
fn forwards_bytes_both_ways() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let mapping = manager
        .ensure("local", Arc::new(TcpConnector), "127.0.0.1", echo)
        .unwrap();
    // A local connector never reuses the target port (it would loop).
    assert_ne!(mapping.local_port, echo);

    let mut stream = connect(&mapping);
    round_trip(&mut stream, b"hello");

    // A larger payload, written and read concurrently.
    let payload: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
    let mut writer = stream.try_clone().unwrap();
    let sent = payload.clone();
    let write_thread = thread::spawn(move || writer.write_all(&sent).unwrap());
    let mut got = vec![0u8; payload.len()];
    stream.read_exact(&mut got).unwrap();
    write_thread.join().unwrap();
    assert_eq!(got, payload);

    let snapshot = manager.get(mapping.id).unwrap();
    assert_eq!(snapshot.active_connections, 1);
    assert_eq!(snapshot.total_connections, 1);
    assert_eq!(snapshot.last_error, None);

    // Half-close from the client: the echo server sees EOF and closes, and
    // the connection is accounted as finished.
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    assert_closed(&mut stream);
    wait_until("connection to finish", || {
        manager.get(mapping.id).unwrap().active_connections == 0
    });
}

#[test]
fn prefers_remote_port_and_falls_back_when_taken() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);

    let wanted = free_port();
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", wanted)
        .unwrap();
    assert_eq!(mapping.local_port, wanted);
    round_trip(&mut connect(&mapping), b"same port");

    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let taken_port = taken.local_addr().unwrap().port();
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", taken_port)
        .unwrap();
    assert_ne!(mapping.local_port, taken_port);
    assert_eq!(mapping.remote_port, taken_port);
    round_trip(&mut connect(&mapping), b"fallback");
}

#[test]
fn repeated_ensure_reuses_mapping() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let first = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    thread::sleep(Duration::from_millis(20));
    let second = manager
        .ensure("devbox", redirect_to(echo), "LOCALHOST", first.remote_port)
        .unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(second.local_port, first.local_port);
    assert!(second.last_used > first.last_used);
    assert_eq!(manager.list().len(), 1);

    // Same port on another machine or host is a different mapping.
    let other_machine = manager
        .ensure("other", redirect_to(echo), "localhost", first.remote_port)
        .unwrap();
    let other_host = manager
        .ensure("devbox", redirect_to(echo), "127.0.0.1", first.remote_port)
        .unwrap();
    assert_ne!(other_machine.id, first.id);
    assert_ne!(other_host.id, first.id);
    assert_ne!(other_machine.local_port, first.local_port);
    assert_eq!(manager.list().len(), 3);
}

#[test]
fn concurrent_ensure_creates_one_listener() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let port = free_port();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let manager = manager.clone();
            thread::spawn(move || {
                manager
                    .ensure("devbox", redirect_to(echo), "localhost", port)
                    .unwrap()
            })
        })
        .collect();
    let results: Vec<Mapping> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(results.iter().all(|m| m.id == results[0].id));
    assert!(
        results
            .iter()
            .all(|m| m.local_port == results[0].local_port)
    );
    assert_eq!(manager.list().len(), 1);
}

#[test]
fn idle_mapping_is_reaped_after_lease() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(Duration::from_millis(100), None);
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    assert!(manager.reap().is_empty(), "reaped before the lease ended");
    thread::sleep(Duration::from_millis(150));
    let reaped = manager.reap();
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].id, mapping.id);
    assert!(manager.list().is_empty());
    wait_until("listener to close", || refused(mapping.local_port));
    assert!(!manager.close(mapping.id));
}

#[test]
fn open_connection_prevents_reaping() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(Duration::from_millis(100), None);
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    let mut stream = connect(&mapping);
    round_trip(&mut stream, b"websocket-ish");

    thread::sleep(Duration::from_millis(250));
    assert!(manager.reap().is_empty());
    assert_eq!(manager.get(mapping.id).unwrap().active_connections, 1);
    // Still usable after the lease.
    round_trip(&mut stream, b"still alive");

    drop(stream);
    wait_until("connection to finish", || {
        manager.get(mapping.id).unwrap().active_connections == 0
    });
    // Closing the connection counts as use: a full lease starts now.
    assert!(manager.reap().is_empty());
    thread::sleep(Duration::from_millis(150));
    assert_eq!(manager.reap().len(), 1);
}

#[test]
fn pinned_mapping_is_not_reaped() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(Duration::from_millis(50), None);
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    assert!(manager.set_pinned(mapping.id, true));
    assert!(manager.get(mapping.id).unwrap().pinned);
    thread::sleep(Duration::from_millis(120));
    assert!(manager.reap().is_empty());

    assert!(manager.set_pinned(mapping.id, false));
    assert!(manager.reap().is_empty(), "unpinning starts a fresh lease");
    thread::sleep(Duration::from_millis(120));
    assert_eq!(manager.reap().len(), 1);
    assert!(!manager.set_pinned(mapping.id, true));
}

#[test]
fn background_reaper_runs() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(
        Duration::from_millis(50),
        Some(Duration::from_millis(20)),
    );
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    wait_until("background reap", || manager.list().is_empty());
    wait_until("listener to close", || refused(mapping.local_port));
}

#[test]
fn close_aborts_active_connections() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    let mut stream = connect(&mapping);
    round_trip(&mut stream, b"before close");

    assert!(manager.close(mapping.id));
    assert!(!manager.close(mapping.id));
    assert!(manager.list().is_empty());
    assert_closed(&mut stream);
    wait_until("listener to close", || refused(mapping.local_port));
}

#[test]
fn close_machine_only_closes_that_machine() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let a = manager
        .ensure("a", redirect_to(echo), "localhost", free_port())
        .unwrap();
    let b = manager
        .ensure("b", redirect_to(echo), "localhost", free_port())
        .unwrap();
    let closed = manager.close_machine("a");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].id, a.id);
    let left = manager.list();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, b.id);
    round_trip(&mut connect(&b), b"b survives");
}

#[test]
fn error_recorded_when_target_is_down() {
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let down = free_port();
    let mapping = manager
        .ensure("local", Arc::new(TcpConnector), "127.0.0.1", down)
        .unwrap();
    let mut stream = connect(&mapping);
    assert_closed(&mut stream);
    wait_until("error to be recorded", || {
        manager.get(mapping.id).unwrap().last_error.is_some()
    });
    let snapshot = manager.get(mapping.id).unwrap();
    let error = snapshot.last_error.unwrap();
    assert!(error.contains(&format!("127.0.0.1:{down}")), "{error}");
    assert_eq!(snapshot.total_connections, 1);
    wait_until("connection to finish", || {
        manager.get(mapping.id).unwrap().active_connections == 0
    });

    let probe = manager.probe(mapping.id, Duration::from_millis(100));
    assert!(probe.is_err());
}

#[test]
fn probe_succeeds_and_clears_error() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let mapping = manager
        .ensure("local", Arc::new(TcpConnector), "127.0.0.1", echo)
        .unwrap();
    manager
        .probe(mapping.id, Duration::from_millis(50))
        .unwrap();
    assert_eq!(manager.get(mapping.id).unwrap().last_error, None);
    assert!(manager.probe(9999, Duration::ZERO).is_err());
}

#[test]
fn ensure_refreshes_connector() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let port = free_port();
    let dead = redirect_to(free_port());
    let mapping = manager.ensure("devbox", dead, "localhost", port).unwrap();
    // Re-ensuring after a "reconnect" swaps in the new connector.
    manager
        .ensure("devbox", redirect_to(echo), "localhost", port)
        .unwrap();
    round_trip(&mut connect(&mapping), b"new connector");
}

#[test]
fn shutdown_and_drop_close_everything() {
    let echo = echo_server();
    let manager = ForwardManager::with_reap_interval(LONG, None);
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    manager.shutdown();
    assert!(manager.list().is_empty());
    wait_until("listener to close", || refused(mapping.local_port));
    assert!(
        manager
            .ensure("devbox", redirect_to(echo), "localhost", free_port())
            .is_err()
    );

    let manager = ForwardManager::new(LONG);
    let clone = manager.clone();
    let mapping = manager
        .ensure("devbox", redirect_to(echo), "localhost", free_port())
        .unwrap();
    drop(manager);
    // Still alive through the clone.
    round_trip(&mut connect(&mapping), b"clone keeps it");
    drop(clone);
    wait_until("listener to close after drop", || {
        refused(mapping.local_port)
    });
}

#[cfg(unix)]
mod child_process {
    use super::*;
    use std::process::{Command, Stdio};

    /// Runs a shell snippet as the "remote" stream, like `ssh -W` would.
    struct Shell(&'static str);

    impl Connector for Shell {
        fn connect(&self, _host: &str, _port: u16) -> io::Result<RemoteStream> {
            let child = Command::new("sh")
                .arg("-c")
                .arg(self.0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            RemoteStream::from_child(child)
        }
    }

    #[test]
    fn forwards_through_child_pipes() {
        let manager = ForwardManager::with_reap_interval(LONG, None);
        let mapping = manager
            .ensure(
                "devbox",
                Arc::new(Shell("exec cat")),
                "localhost",
                free_port(),
            )
            .unwrap();
        let mut stream = connect(&mapping);
        round_trip(&mut stream, b"through cat");
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        assert_closed(&mut stream);
        wait_until("connection to finish", || {
            manager.get(mapping.id).unwrap().active_connections == 0
        });
        assert_eq!(manager.get(mapping.id).unwrap().last_error, None);
    }

    #[test]
    fn records_child_stderr_on_failure() {
        let manager = ForwardManager::with_reap_interval(LONG, None);
        let script = "echo 'channel 0: open failed: connect failed: Connection refused' >&2; \
                      echo 'stdio forwarding failed' >&2; exit 255";
        let mapping = manager
            .ensure("devbox", Arc::new(Shell(script)), "localhost", free_port())
            .unwrap();
        let mut stream = connect(&mapping);
        assert_closed(&mut stream);
        wait_until("error to be recorded", || {
            manager.get(mapping.id).unwrap().last_error.is_some()
        });
        let error = manager.get(mapping.id).unwrap().last_error.unwrap();
        assert!(error.contains("refused"), "{error}");
        assert!(error.contains("stdio forwarding failed"), "{error}");

        let probe = manager
            .probe(mapping.id, Duration::from_secs(2))
            .unwrap_err();
        assert!(probe.to_string().contains("refused"), "{probe}");
    }

    #[test]
    fn close_kills_long_running_child() {
        let manager = ForwardManager::with_reap_interval(LONG, None);
        let mapping = manager
            .ensure(
                "devbox",
                Arc::new(Shell("printf ready; exec sleep 600")),
                "localhost",
                free_port(),
            )
            .unwrap();
        let mut stream = connect(&mapping);
        let mut ready = [0u8; 5];
        stream.read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"ready");
        assert!(manager.close(mapping.id));
        assert_closed(&mut stream);
    }
}
