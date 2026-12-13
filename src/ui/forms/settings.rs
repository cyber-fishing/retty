use super::*;
use crate::appearance::{Accent, Fonts, NERD_FONT, SYSTEM_MONO, Theme};
use crate::i18n::Language;
use crate::manage::SettingsTab;
use rune_kit_core::{Combobox, ComboboxOption, Kit};

pub(super) fn view(ui: &Ui, state: &AppState, form: &SettingsForm, overlays: &mut Vec<El>) -> El {
    match form.tab {
        SettingsTab::Appearance => appearance(ui, state, form, overlays),
        SettingsTab::General => general(ui, form),
        SettingsTab::Shortcuts => shortcuts(ui),
    }
}

fn general(ui: &Ui, form: &SettingsForm) -> El {
    col()
        .w_full()
        .gap(16.0)
        .child(field(
            ui,
            tr!(ui, "settings.idle"),
            1,
            &form.fields[1],
            false,
            "15",
        ))
        .child(switch(
            ui,
            "setting-persist",
            tr!(ui, "settings.persist"),
            tr!(ui, "settings.persistHelp"),
            form.persist,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.persist = !f.persist
                }
            },
        ))
        .child(switch(
            ui,
            "setting-clipboard",
            tr!(ui, "settings.clipboard"),
            tr!(ui, "settings.clipboardHelp"),
            form.allow_clipboard,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.allow_clipboard = !f.allow_clipboard
                }
            },
        ))
        .child(switch(
            ui,
            "setting-paste",
            tr!(ui, "settings.paste"),
            tr!(ui, "settings.pasteHelp"),
            form.confirm_paste,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.confirm_paste = !f.confirm_paste;
                }
            },
        ))
        .child(switch(
            ui,
            "setting-receive",
            tr!(ui, "settings.receive"),
            tr!(ui, "settings.receiveHelp"),
            form.auto_receive,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.auto_receive = !f.auto_receive;
                }
            },
        ))
        .child(divider(ui))
        .child(hint(ui, tr!(ui, "settings.machineHint")))
        .child(
            row()
                .gap(10.0)
                .child(text_button(
                    ui,
                    "open-config",
                    tr!(ui, "settings.openConfig"),
                    false,
                    |_: &mut AppState, tx: &mut Tx| {
                        let _ = tx.open_path(crate::config::config_dir());
                    },
                ))
                .child(text_button(
                    ui,
                    "settings-import",
                    tr!(ui, "import.title"),
                    false,
                    |s: &mut AppState, _: &mut Tx| s.open_import(),
                )),
        )
}

fn motion(ui: &Ui, form: &SettingsForm) -> El {
    switch(
        ui,
        "setting-motion",
        tr!(ui, "settings.motion"),
        tr!(ui, "settings.motionHelp"),
        form.reduce_motion,
        |s, _| {
            if let Panel::Settings(f) = &mut s.panel {
                f.reduce_motion = !f.reduce_motion
            }
        },
    )
}

fn segmented<T: Copy + Eq + 'static>(
    ui: &Ui,
    label: &'static str,
    current: T,
    choices: &[(&'static str, &'static str, T)],
    choose: fn(&mut SettingsForm, T),
) -> El {
    let mut control = row()
        .role("group")
        .label(label)
        .gap(3.0)
        .padding(3.0)
        .fill(ui.field_bg)
        .radius(8.0)
        .border(1.0, ui.border)
        .w_full();
    for &(key, name, value) in choices {
        let selected = value == current;
        control = control.child(
            button(ui, row())
                .key(key)
                .label(name)
                .role("button")
                .checked(selected)
                .grow(1.0)
                .flex_basis(0.0)
                .min_w(0.0)
                .h(29.0)
                .center()
                .radius(5.0)
                .fill(if selected {
                    ui.selected_bg
                } else {
                    ui.field_bg
                })
                .on_press(move |s: &mut AppState| {
                    if let Panel::Settings(f) = &mut s.panel {
                        choose(f, value);
                    }
                })
                .child(
                    text(name)
                        .font(TextStyle::new(12.0, if selected { 550.0 } else { 400.0 }))
                        .color(if selected { ui.foreground } else { ui.muted }),
                ),
        );
    }
    control
}

pub(super) fn tabs(ui: &Ui, form: &SettingsForm) -> El {
    segmented(
        ui,
        tr!(ui, "settings.tabs"),
        form.tab,
        &[
            (
                "appearance-tab",
                tr!(ui, "settings.appearance"),
                SettingsTab::Appearance,
            ),
            (
                "general-tab",
                tr!(ui, "settings.general"),
                SettingsTab::General,
            ),
            (
                "shortcuts-tab",
                tr!(ui, "settings.shortcuts"),
                SettingsTab::Shortcuts,
            ),
        ],
        |f, tab| f.tab = tab,
    )
}

