//! File and terminal channels share one SSH connection. A continuously
//! writable file stream can queue seconds of data in front of a keystroke.
//! The receiver grants small amounts of credit based on the measured link.
//! Each grant is an unsigned 32-bit network-order byte count.
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

const BLOCK: u64 = 16 * 1024;
pub(crate) const INITIAL: u64 = 8 * BLOCK;
const MAX: u64 = 2 * 1024 * 1024;

pub(crate) fn send(
    mut data: impl Read,
    stream: &mut (impl Read + Write),
    mut remaining: u64,
    paced: bool,
) -> io::Result<()> {
    while remaining != 0 {
        let bytes = if paced {
            let mut header = [0; 4];
            stream.read_exact(&mut header)?;
            let grant = u32::from_be_bytes(header) as u64;
            if grant == 0 || grant > MAX || grant > remaining {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid download credit",
                ));
            }
            grant
        } else {
            remaining
        };
        if io::copy(&mut data.by_ref().take(bytes), stream)? != bytes {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete queued file",
            ));
        }
        remaining -= bytes;
    }
    Ok(())
}

// Aim for a bandwidth-delay product plus a short scheduling margin, in
// integral blocks. Limit growth so a single buffered burst cannot open the
// entire window on a low-bandwidth link.
fn window(previous: u64, rtt: Duration, elapsed: Duration, bytes: u64) -> u64 {
    let span = rtt.min(Duration::from_secs(1)) + Duration::from_millis(15);
    let target = (bytes as f64 * span.as_secs_f64() / elapsed.as_secs_f64()) as u64;
    target
        .clamp(2 * BLOCK, MAX.min(previous * 2))
        .next_multiple_of(BLOCK)
}

pub(crate) fn receive(
    stream: &mut (impl Read + Write),
    mut remaining: u64,
    rtt: Option<Duration>,
    mut write: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut buf = vec![0; if rtt.is_some() { BLOCK } else { INITIAL } as usize];
    let mut limit = INITIAL;
    let mut outstanding = 0u64;
    let mut start = Instant::now();
    let mut sampled = 0;
    while remaining > 0 {
        if let Some(rtt) = rtt {
            let elapsed = start.elapsed();
            if sampled > 0 && elapsed >= Duration::from_millis(150) {
                limit = window(limit, rtt, elapsed, sampled);
                sampled = 0;
                start = Instant::now();
            }
            let grant = limit.min(remaining).saturating_sub(outstanding);
            // Batch control messages on fast links. Never wait for bytes
            // that the server has not been granted permission to send.
            if outstanding == 0 || grant >= limit / 16 {
                stream.write_all(&(grant as u32).to_be_bytes())?;
                outstanding += grant;
            }
        }
        let size = remaining.min(buf.len() as u64) as usize;
        stream.read_exact(&mut buf[..size])?;
        write(&buf[..size])?;
        remaining -= size as u64;
        if rtt.is_some() {
            outstanding -= size as u64;
            sampled += size as u64;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn credit_limits_apply_to_each_chunk_and_a_short_final_block() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let seconds = Some(Duration::from_secs(3));
        client.set_read_timeout(seconds).unwrap();
        server.set_read_timeout(seconds).unwrap();
        let count = 2 * MAX + 17;
        let writer =
            std::thread::spawn(move || send(io::repeat(47), &mut server, count, true).unwrap());
        let mut total = 0;
        receive(
            &mut client,
            count,
            Some(Duration::from_millis(60)),
            |chunk| {
                total += chunk.len() as u64;
                assert!(chunk.iter().all(|b| *b == 47));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(total, count);
        writer.join().unwrap();
    }

    #[test]
    fn sender_stops_at_the_advertised_length_and_refuses_invalid_grants() {
        for credit in [0, 11, MAX + 1] {
            let mut stream = io::Cursor::new((credit as u32).to_be_bytes().to_vec());
            let e = send(io::repeat(0), &mut stream, 10, true).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
            assert_eq!(stream.into_inner().len(), 4);
        }
        let mut stream = io::Cursor::new(Vec::new());
        send(&b"first-second"[..], &mut stream, 5, false).unwrap();
        assert_eq!(stream.into_inner(), b"first");
        let mut stream = io::Cursor::new(Vec::new());
        assert_eq!(
            send(&b"x"[..], &mut stream, 7, false).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn window_tracks_link_speed_without_unbounded_growth() {
        let adjust = |prior, bytes| {
            window(
                prior,
                Duration::from_millis(60),
                Duration::from_millis(250),
                bytes,
            )
        };
        assert!(adjust(INITIAL, 512 * 1024) > INITIAL);
        assert_eq!(adjust(INITIAL, BLOCK), 2 * BLOCK);
        assert_eq!(adjust(INITIAL, 64 * MAX), 2 * INITIAL);
        assert_eq!(adjust(MAX, 64 * MAX), MAX);
    }
}
