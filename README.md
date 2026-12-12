# Retty

Retty is a local-first terminal workspace built with Rust and the Rune native UI framework.
Terminals are organized as **Machine → work page → terminal tabs**, with an optional terminal on the
right and a collapsible tool sidebar for connections, port forwards, and network sharing. Local
terminals live in a session daemon (`retty-daemon`), so closing the window does not end your shells.

## Requirements

- Rust toolchain with edition 2024 support
- A system graphics backend supported by Rune
- macOS or Linux (the session daemon uses Unix sockets and PTYs)

Rune is pinned to an immutable upstream revision in `Cargo.toml`. Its required Cargo patches are
kept at the same revision so builds resolve a single Rune source tree.

## Run

```sh
cargo run
```

On first start Retty creates `~/.config/retty/config.json` with a local machine and a "General"
work page. It then connects to the session daemon at `$XDG_RUNTIME_DIR/retty/daemon.sock` or
`~/.retty/daemon.sock`. If no daemon is running, it starts one with `retty --daemon`. The next
launch reattaches the shells it finds there, or rebuilds missing sessions from the work page's
configuration.

| Action | Shortcut / control |
| --- | --- |
| New terminal in the current page | ⌘T, or `+` in the tab bar |
| Open a new terminal on the right | ⌘D (inherits the current terminal's working directory) |
| Show or hide the right terminal | ⌘⇧D, or the split button |
| Drag a tab to the left or right pane | Drag a tab downwards onto the left or right half |
| Close terminal | ⌘W, or `×` on the tab. When exited: Enter closes, R restarts |
| Next / previous terminal, jump to tab | ⌘] / ⌘[, ⌘1…⌘9 |
| New / rename / reorder work page | ⌘N (or `+`), double-click page name, ⌘⌥↑ / ⌘⌥↓ (or ↑ / ↓) |
| Work page & Machine settings | ⌘, (or `⚙` next to a page / machine, `+ 添加 SSH Machine`) |
| Toggle left sidebar / right tool sidebar | ⌘B / ⌘⇧B |
| Find in terminal & scrollback | ⌘F, ⌘G / ⌘⇧G (or Enter) |
| Scroll history | Shift+PageUp / Shift+PageDown, Shift+↑ / Shift+↓, or mouse wheel |
| Zoom font size / reset | ⌘= (⌘+) / ⌘- / ⌘0 |
| Clear scrollback & redraw | ⌘K |
| Select & copy | Drag (double-click word, triple-click line), ⌘A, ⌘C (selection), ⌘⇧C (screen), ⌥⌘C (recent output) |
| Open links & auto port-forwarding | ⌘-click a URL (remote `localhost` / `127.0.0.1` / `0.0.0.0` / `[::1]` is forwarded automatically via SSH) |

Ctrl combinations, Option as Meta, arrows, function keys, mouse reporting, paste (bracketed when
the program asks for it), OSC 7 directory tracking, OSC 52 clipboard writes, and input-method
composition such as Chinese input are wired to the terminal.

### Configuration

**Settings** in the sidebar opens `config.json`, or use the built-in Machine and Work Page forms.
SSH machines share an OpenSSH `ControlMaster` connection (`ServerAliveInterval=30`). Optional
settings in `config.json` include `font_size`, `forward_idle_minutes` (default 15), `persist_sessions`
(set to `false` to run terminals directly in the window process), per-machine `share_network`
(reverse SOCKS proxy over SSH), and per-page `cwd`, `env`, and `init` commands.

Environment overrides: `RETTY_NO_DAEMON=1`, `RETTY_CONFIG_DIR`.

## Check

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

Use `retty --snap out.png --scene split --at 1` (`split`, `pages`, `tools`, `machine`) to render an
offscreen preview without opening a window. Implementation status and baseline measurements are in
[docs/progress.md](docs/progress.md).