pub(super) fn reset(ui: &Ui) -> El {
    text_button(
        ui,
        "reset-appearance",
        tr!(ui, "settings.reset"),
        false,
        |s, _| {
            if let Panel::Settings(f) = &mut s.panel {
                f.appearance.theme = Theme::default();
                f.appearance.accent = Accent::default();
                f.appearance.fonts = Fonts::default();
                f.fields[0] = TextEdit::new(crate::config::DEFAULT_FONT_SIZE.to_string());
                f.error = None;
            }
        },
    )
}

fn setting(ui: &Ui, label: &str, control: El) -> El {
    row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            text(label.to_owned())
                .w(134.0)
                .font(field_font())
                .color(ui.foreground),
        )
        .child(col().min_w(0.0).grow(1.0).child(control))
}

fn swatches(ui: &Ui, form: &SettingsForm) -> El {
    let mut choices = row().gap(12.0).center_y();
    for accent in Accent::ALL {
        let (key, name) = match accent {
            Accent::Blue => ("accent-blue", tr!(ui, "accent.blue")),
            Accent::Violet => ("accent-violet", tr!(ui, "accent.violet")),
            Accent::Teal => ("accent-teal", tr!(ui, "accent.teal")),
            Accent::Amber => ("accent-amber", tr!(ui, "accent.amber")),
            Accent::Coral => ("accent-coral", tr!(ui, "accent.coral")),
            Accent::Pink => ("accent-pink", tr!(ui, "accent.pink")),
        };
        let selected = form.appearance.accent == accent;
        let shade = c(accent.color(ui.dark));
        let mut swatch = row().size(22.0, 22.0).center().fill(shade).radius(11.0);
        if selected {
            swatch = swatch.child(symbol(&CHECK, 15.0, ui.bg));
        }
        choices = choices.child(
            button(ui, row())
                .key(key)
                .role("button")
                .label(name)
                .help(name)
                .checked(selected)
                .size(32.0, 32.0)
                .radius(16.0)
                .center()
                .border(1.5, if selected { shade } else { ui.bg })
                .on_press(move |s: &mut AppState| {
                    if let Panel::Settings(f) = &mut s.panel {
                        f.appearance.accent = accent;
                    }
                })
                .child(swatch),
        );
    }
    choices
}

fn font_picker(
    ui: &Ui,
    state: &AppState,
    form: &SettingsForm,
    terminal: bool,
    overlays: &mut Vec<El>,
) -> El {
    let fonts = &form.appearance.fonts;
    let (key, label, default, value) = if terminal {
        (
            "terminal-family",
            tr!(ui, "settings.terminalFont"),
            NERD_FONT,
            fonts.terminal.as_deref(),
        )
    } else {
        (
            "interface-family",
            tr!(ui, "settings.interfaceFont"),
            tr!(ui, "font.system"),
            fonts.interface.as_deref(),
        )
    };
    let index = usize::from(terminal);
    let picker = &state.font_pickers[index];
    const DEFAULT: &str = "";
    let current = value.unwrap_or(DEFAULT);
    let system = tr!(ui, "font.systemMono");
    let mut options = vec![ComboboxOption::new(DEFAULT, default)];
    if terminal {
        options.push(ComboboxOption::new(SYSTEM_MONO, system));
    }
    let families = state.font_catalog.families;
    if picker.is_open()
        && let Some(families) = families
    {
        for family in families {
            if terminal && (!family.monospace() || family.name() == NERD_FONT) {
                continue;
            }
            options.push(ComboboxOption::new(family.name(), family.name()));
        }
    }
    if !options.iter().any(|opt| opt.id == current) {
        let name = if families.is_some_and(|list| !list.iter().any(|f| f.name() == current)) {
            tr!(ui, "font.missing", name = current)
        } else {
            current.to_owned()
        };
        options.push(ComboboxOption::new(current, name));
    }
    let mut kit = Kit::neutral(ui.dark);
    kit.c.bg_accent = ui.accent;
    kit.c.border_focus = ui.accent;
    Combobox::new(key, picker, &options, move |s: &mut AppState| {
        &mut s.font_pickers[index]
    })
    .label(label)
    .current(Some(current))
    .placeholder(default)
    .search_placeholder(tr!(ui, "font.search"))
    .search_label(tr!(ui, "font.search"))
    .empty_message(if state.font_catalog.loading() {
        tr!(ui, "font.loading")
    } else {
        tr!(ui, "font.empty")
    })
    .width(320.0)
    .fill()
    .max_height(204.0)
    .on_choose(move |s, id, _| {
        if let Panel::Settings(f) = &mut s.panel {
            let chosen = (id != DEFAULT).then(|| id.to_owned());
            if terminal {
                f.appearance.fonts.terminal = chosen;
            } else {
                f.appearance.fonts.interface = chosen;
            }
        }
    })
    .build(&kit, overlays)
}

