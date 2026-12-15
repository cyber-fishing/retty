//! Deterministic randomized multi-observer concurrent chaos test for `retty-daemon`.
//!
//! Spawns a real `retty-daemon` process and a raw-echo PTY session, connects multiple
//! concurrent frame observers, and drives randomized concurrent VT bursts (CJK, emoji,
//! CSI/OSC 8/OSC 133/alt-screen), rapid resizes, random-offset snapshots, history clears,
//! and observer reconnects while asserting monotonic revisions, valid decoded screens,
//! wide-char invariants, and liveness without deadlocks.
//!
//! Tune depth via environment variables:
//! - `RETTY_FUZZ_SEED=<u64>`    replay one specific seed
//! - `RETTY_FUZZ_SEEDS=<usize>` number of seeds (default: 3)
//! - `RETTY_FUZZ_STEPS=<usize>` steps per seed (default: 70)

#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use retty_daemon::{AttachOptions, Client, CreateSpec, Frame, Size, Status};

const TIMEOUT: Duration = Duration::from_secs(10);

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
}

struct Daemon {
    child: Child,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("run/daemon.sock");
        let binary = std::env::var_os("RETTY_TEST_DAEMON_BIN")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_retty-daemon").into());
        let child = Command::new(binary)
            .arg("--socket")
            .arg(&socket)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while Client::connect(&socket).is_err() {
            assert!(Instant::now() < deadline, "daemon did not start");
            thread::sleep(Duration::from_millis(20));
        }
        Self {
            child,
            socket,
            _dir: dir,
        }
    }

    fn client(&self) -> Client {
        Client::connect(&self.socket).unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn verify_frame_invariants(frame: &Frame, label: &str) {
    assert!(
        frame.session.size.rows >= 1 && frame.session.size.cols >= 1,
        "{label}: invalid frame size {:?}",
        frame.session.size
    );
    assert!(
        frame.offset <= frame.history_rows,
        "{label}: offset {} > history_rows {}",
        frame.offset,
        frame.history_rows
    );
    let screen = frame
        .screen()
        .unwrap_or_else(|e| panic!("{label}: frame.screen() failed: {e}"));
    let (rows, cols) = screen.size();
    assert_eq!(rows.get(), frame.session.size.rows);
    assert_eq!(cols.get(), frame.session.size.cols);
    let (cr, cc) = screen.cursor_position();
    assert!(
        cr < rows.get(),
        "{label}: cursor row {cr} >= {}",
        rows.get()
    );
    assert!(
        cc <= cols.get(),
        "{label}: cursor col {cc} > {}",
        cols.get()
    );

    for r in 0..rows.get() {
        for c in 0..cols.get() {
            let cell = screen.cell(r, c).unwrap();
            if cell.is_wide() {
                assert!(
                    c + 1 < cols.get() && screen.cell(r, c + 1).unwrap().is_wide_continuation(),
                    "{label}: broken wide cell at ({r}, {c}) in {}x{}",
                    rows.get(),
                    cols.get()
                );
            }
            if cell.is_wide_continuation() {
                assert!(
                    c > 0 && screen.cell(r, c - 1).unwrap().is_wide(),
                    "{label}: orphan wide continuation at ({r}, {c})"
                );
            }
        }
    }
}

fn spawn_observer(
    socket: PathBuf,
    id: retty_daemon::SessionId,
    interval: Duration,
    label: String,
) -> (
    retty_daemon::ShutdownHandle,
    Arc<AtomicU64>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
) {
    let mut att = Client::attach_with(
        &socket,
        id,
        AttachOptions {
            min_interval: interval,
        },
    )
    .unwrap();
    let handle = att.shutdown_handle().unwrap();
    let seen_frames = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicBool::new(false));
    let seen_clone = Arc::clone(&seen_frames);
    let failed_clone = Arc::clone(&failed);

    let thread = thread::spawn(move || {
        let mut last_rev = 0u64;
        while let Ok(frame) = att.recv() {
            if frame.session.revision < last_rev {
                eprintln!(
                    "{label}: revision went backwards: {} < {}",
                    frame.session.revision, last_rev
                );
                failed_clone.store(true, Ordering::SeqCst);
                break;
            }
            last_rev = frame.session.revision;
            verify_frame_invariants(&frame, &label);
            seen_clone.fetch_add(1, Ordering::Relaxed);
            if frame.session.status != Status::Running {
                break;
            }
        }
    });
    (handle, seen_frames, failed, thread)
}

