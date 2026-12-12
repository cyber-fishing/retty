#![forbid(unsafe_code)]

#[cfg(unix)]
fn main() -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let mut args = std::env::args_os().skip(1);
    let path = match (args.next(), args.next(), args.next()) {
        (None, None, None) => retty_daemon::socket_path()?,
        (Some(flag), Some(path), None) if flag == "--socket" => path.into(),
        (Some(flag), None, None) if flag == "--help" => {
            println!("Usage: retty-daemon [--socket /path/to/private/daemon.sock]");
            return Ok(());
        }
        _ => {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "usage: retty-daemon [--socket PATH]",
            ));
        }
    };
    retty_daemon::run_blocking(&path)
}

#[cfg(not(unix))]
fn main() {
    eprintln!("Retty daemon currently requires Unix sockets and a Unix PTY");
    std::process::exit(1);
}
