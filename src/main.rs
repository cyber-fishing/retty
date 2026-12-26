#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod app;
mod appearance;
mod command_blocks;
mod config;
pub use retty_core as core;
#[cfg(unix)]
mod deploy;
#[cfg(unix)]
mod diagnostics;
#[cfg(unix)]
mod history;
#[cfg(unix)]
mod hosts;
#[cfg(unix)]
use retty_daemon::{graphics, hyperlinks};
#[cfg(unix)]
mod file_drop;
mod file_links;
#[cfg(not(unix))]
#[path = "../daemon/src/hyperlinks.rs"]
mod hyperlinks;
mod import;
#[cfg(unix)]
mod inbox;
mod interact;
mod latency;
mod manage;
mod menu;
mod network_state;
mod notify;
mod paste;
#[cfg(unix)]
mod pictures;
#[cfg(unix)]
mod remote;
#[cfg(unix)]
use retty_daemon::queries;
#[cfg(not(unix))]
#[path = "../daemon/src/queries.rs"]
mod queries;
mod render;
mod scratchpad;
mod shortcuts;
mod shutdown;
#[cfg(unix)]
use retty_daemon::shell;
#[cfg(not(unix))]
#[path = "../daemon/src/shell.rs"]
mod shell;
mod split;
mod storage;
mod tab_title;
mod terminal;
mod tray;
mod ui;
mod update;
#[cfg(unix)]
mod upload;

use rune::{App, AppSpec, KeyEvent, Tx};

use app::AppState;

fn setup(state: &mut AppState, wake: rune::Waker) {
    if let Ok(mut slot) = state.wake.lock() {
        *slot = Some(wake);
    }
}

fn poll(state: &mut AppState, clock: f64, tx: &mut Tx) -> bool {
    state.poll(clock, tx)
}

fn on_key(state: &mut AppState, event: &KeyEvent, tx: &mut Tx) -> bool {
    state.shortcut(event, tx)
}

fn app(spec: AppSpec<AppState>) -> App<AppState> {
    App::new(spec)
        .chrome(ui::CHROME)
        .on_ime(AppState::on_ime)
        .on_modifiers(|state, mods, _| state.pane_modifiers(mods))
        .on_focus(|state, focused, _| {
            #[cfg(unix)]
            let regained = focused && !state.window_focused;
            state.window_focused = focused;
            if !focused {
                state.selection_scroll = None;
                state.pointer_cell = None;
                state.pane_modifiers(rune::Mods::NONE);
            }
            #[cfg(unix)]
            if regained {
                state.network_changed();
            }
        })
}

fn is_headless_run() -> bool {
    #[cfg(any(test, feature = "tooling"))]
    {
        rune::tooling::headless_run().is_some()
    }
    #[cfg(not(any(test, feature = "tooling")))]
    {
        false
    }
}

fn init() -> AppState {
    if is_headless_run() || std::env::args_os().any(|arg| arg == "--snap" || arg == "--scene") {
        // Previews must never reconnect a real remote host or mutate the workspace.
        let mut state = AppState::with_config(config::AppConfig::default());
        state.ensure_terminal();
        state
    } else {
        AppState::init()
    }
}

fn spec() -> AppSpec<AppState> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        min_size: Some((520.0, 360.0)),
        scenes: SCENES,
        ..AppSpec::new("Retty", (1280.0, 800.0), init, ui::view)
    }
}

/// Named starting states for `retty --snap out.png --scene NAME` previews.
type Scene = (&'static str, fn(&mut AppState));

const SCENES: &[Scene] = &[
    ("split", |state| state.open_right()),
    ("pages", |state| {
        let machine = state.config.active_page().machine_id.clone();
        state.new_page(&machine);
        state.new_page(&machine);
    }),
    ("tools", |state| {
        let mut machine = config::Machine::ssh("GPU", "gpu.example.com");
        machine.share_network = true;
        state.config.upsert_machine(machine);
        state.tools_open = true;
    }),
    ("machine", |state| state.open_machine_form(None)),
    ("settings", |state| state.open_settings()),
    #[cfg(unix)]
    ("inbox", |state| state.open_inbox()),
    ("import", |state| {
        let mut form = import::ImportForm {
            input: rune::TextEdit::new(
                "dev@build.local:2222
ssh gpu-01
ops@staging",
            ),
            ..Default::default()
        };
        form.parse(&state.config);
        state.panel = app::Panel::Import(Box::new(form));
    }),
];

/// `retty --daemon [--socket PATH]` runs the session daemon instead of the window.
#[cfg(unix)]
fn run_daemon(mut args: impl Iterator<Item = std::ffi::OsString>) -> std::io::Result<()> {
    let path = match (args.next(), args.next()) {
        (None, None) => retty_daemon::socket_path()?,
        (Some(flag), Some(path)) if flag == "--socket" => path.into(),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "usage: retty --daemon [--socket PATH]",
            ));
        }
    };
    retty_daemon::run_service(&path, false)
}

