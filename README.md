# Retty

Retty is a local-first terminal workspace built with Rust and the Rune native UI framework.
The first vertical slice starts a native PTY, renders its VT screen in Rune, and routes keyboard
input to the shell.

## Requirements

- Rust toolchain with edition 2024 support
- A system graphics backend supported by Rune

Rune is pinned to an immutable upstream revision in `Cargo.toml`. Its required Cargo patches are
kept at the same revision so builds resolve a single Rune source tree.

## Run

```sh
cargo run
```

The window opens a local shell using `$SHELL` and `$HOME`. Use the plus button or **New terminal**
to open another PTY. Click a terminal pane to focus it. The UI currently provides the first local
interaction loop. Remote Machines, persistent work pages, session restoration, SSH reuse, and
service forwarding remain future implementation work.

## Check

```sh
cargo test
cargo fmt --check
```
