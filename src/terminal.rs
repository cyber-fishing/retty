use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rune::Waker;

const INITIAL_ROWS: u16 = 30;
const INITIAL_COLS: u16 = 100;
const SCROLLBACK: usize = 4_000;

pub enum TerminalTarget {
    Local {
        shell: String,
    },
    Ssh {
        destination: String,
        port: Option<u16>,
        identity_file: Option<PathBuf>,
        control_path: PathBuf,
    },
}

pub struct TerminalSession {
    pub id: usize,
    pub page_id: String,
    pub title: String,
    pub cwd: PathBuf,
    pub shell_name: String,
    parser: vt100::Parser,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    input: mpsc::Sender<Vec<u8>>,
    output: mpsc::Receiver<Vec<u8>>,
    pub screen: String,
    last_size: (u16, u16),
}

impl TerminalSession {
    pub fn spawn(
        id: usize,
        page_id: String,
        cwd: PathBuf,
        target: TerminalTarget,
        wake: Arc<Mutex<Option<Waker>>>,
    ) -> Result<Self, String> {
        let system = native_pty_system();
        let pair = system
            .openpty(PtySize {
                rows: INITIAL_ROWS,
                cols: INITIAL_COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| format!("打开本地 PTY 失败：{error}"))?;

        let (program, shell_name) = match &target {
            TerminalTarget::Local { shell } => (
                shell.clone(),
                Path::new(shell)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("shell")
                    .to_owned(),
            ),
            TerminalTarget::Ssh { .. } => ("ssh".to_owned(), "ssh".to_owned()),
        };
        let mut command = CommandBuilder::new(program);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        match &target {
            TerminalTarget::Local { .. } => {
                command.cwd(&cwd);
            }
            TerminalTarget::Ssh {
                destination,
                port,
                identity_file,
                control_path,
            } => {
                command.arg("-tt");
                command.arg("-o");
                command.arg("ControlMaster=auto");
                command.arg("-o");
                command.arg("ControlPersist=10m");
                command.arg("-o");
                command.arg(format!("ControlPath={}", control_path.display()));
                if let Some(port) = port {
                    command.arg("-p");
                    command.arg(port.to_string());
                }
                if let Some(identity_file) = identity_file {
                    command.arg("-i");
                    command.arg(identity_file);
                }
                command.arg(destination);
                if cwd != Path::new(".") {
                    command.arg(format!(
                        "cd {} && exec \"${{SHELL:-/bin/sh}}\" -l",
                        shell_quote(&cwd.to_string_lossy())
                    ));
                }
            }
        }

        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| format!("启动 shell 失败：{error}"))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| format!("读取 PTY 失败：{error}"))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|error| format!("写入 PTY 失败：{error}"))?;
        let (output_tx, output) = mpsc::channel::<Vec<u8>>();
        let (input, input_rx) = mpsc::channel::<Vec<u8>>();

        let output_wake = Arc::clone(&wake);
        std::thread::Builder::new()
            .name(format!("retty-pty-read-{id}"))
            .spawn(move || {
                let mut buffer = [0_u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if output_tx.send(buffer[..count].to_vec()).is_err() {
                                break;
                            }
                            if let Ok(waker) = output_wake.lock()
                                && let Some(waker) = waker.as_ref()
                            {
                                waker();
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            })
            .map_err(|error| format!("创建 PTY 读取线程失败：{error}"))?;
        std::thread::Builder::new()
            .name(format!("retty-pty-write-{id}"))
            .spawn(move || {
                while let Ok(bytes) = input_rx.recv() {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                    let _ = writer.flush();
                }
            })
            .map_err(|error| format!("创建 PTY 写入线程失败：{error}"))?;

        Ok(Self {
            id,
            page_id,
            title: format!("Terminal {id}"),
            cwd,
            shell_name,
            parser: vt100::Parser::new(
                NonZeroU16::new(INITIAL_ROWS).unwrap(),
                NonZeroU16::new(INITIAL_COLS).unwrap(),
                SCROLLBACK,
            ),
            master: pair.master,
            child,
            input,
            output,
            screen: String::new(),
            last_size: (INITIAL_ROWS, INITIAL_COLS),
        })
    }

    pub fn send(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.input.send(bytes.into());
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.clamp(2, 200);
        let cols = cols.clamp(10, 400);
        if self.last_size == (rows, cols) {
            return;
        }
        if self
            .master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .is_ok()
            && let (Some(rows), Some(cols)) = (NonZeroU16::new(rows), NonZeroU16::new(cols))
        {
            self.parser.set_size(rows, cols);
            self.last_size = (rows, cols);
        }
    }

    pub fn drain_output(&mut self) -> bool {
        let mut changed = false;
        while let Ok(bytes) = self.output.try_recv() {
            self.parser.process(&bytes);
            changed = true;
        }
        if changed {
            self.screen = self.parser.screen().contents();
        }
        changed
    }

    pub fn alive(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_none()
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn ssh_control_path(machine_id: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    machine_id.hash(&mut hasher);
    let uid = std::env::var("UID").unwrap_or_else(|_| "user".into());
    std::env::temp_dir()
        .join(format!("retty-{uid}"))
        .join(format!("{:016x}", hasher.finish()))
}

pub fn encode_key(key: &rune::KeyEvent) -> Option<Vec<u8>> {
    use rune::Key;

    if key.mods.ctrl {
        let ch = match &key.key {
            Key::Text(text) if text.chars().count() == 1 => text.chars().next(),
            Key::Command(ch) => Some(*ch),
            _ => None,
        };
        if let Some(ch) = ch.map(|ch| ch.to_ascii_lowercase())
            && ch.is_ascii_lowercase()
        {
            return Some(vec![ch as u8 - b'a' + 1]);
        }
    }

    let bytes = match &key.key {
        Key::Text(text) if !key.mods.cmd && !key.mods.ctrl => text.as_bytes().to_vec(),
        Key::Enter => b"\r".to_vec(),
        Key::Backspace => vec![0x7f],
        Key::Tab => b"\t".to_vec(),
        Key::Escape => vec![0x1b],
        Key::Up => b"\x1b[A".to_vec(),
        Key::Down => b"\x1b[B".to_vec(),
        Key::Right => b"\x1b[C".to_vec(),
        Key::Left => b"\x1b[D".to_vec(),
        Key::Home => b"\x1b[H".to_vec(),
        Key::End => b"\x1b[F".to_vec(),
        Key::Delete => b"\x1b[3~".to_vec(),
        Key::PageUp => b"\x1b[5~".to_vec(),
        Key::PageDown => b"\x1b[6~".to_vec(),
        _ => return None,
    };
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Key, KeyEvent, Mods};

    fn event(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    #[test]
    fn shell_quote_preserves_path_with_spaces_and_quotes() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("a'b"), "'a'\''b'");
    }

    #[test]
    fn control_socket_paths_are_short_and_machine_specific() {
        let first = ssh_control_path("machine-a");
        let second = ssh_control_path("machine-b");
        assert_ne!(first, second);
        assert!(first.to_string_lossy().len() < 100);
    }

    #[test]
    fn maps_text_and_terminal_navigation_keys() {
        assert_eq!(
            encode_key(&event(Key::Text("λ".into()), Mods::NONE)),
            Some("λ".as_bytes().to_vec())
        );
        assert_eq!(
            encode_key(&event(Key::Up, Mods::NONE)),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key(&event(Key::Enter, Mods::NONE)),
            Some(b"\r".to_vec())
        );
    }

    #[test]
    fn maps_control_c_to_etx() {
        assert_eq!(
            encode_key(&event(Key::Text("c".into()), Mods::CTRL)),
            Some(vec![3])
        );
    }

    #[test]
    fn does_not_send_command_shortcuts_to_the_shell() {
        assert_eq!(encode_key(&event(Key::Command('c'), Mods::CMD)), None);
    }
}