/// Restores default `CTRL_C_EVENT` handling on Windows when launched from a parent
/// process (such as Git Bash/MSYS2 pipelines or `CREATE_NEW_PROCESS_GROUP` launchers)
/// that set `SetConsoleCtrlHandler(NULL, TRUE)` and would otherwise pass that ignored
/// state down to ConPTY child shells.
#[cfg(windows)]
pub(crate) fn restore_console_ctrl_c() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: *const std::ffi::c_void, add: i32) -> i32;
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(std::ptr::null(), 0);
    }
}

fn main() {
    #[cfg(windows)]
    restore_console_ctrl_c();
    #[cfg(unix)]
    match retty_daemon::relay_cli(std::env::args_os().skip(1), |_| Ok(())) {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            eprintln!("retty relay: {e}");
            std::process::exit(1);
        }
    }
    match retty_net::relay::run_cli(std::env::args_os().skip(1)) {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            eprintln!("retty relay: {e}");
            std::process::exit(1);
        }
    }
    #[cfg(unix)]
    match retty_daemon::file_cli(std::env::args_os().skip(1)) {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            eprintln!("retty: {e}");
            std::process::exit(1);
        }
    }
    let mut args = std::env::args_os().skip(1);
    if let Some(first) = args.next() {
        if first == "--daemon" {
            #[cfg(unix)]
            if let Err(error) = run_daemon(args) {
                eprintln!("retty daemon: {error}");
                std::process::exit(1);
            }
            #[cfg(not(unix))]
            eprintln!("The Retty daemon requires a Unix platform.");
            return;
        }
        if first == "--check-update" {
            if let Err(error) = update::run_check_cli() {
                eprintln!("retty: {error}");
                std::process::exit(1);
            }
            return;
        }
        if first == "--update" {
            if let Err(error) = update::run_update_cli() {
                eprintln!("retty: {error}");
                std::process::exit(1);
            }
            return;
        }
        if first == "--version" || first == "-V" {
            println!("retty {}", env!("CARGO_PKG_VERSION"));
            #[cfg(unix)]
            println!("daemon {}", retty_daemon::build_id());
            return;
        }
        if first == "--help" || first == "-h" {
            println!("Usage: retty            open the terminal window");
            println!("       retty --check-update             check GitHub Releases for updates");
            println!("       retty --update                   download, verify and apply updates");
            #[cfg(unix)]
            println!("       retty --daemon [--socket PATH]   run the session daemon");
            #[cfg(not(unix))]
            println!(
                "       retty --snap out.png --scene split|pages|tools|settings|machine|import"
            );
            #[cfg(unix)]
            println!(
                "       retty --snap out.png --scene split|pages|tools|settings|machine|import|inbox"
            );
            #[cfg(unix)]
            println!("Environment: RETTY_CONFIG_DIR, RETTY_DAEMON_DIR, RETTY_NO_DAEMON=1");
            #[cfg(not(unix))]
            println!("Environment: RETTY_CONFIG_DIR");
            #[cfg(unix)]
            println!("{}", retty_daemon::FILE_HELP);
            println!("{}", retty_net::relay::RELAY_HELP);
            return;
        }
    }
    // Leave an installed app's icon to AppKit. Overriding it on launch
    // causes a visible size jump between Finder and the running Dock item.
    #[cfg(target_os = "macos")]
    let icon = if std::env::current_exe().is_ok_and(|file| file.ends_with("Contents/MacOS/retty")) {
        None
    } else {
        Some(include_bytes!("../assets/icon-macos.png").as_slice())
    };
    #[cfg(not(target_os = "macos"))]
    let icon = Some(include_bytes!("../assets/icon.png").as_slice());
    if let Some(bytes) = icon
        && let Err(error) = rune::set_app_icon(bytes)
    {
        eprintln!("Retty could not set its application icon: {error}");
    }
    let mut application = app(spec());
    // Test runtimes and screenshot scenes must never register a system icon, overlay, or audio.
    if !is_headless_run() && !std::env::args_os().any(|a| a == "--scene" || a == "--snap") {
        for item in menu::build_items(crate::i18n::Language::System) {
            application = application.menu_item(item);
        }
        let handle = application.handle();
        let hud_handle = application.overlay(
            notify::hud::overlay_spec(),
            notify::hud::HudState {
                app: Some(handle.clone()),
                ..Default::default()
            },
        );
        application.handle().update(move |s, _| {
            s.tray.handle = Some(handle);
            s.notify_hud.handle = Some(hud_handle);
            s.chime_player.enabled = true;
        });
    }
    application.run();
}

#[cfg(test)]
mod tests;
