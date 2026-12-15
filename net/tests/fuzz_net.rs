//! Deterministic randomized chaos, fault-injection, and protocol fuzz tests for `retty-net`.
//!
//! Runs cross-platform on Linux, Windows, and macOS.
//!
//! Tune depth via environment variables:
//! - `RETTY_FUZZ_SEED=<u64>`    replay one specific seed
//! - `RETTY_FUZZ_SEEDS=<usize>` number of seeds (default: 4)
//! - `RETTY_FUZZ_STEPS=<usize>` operations per seed (default: 40)

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use retty_net::relay::{AgentConfig, RelayAgent, RelayServer};
use retty_net::{MixedProxy, UpstreamProxy, links, relay};
use sha2::{Digest, Sha256};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next() as usize) % upper
        }
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next() & 0xff) as u8).collect()
    }
}

fn spawn_echo_server() -> (SocketAddr, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                    thread::spawn(move || {
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = stream.read(&mut buf) {
                            if n == 0 || stream.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (addr, stop, handle)
}

fn spawn_http_echo_server() -> (SocketAddr, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                    thread::spawn(move || {
                        let mut req = Vec::new();
                        let mut buf = [0u8; 1024];
                        while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 8192 {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => return,
                                Ok(n) => req.extend_from_slice(&buf[..n]),
                            }
                        }
                        let first = String::from_utf8_lossy(&req)
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_owned();
                        let path = first.split_whitespace().nth(1).unwrap_or("/");
                        let body = format!("OK:{path}");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (addr, stop, handle)
}

fn write_chunked(stream: &mut TcpStream, data: &[u8], rng: &mut Rng) -> io::Result<()> {
    let mut off = 0;
    while off < data.len() {
        let n = 1 + rng.range((data.len() - off).min(23));
        stream.write_all(&data[off..off + n])?;
        off += n;
    }
    Ok(())
}

fn verify_echo_tunnel(mut stream: TcpStream, payload: &[u8], rng: &mut Rng, label: &str) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write_chunked(&mut stream, payload, rng)
        .unwrap_or_else(|e| panic!("{label}: write failed: {e}"));
    let _ = stream.shutdown(Shutdown::Write);
    let mut echoed = vec![0u8; payload.len()];
    stream
        .read_exact(&mut echoed)
        .unwrap_or_else(|e| panic!("{label}: read_exact failed: {e}"));
    assert_eq!(
        Sha256::digest(&echoed),
        Sha256::digest(payload),
        "{label}: payload SHA-256 mismatch"
    );
}

fn read_http_status_line(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") && buf.len() < 4096 {
        stream.read_exact(&mut byte).unwrap();
        buf.push(byte[0]);
    }
    String::from_utf8_lossy(&buf)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}

fn send_garbage_connection(addr: SocketAddr, bytes: &[u8], chunked: bool, seed: u64) {
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    if chunked {
        let mut rng = Rng::new(seed ^ 0x55aa);
        let _ = write_chunked(&mut s, bytes, &mut rng);
    } else {
        let _ = s.write_all(bytes);
    }
    let _ = s.shutdown(Shutdown::Write);
    let mut drain = [0u8; 256];
    let _ = s.read(&mut drain);
}

fn seeds_and_steps(default_seeds: usize, default_steps: usize) -> (Vec<u64>, usize) {
    let steps: usize = std::env::var("RETTY_FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_steps);

    if let Ok(single) = std::env::var("RETTY_FUZZ_SEED")
        && let Ok(seed) = single.parse::<u64>()
    {
        return (vec![seed], steps);
    }

    let count: usize = std::env::var("RETTY_FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_seeds);
    let seeds = (0..count)
        .map(|i| {
            0x0000_beef_0000_0001u64.wrapping_add((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        })
        .collect();
    (seeds, steps)
}

#[test]
fn mixed_proxy_randomized_chaos_and_integrity() {
    let (echo_addr, echo_stop, echo_handle) = spawn_echo_server();
    let (http_addr, http_stop, http_handle) = spawn_http_echo_server();
    let mut proxy = MixedProxy::start_direct().expect("start MixedProxy");
    let proxy_addr = proxy.local_addr();

    let (seeds, steps) = seeds_and_steps(4, 36);
    for seed in seeds {
        let mut rng = Rng::new(seed);
        for step in 0..steps {
            match rng.range(10) {
                // Adversarial / malformed / truncated / oversized connections
                0..=4 => {
                    let payload = match rng.range(7) {
                        0 => vec![], // immediate EOF
                        1 => {
                            let n = 1 + rng.range(256);
                            rng.bytes(n)
                        }
                        2 => vec![0x05, 0x01], // truncated SOCKS5 greeting
                        3 => vec![0x05, 0x01, 0x00, 0x05, 0x01, 0x00, 0x03, 0xff, b'a'], // truncated domain
                        4 => vec![0x04, 0x01, 0x00, 0x50, 127, 0, 0, 1], // missing NUL in SOCKS4
                        5 => b"CONNECT :0 HTTP/1.1\r\nHost: bad\r\n\r\n".to_vec(),
                        _ => {
                            // Oversized HTTP header (> 64 KiB) without terminator
                            let mut big = b"GET http://127.0.0.1/big HTTP/1.1\r\nX-Pad: ".to_vec();
                            big.resize(70 * 1024, b'A');
                            big
                        }
                    };
                    let chunked = payload.len() < 512 && rng.range(2) == 0;
                    send_garbage_connection(proxy_addr, &payload, chunked, seed ^ (step as u64));
                }
                // Valid SOCKS5 IPv4 or domain tunnel with chunked binary payload
                5 => {
                    let mut s =
                        TcpStream::connect_timeout(&proxy_addr, Duration::from_secs(3)).unwrap();
                    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
                    write_chunked(&mut s, &[0x05, 0x01, 0x00], &mut rng).unwrap();
                    let mut greeting = [0u8; 2];
                    s.read_exact(&mut greeting).unwrap();
                    assert_eq!(
                        greeting,
                        [0x05, 0x00],
                        "seed={seed} step={step}: socks5 greeting"
                    );

                    let port = echo_addr.port().to_be_bytes();
                    let req = if rng.range(2) == 0 {
                        vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1, port[0], port[1]]
                    } else {
                        let host = b"127.0.0.1";
                        let mut r = vec![0x05, 0x01, 0x00, 0x03, host.len() as u8];
                        r.extend_from_slice(host);
                        r.extend_from_slice(&port);
                        r
                    };
                    write_chunked(&mut s, &req, &mut rng).unwrap();
                    let mut reply = [0u8; 10];
                    s.read_exact(&mut reply).unwrap();
                    assert_eq!(
                        reply[1], 0x00,
                        "seed={seed} step={step}: socks5 connect failed"
                    );

                    let n = 64 + rng.range(2048);
                    let data = rng.bytes(n);
                    verify_echo_tunnel(
                        s,
                        &data,
                        &mut rng,
                        &format!("socks5 seed={seed} step={step}"),
                    );
                }
                // Valid SOCKS4 / SOCKS4a tunnel
                6 => {
                    let mut s =
                        TcpStream::connect_timeout(&proxy_addr, Duration::from_secs(3)).unwrap();
                    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
                    let port = echo_addr.port().to_be_bytes();
                    let req = if rng.range(2) == 0 {
                        vec![0x04, 0x01, port[0], port[1], 127, 0, 0, 1, 0x00]
                    } else {
                        let mut r = vec![0x04, 0x01, port[0], port[1], 0, 0, 0, 1, b'u', 0x00];
                        r.extend_from_slice(b"localhost\0");
                        r
                    };
                    write_chunked(&mut s, &req, &mut rng).unwrap();
                    let mut reply = [0u8; 8];
                    s.read_exact(&mut reply).unwrap();
                    assert_eq!(reply[1], 0x5a, "seed={seed} step={step}: socks4 rejected");

                    let n = 64 + rng.range(1024);
                    let data = rng.bytes(n);
                    verify_echo_tunnel(
                        s,
                        &data,
                        &mut rng,
                        &format!("socks4 seed={seed} step={step}"),
                    );
                }
                // Valid HTTP CONNECT tunnel
                7 => {
                    let mut s =
                        TcpStream::connect_timeout(&proxy_addr, Duration::from_secs(3)).unwrap();
                    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
                    let req = format!(
                        "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                        echo_addr.port(),
                        echo_addr.port()
                    );
                    write_chunked(&mut s, req.as_bytes(), &mut rng).unwrap();
                    let status = read_http_status_line(&mut s);
                    assert!(
                        status.contains("200"),
                        "seed={seed} step={step}: CONNECT failed: {status}"
                    );
                    let n = 64 + rng.range(2048);
                    let data = rng.bytes(n);
                    verify_echo_tunnel(
                        s,
                        &data,
                        &mut rng,
                        &format!("connect seed={seed} step={step}"),
                    );
                }
                // Valid Forward HTTP request
                8 => {
                    let mut s =
                        TcpStream::connect_timeout(&proxy_addr, Duration::from_secs(3)).unwrap();
                    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
                    let path = format!("/echo/{seed}/{step}");
                    let req = format!(
                        "GET http://127.0.0.1:{}{path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                        http_addr.port(),
                        http_addr.port()
                    );
                    write_chunked(&mut s, req.as_bytes(), &mut rng).unwrap();
                    let mut resp = Vec::new();
                    s.read_to_end(&mut resp).unwrap();
                    let text = String::from_utf8_lossy(&resp);
                    assert!(
                        text.contains(&format!("OK:{path}")),
                        "seed={seed} step={step}: forward HTTP mismatch: {text}"
                    );
                }
                // Pure parser fuzzing on UpstreamProxy, links, and relay address validators
                _ => {
                    let n = 1 + rng.range(128);
                    let raw_bytes = rng.bytes(n);
                    let text = String::from_utf8_lossy(&raw_bytes);
                    let _ = UpstreamProxy::parse(&text);
                    let _ = relay::valid_node_id(&text);
                    let _ = relay::valid_server_addr(&text);
                    let _ = relay::normalize_server_addr(&text);
                    for link in links::links_in(&text) {
                        assert!(link.start <= link.end);
                        assert!(link.end <= text.len());
                        let _ = links::classify(&link.url);
                    }
                    if !text.is_empty() {
                        let col = rng.range(text.chars().count() + 2);
                        let _ = links::link_at(&text, col);
                    }
                }
            }
        }
    }

    proxy.stop();
    echo_stop.store(true, Ordering::Relaxed);
    http_stop.store(true, Ordering::Relaxed);
    let _ = echo_handle.join();
    let _ = http_handle.join();
}

#[test]
fn relay_randomized_chaos_and_fault_injection() {
    let (echo_addr, echo_stop, echo_handle) = spawn_echo_server();
    let token = relay::generate_token();
    let mut server = RelayServer::start("127.0.0.1:0", token.clone()).expect("start RelayServer");
    let server_addr = server.local_addr();
    let server_str = server_addr.to_string();

    let mut agent = RelayAgent::start(AgentConfig::new(
        server_str.clone(),
        "chaos-node".into(),
        token.clone(),
        echo_addr.to_string(),
    ))
    .expect("start RelayAgent");

    let deadline = Instant::now() + Duration::from_secs(5);
    while !agent.is_connected() {
        assert!(Instant::now() < deadline, "RelayAgent did not connect");
        thread::sleep(Duration::from_millis(15));
    }

    let (seeds, steps) = seeds_and_steps(3, 28);
    for seed in seeds {
        let mut rng = Rng::new(seed ^ 0xA5A5_1234);
        for step in 0..steps {
            match rng.range(8) {
                // Random garbage / wrong magic / truncated / wrong token probes against RelayServer
                0..=3 => {
                    let garbage = match rng.range(5) {
                        0 => vec![],
                        1 => {
                            let n = 1 + rng.range(160);
                            rng.bytes(n)
                        }
                        2 => b"RTR1\x02\x00\x05hello".to_vec(), // truncated after valid magic
                        3 => {
                            // Oversized node length header
                            let mut b = b"RTR1\x01\x00\xff".to_vec();
                            b.extend_from_slice(&rng.bytes(32));
                            b
                        }
                        _ => {
                            // Wrong token via real client call must reject cleanly
                            let err = relay::probe_node(
                                &server_str,
                                "chaos-node",
                                "wrong-token-value",
                                Duration::from_secs(2),
                            );
                            assert!(err.is_err(), "wrong token must be rejected");
                            continue;
                        }
                    };
                    send_garbage_connection(server_addr, &garbage, true, seed ^ (step as u64));
                }
                // Valid peer discovery
                4 => {
                    let peers = relay::list_peers(&server_str, &token, Duration::from_secs(3))
                        .unwrap_or_else(|e| {
                            panic!("seed={seed} step={step}: list_peers failed: {e}")
                        });
                    assert!(
                        peers.iter().any(|p| p.node == "chaos-node"),
                        "seed={seed} step={step}: chaos-node missing from peers: {peers:?}"
                    );
                }
                // Valid end-to-end RTT probe
                5 => {
                    let rtt = relay::probe_node(
                        &server_str,
                        "chaos-node",
                        &token,
                        Duration::from_secs(3),
                    )
                    .unwrap_or_else(|e| panic!("seed={seed} step={step}: probe_node failed: {e}"));
                    assert!(rtt < Duration::from_secs(3));
                }
                // Valid end-to-end bridged TCP stream with random chunked binary payload
                _ => {
                    let stream = relay::connect_node(
                        &server_str,
                        "chaos-node",
                        &token,
                        Duration::from_secs(3),
                    )
                    .unwrap_or_else(|e| {
                        panic!("seed={seed} step={step}: connect_node failed: {e}")
                    });
                    let n = 128 + rng.range(4096);
                    let data = rng.bytes(n);
                    verify_echo_tunnel(
                        stream,
                        &data,
                        &mut rng,
                        &format!("relay seed={seed} step={step}"),
                    );
                }
            }
        }
    }

    agent.stop();
    server.stop();
    echo_stop.store(true, Ordering::Relaxed);
    let _ = echo_handle.join();
}