fn preview(ui: &Ui, form: &SettingsForm) -> El {
    let size = form.fields[0]
        .text
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| (8.0..=32.0).contains(v))
        .unwrap_or(crate::config::DEFAULT_FONT_SIZE);
    let style = super::super::grid_font(size);
    let sample = |label: &'static str, color| text(label).font(style).color(color).nowrap();
    col()
        .key("font-preview")
        .w_full()
        .clip_rounded(9.0)
        .fill(c(ui.terminal.background))
        .border(1.0, ui.border)
        .radius(9.0)
        .px(16.0)
        .py(13.0)
        .gap(4.0)
        .child(
            row()
                .center_y()
                .child(sample("  retty  ", ui.accent))
                .child(sample(" main", ui.online)),
        )
        .child(
            row()
                .center_y()
                .child(sample("❯ ", ui.accent))
                .child(sample("AaBb 0O1l  →    report.txt ", ui.foreground))
                .child(
                    el().size(size * 0.56, size * 1.14)
                        .radius(1.0)
                        .fill(ui.accent),
                ),
        )
}

fn appearance(ui: &Ui, state: &AppState, form: &SettingsForm, overlays: &mut Vec<El>) -> El {
    let language = segmented(
        ui,
        tr!(ui, "settings.language"),
        form.appearance.language,
        &[
            ("lang-system", tr!(ui, "settings.system"), Language::System),
            (
                "lang-chinese",
                Language::Chinese.messages().info().label(),
                Language::Chinese,
            ),
            (
                "lang-english",
                Language::English.messages().info().label(),
                Language::English,
            ),
        ],
        |f, language| {
            f.appearance.language = language;
            f.error = None;
        },
    );
    let theme = segmented(
        ui,
        tr!(ui, "settings.theme"),
        form.appearance.theme,
        &[
            ("theme-system", tr!(ui, "settings.system"), Theme::System),
            ("theme-dark", tr!(ui, "theme.dark"), Theme::Dark),
            ("theme-light", tr!(ui, "theme.light"), Theme::Light),
            ("theme-forest", tr!(ui, "theme.forest"), Theme::Forest),
        ],
        |f, theme| f.appearance.theme = theme,
    );
    let size = text_input(&form.fields[0], field_font())
        .key("form-field-0")
        .label(tr!(ui, "settings.sizeHint"))
        .single_line()
        .w(60.0)
        .h(34.0)
        .px(10.0)
        .py(7.0)
        .radius(6.0)
        .fill(ui.field_bg)
        .border(1.0, ui.border)
        .hover_border(ui.faint)
        .color(ui.foreground)
        .on_edit(|s: &mut AppState| s.form_field(0))
        .on_escape(|s: &mut AppState, _: &mut Tx| s.dismiss_panel());
    col()
        .w_full()
        .gap(15.0)
        .child(setting(ui, tr!(ui, "settings.language"), language))
        .child(setting(ui, tr!(ui, "settings.theme"), theme))
        .child(setting(ui, tr!(ui, "settings.accent"), swatches(ui, form)))
        .child(divider(ui))
        .child(setting(
            ui,
            tr!(ui, "settings.terminalFont"),
            font_picker(ui, state, form, true, overlays),
        ))
        .child(setting(
            ui,
            tr!(ui, "settings.size"),
            row()
                .center_y()
                .gap(12.0)
                .child(size)
                .child(text("8 – 32 pt").font(type_::LABEL).color(ui.faint)),
        ))
        .child(preview(ui, form))
        .child(setting(
            ui,
            tr!(ui, "settings.interfaceFont"),
            font_picker(ui, state, form, false, overlays),
        ))
        .child(motion(ui, form))
}

fn shortcuts(ui: &Ui) -> El {
    let mut list = col().w_full().gap(4.0);
    for (label, mac, linux) in [
        (tr!(ui, "terminal.add"), "⌘ T", "Ctrl Shift T"),
        (tr!(ui, "terminal.close"), "⌘ W", "Ctrl Shift W"),
        (tr!(ui, "workspace.add"), "⌘ N", "Ctrl Shift N"),
        (tr!(ui, "terminal.openRight"), "⌘ D", "Ctrl Shift D"),
        (tr!(ui, "terminal.switch"), "⌘ [ / ]", "Ctrl Shift [ / ]"),
        (tr!(ui, "search.title"), "⌘ F", "Ctrl Shift F"),
        (tr!(ui, "sidebar.toggle"), "⌘ B", "Ctrl Shift B"),
        (tr!(ui, "tools.toggle"), "⇧ ⌘ B", "Ctrl Shift Alt B"),
        (tr!(ui, "inbox.title"), "⇧ ⌘ I", "Ctrl Shift I"),
        (
            tr!(ui, "terminal.zoom"),
            "⌘ + / − / 0",
            "Ctrl Shift + / − / 0",
        ),
        (tr!(ui, "settings.title"), "⌘ ,", "Ctrl ,"),
    ] {
        list = list.child(
            row()
                .w_full()
                .h(34.0)
                .center_y()
                .child(text(label).font(field_font()).color(ui.foreground))
                .child(el().grow(1.0))
                .child(
                    text(if cfg!(target_os = "macos") {
                        mac
                    } else {
                        linux
                    })
                    .font(type_::MONO_CAPTION)
                    .color(ui.muted),
                ),
        );
    }
    list
}