fn run_daemon_seed(seed: u64, steps: usize) {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    let spec = CreateSpec {
        size: Size { rows: 12, cols: 48 },
        shell: Some("/bin/sh".into()),
        cwd: Some(std::env::temp_dir()),
        ..CreateSpec::default()
    };
    let session = client.create(spec).unwrap();
    let id = session.id;

    // Put the PTY into raw no-echo cat mode so every byte we write reaches the daemon's
    // VT parser directly without line-discipline mangling.
    client
        .input(id, b"stty raw -echo; printf 'READY\\r\\n'; exec cat\n")
        .unwrap();
    let ready_deadline = Instant::now() + TIMEOUT;
    loop {
        let snap = client.snapshot(id, 0).unwrap();
        if snap.screen().unwrap().contents().contains("READY") {
            break;
        }
        assert!(
            Instant::now() < ready_deadline,
            "seed={seed}: raw echo shell did not become ready"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let (h1, frames1, fail1, t1) = spawn_observer(
        daemon.socket.clone(),
        id,
        Duration::from_millis(16),
        format!("seed={seed} obs1"),
    );
    let (mut h2, frames2, fail2, mut t2) = spawn_observer(
        daemon.socket.clone(),
        id,
        Duration::from_millis(32),
        format!("seed={seed} obs2"),
    );

    let mut rng = Rng::new(seed);
    let mut in_alt = false;

    for step in 0..steps {
        match rng.range(100) {
            // Structured VT output bursts (ASCII, CJK, emoji, CSI, SGR, OSC 8, OSC 133)
            0..=52 => {
                const CHUNKS: &[&[u8]] = &[
                    b"hello world 0123456789\r\n",
                    "中文输出测试 👩\u{200d}💻 🇫🇷\r\n".as_bytes(),
                    b"\x1b[38;2;120;200;255;4:3mundercurl\x1b[0m\r\n",
                    b"\x1b]8;id=1;https://example.org/test\x1b\\linked-text\x1b]8;;\x1b\\\r\n",
                    b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07",
                    b"\x1b]2;chaos-title\x07",
                    b"\x1b[1;1H\x1b[2Kstatus bar line\r\n",
                    b"\x1b[2;6r\x1b[1S\x1b[1T\x1b[r",
                    b"\x1b[?2027h\xe2\x9a\xa0\xef\xb8\x8f \xe2\x9a\xa1\xef\xb8\x8e\r\n",
                ];
                let count = 1 + rng.range(4);
                let mut burst = Vec::new();
                for _ in 0..count {
                    burst.extend_from_slice(CHUNKS[rng.range(CHUNKS.len())]);
                }
                client.input(id, &burst).unwrap();
            }
            // Toggle alternate screen cleanly
            53..=60 => {
                if in_alt {
                    client.input(id, b"\x1b[?1049l").unwrap();
                    in_alt = false;
                } else {
                    client
                        .input(id, b"\x1b[?1049h\x1b[Halt-screen-frame\r\n")
                        .unwrap();
                    in_alt = true;
                }
            }
            // Rapid resize across narrow and wide sizes
            61..=74 => {
                const SIZES: &[(u16, u16)] =
                    &[(2, 10), (4, 16), (8, 24), (12, 48), (20, 80), (28, 110)];
                let (rows, cols) = SIZES[rng.range(SIZES.len())];
                client.resize(id, Size { rows, cols }).unwrap();
            }
            // Random-offset snapshot verification
            75..=85 => {
                let offset = match rng.range(4) {
                    0 => 0,
                    1 => 1 + rng.range(10),
                    2 => 1 + rng.range(200),
                    _ => 5000, // beyond current history: daemon must clamp cleanly
                };
                let frame = client.snapshot(id, offset).unwrap();
                verify_frame_invariants(&frame, &format!("seed={seed} step={step} snapshot"));
            }
            // History text query
            86..=90 => {
                let _ = client.history_text(id, None, rng.range(2) == 0).unwrap();
            }
            // Clear scrollback history
            91..=94 => {
                client.clear_history(id).unwrap();
            }
            // Disconnect and reconnect observer 2 mid-stream
            _ => {
                let _ = h2.shutdown();
                t2.join().unwrap();
                assert!(
                    !fail2.load(Ordering::SeqCst),
                    "seed={seed}: obs2 invariant failed"
                );
                let (nh, _, nf, nt) = spawn_observer(
                    daemon.socket.clone(),
                    id,
                    Duration::from_millis(16 + (rng.range(3) as u64) * 16),
                    format!("seed={seed} obs2-reconn-{step}"),
                );
                h2 = nh;
                t2 = nt;
                if nf.load(Ordering::SeqCst) {
                    panic!("seed={seed}: reconnected observer failed immediately");
                }
            }
        }

        if step % 10 == 0 {
            let list = client.list().unwrap();
            assert!(
                list.iter().any(|s| s.id == id),
                "seed={seed} step={step}: session disappeared from list"
            );
        }
    }

    // Liveness check: restore readable dimensions, exit alt screen if active, and verify
    // a fresh sentinel arrives through the daemon after all the chaos.
    client.resize(id, Size { rows: 12, cols: 64 }).unwrap();
    if in_alt {
        client.input(id, b"\x1b[?1049l").unwrap();
    }
    let sentinel = format!("CHAOS_DONE_{seed}");
    client
        .input(id, format!("\r\n{sentinel}\r\n").as_bytes())
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let snap = client.snapshot(id, 0).unwrap();
        verify_frame_invariants(&snap, &format!("seed={seed} final-snapshot"));
        if snap.screen().unwrap().contents().contains(&sentinel) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "seed={seed}: sentinel `{sentinel}` did not appear:\n{}",
            snap.screen().unwrap().contents()
        );
        thread::sleep(Duration::from_millis(20));
    }

    assert!(
        frames1.load(Ordering::Relaxed) > 0,
        "seed={seed}: obs1 received no frames"
    );
    let _ = frames2.load(Ordering::Relaxed);
    let _ = h1.shutdown();
    let _ = h2.shutdown();
    t1.join().unwrap();
    t2.join().unwrap();
    assert!(
        !fail1.load(Ordering::SeqCst),
        "seed={seed}: obs1 invariant failed"
    );
    assert!(
        !fail2.load(Ordering::SeqCst),
        "seed={seed}: obs2 invariant failed"
    );

    client.close(id).unwrap();
    client.shutdown(true).unwrap();
}

#[test]
fn daemon_multi_observer_randomized_chaos() {
    let steps: usize = std::env::var("RETTY_FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(70);

    if let Ok(single) = std::env::var("RETTY_FUZZ_SEED")
        && let Ok(seed) = single.parse::<u64>()
    {
        run_daemon_seed(seed, steps);
        return;
    }

    let seeds: usize = std::env::var("RETTY_FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);

    for i in 0..seeds {
        let seed =
            0xDADA_0000_0000_0001u64.wrapping_add((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        run_daemon_seed(seed, steps);
    }
}
