mod settings;

use super::*;
use crate::manage::{MachineForm, PageForm, SettingsForm};

fn hint(ui: &Ui, value: impl Into<String>) -> El {
    text(value.into())
        .font(field_font())
        .color(ui.muted)
        .w_full()
        .wrap_anywhere()
}

fn field(
    ui: &Ui,
    label: &str,
    index: usize,
    edit: &TextEdit,
    multiline: bool,
    placeholder: &str,
) -> El {
    let mut input = text_input(edit, field_font())
        .key(format!("form-field-{index}"))
        .label(label.to_owned())
        .w_full()
        .px(11.0)
        .py(8.0)
        .radius(7.0)
        .fill(ui.field_bg)
        .border(1.0, ui.border)
        .hover_border(ui.faint)
        .color(ui.foreground)
        .placeholder(placeholder.to_owned(), ui.faint)
        .on_edit(move |s: &mut AppState| s.form_field(index))
        .on_escape(|s: &mut AppState, _: &mut Tx| s.dismiss_panel());
    input = if multiline {
        input.h(88.0).return_inserts_newline(true)
    } else {
        input.single_line().h(36.0)
    };
    col()
        .gap(7.0)
        .grow(1.0)
        .min_w(0.0)
        .child(
            text(label.to_owned())
                .font(field_font())
                .color(ui.foreground),
        )
        .child(input)
}

fn switch(
    ui: &Ui,
    key: &'static str,
    label: &'static str,
    description: &str,
    on: bool,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("switch")
        .label(format!(
            "{label} · {}",
            if on {
                tr!(ui, "switch.on")
            } else {
                tr!(ui, "switch.off")
            }
        ))
        .center_y()
        .w_full()
        .gap(20.0)
        .py(4.0)
        .cursor(rune::Cursor::Pointer)
        .on_press(action)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(label)
                        .font(TextStyle::new(14.0, 500.0))
                        .color(ui.foreground),
                )
                .child(hint(ui, description)),
        )
        .child(
            el().size(36.0, 21.0)
                .radius(11.0)
                .fill(if on { ui.accent } else { ui.track })
                .child(
                    el().key(format!("{key}-knob"))
                        .size(15.0, 15.0)
                        .radius(8.0)
                        .mt(3.0)
                        .ml(if on { 18.0 } else { 3.0 })
                        .fill(if on { ui.bg } else { ui.foreground }),
                ),
        )
}

fn divider(ui: &Ui) -> El {
    el().w_full().h(1.0).fill(ui.border)
}

fn machine(ui: &Ui, form: &MachineForm, local: bool) -> El {
    let labels = [
        tr!(ui, "form.name"),
        tr!(ui, "machine.address"),
        tr!(ui, "machine.user"),
        tr!(ui, "machine.port"),
        tr!(ui, "machine.identity"),
        tr!(ui, "machine.cwd"),
        tr!(ui, "machine.shell"),
    ];
    let f =
        |i: usize, placeholder: &str| field(ui, labels[i], i, &form.fields[i], false, placeholder);
    let mut body = col().w_full().gap(15.0);
    if local {
        body = body
            .child(f(0, tr!(ui, "machine.local")))
            .child(f(6, tr!(ui, "machine.shellDefault")))
            .child(f(5, "~"))
            .child(hint(ui, tr!(ui, "machine.localHint")));
    } else {
        let daemon = switch(
            ui,
            "form-daemon",
            tr!(ui, "machine.hosted"),
            tr!(ui, "machine.hostedHelp"),
            form.remote_daemon,
            |s, _| {
                if let Panel::Machine(f) = &mut s.panel {
                    f.remote_daemon = !f.remote_daemon;
                }
            },
        );
        let share = switch(
            ui,
            "form-share",
            tr!(ui, "machine.share"),
            tr!(ui, "machine.shareHelp"),
            form.share_network,
            |s, _| s.toggle_form_share(),
        );
        body = body
            .child(
                row()
                    .gap(14.0)
                    .child(f(1, "dev.example.com"))
                    .child(f(0, tr!(ui, "machine.nameHint"))),
            )
            .child(
                row()
                    .gap(14.0)
                    .child(f(2, tr!(ui, "machine.sshHint")))
                    .child(f(3, tr!(ui, "machine.sshHint"))),
            )
            .child(f(4, tr!(ui, "machine.keyHint")))
            .child(f(5, "~"))
            .child(divider(ui))
            .child(daemon)
            .child(share);
    }
    body
}

fn page(ui: &Ui, form: &PageForm) -> El {
    let labels = [
        tr!(ui, "form.name"),
        tr!(ui, "workspace.cwd"),
        tr!(ui, "workspace.env"),
        tr!(ui, "workspace.commands"),
    ];
    let mut body = col()
        .w_full()
        .gap(16.0)
        .child(hint(ui, tr!(ui, "workspace.settingsHint")));
    for (i, placeholder) in [
        tr!(ui, "workspace.nameHint"),
        "~",
        "KEY=value",
        tr!(ui, "workspace.initHint"),
    ]
    .iter()
    .enumerate()
    {
        body = body.child(field(
            ui,
            labels[i],
            i,
            &form.fields[i],
            i >= 2,
            placeholder,
        ));
    }
    body
}

fn import(ui: &Ui, form: &crate::import::ImportForm) -> El {
    let all = form.rows.iter().all(|r| r.selected);
    let mut list = col().key("import-hosts").gap(3.0).w_full();
    let mut matches = form.matching().peekable();
    if !form.rows.is_empty() && matches.peek().is_none() {
        list = list.child(hint(ui, tr!(ui, "import.noMatches")));
    }
    for (index, candidate) in matches.by_ref().take(form.limit) {
        let picked = candidate.selected;
        let mut check = el()
            .size(17.0, 17.0)
            .center()
            .radius(5.0)
            .border(1.0, if picked { ui.accent } else { ui.faint });
        if picked {
            check = check.fill(ui.accent).child(symbol(&CHECK, 14.0, ui.bg));
        }
        let name = candidate.machine.name.clone();
        list = list.child(
            row()
                .key(format!("import-host-{index}"))
                .role("checkbox")
                .label(name.clone())
                .w_full()
                .h(35.0)
                .center_y()
                .px(10.0)
                .gap(10.0)
                .radius(6.0)
                .hover(ui.selected_bg)
                .cursor(rune::Cursor::Pointer)
                .on_press(move |s: &mut AppState, _: &mut Tx| {
                    if let Panel::Import(f) = &mut s.panel
                        && let Some(row) = f.rows.get_mut(index)
                    {
                        row.selected = !row.selected
                    }
                })
                .child(check)
                .child(
                    text(name.clone())
                        .min_w(0.0)
                        .grow(1.0)
                        .help(name)
                        .font(field_font().mono())
                        .color(ui.foreground)
                        .truncate_fade(),
                ),
        );
    }
    let parse = text_button(
        ui,
        "import-parse",
        tr!(ui, "import.preview"),
        false,
        |s: &mut AppState, _: &mut Tx| {
            if let Panel::Import(f) = &mut s.panel {
                f.parse(&s.config);
            }
        },
    );
    let reload = text_button(
        ui,
        "import-ssh",
        tr!(ui, "import.reload"),
        false,
        |s: &mut AppState, _: &mut Tx| {
            if let Panel::Import(f) = &mut s.panel {
                f.load(crate::config::home_dir().join(".ssh"), s.wake.clone());
            }
        },
    );
    let daemon = switch(
        ui,
        "import-daemon",
        tr!(ui, "machine.hosted"),
        tr!(ui, "import.hostedHelp"),
        !form.direct,
        |s, _| {
            if let Panel::Import(f) = &mut s.panel {
                f.direct = !f.direct;
            }
        },
    );
    let mut body = col()
        .w_full()
        .gap(14.0)
        .child(hint(ui, tr!(ui, "import.configHelp")))
        .child(field(
            ui,
            tr!(ui, "import.paste"),
            0,
            &form.input,
            true,
            "dev@host:2222\nssh -p 22 user@server",
        ))
        .child(row().gap(8.0).child(parse).child(reload))
        .child(daemon)
        .child(divider(ui))
        .child(hint(ui, form.summary.clone()));
    if !form.rows.is_empty() {
        let narrowed = !form.filter.text.trim().is_empty();
        let mut tools = row()
            .key("import-actions")
            .center_y()
            .gap(8.0)
            .w_full()
            .child(text_button(
                ui,
                "import-all",
                if narrowed {
                    tr!(ui, "import.matching")
                } else if all {
                    tr!(ui, "import.deselect")
                } else {
                    tr!(ui, "import.select")
                },
                false,
                |s: &mut AppState, _: &mut Tx| {
                    if let Panel::Import(f) = &mut s.panel {
                        f.select_results();
                    }
                },
            ));
        if form.rows.len() >= crate::import::FILTER_AT {
            tools = tools.child(
                text_input(&form.filter, field_font())
                    .key("import-filter")
                    .label(tr!(ui, "import.filter"))
                    .single_line()
                    .grow(1.0)
                    .min_w(0.0)
                    .h(32.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(7.0)
                    .fill(ui.field_bg)
                    .border(1.0, ui.border)
                    .hover_border(ui.faint)
                    .color(ui.foreground)
                    .placeholder(tr!(ui, "import.filterHint"), ui.faint)
                    .on_edit(|s: &mut AppState| {
                        if let Panel::Import(f) = &mut s.panel {
                            f.limit = crate::import::PAGE_SIZE;
                            &mut f.filter
                        } else {
                            &mut s.scratch
                        }
                    })
                    .on_escape(|s: &mut AppState, tx: &mut Tx| {
                        if let Panel::Import(f) = &mut s.panel
                            && !f.filter.text.is_empty()
                        {
                            f.filter = TextEdit::default();
                            tx.focus("import-filter", false);
                        } else {
                            s.dismiss_panel();
                        }
                    }),
            );
        }
        if !form.filter.text.is_empty() {
            tools = tools.child(icon_button(
                ui,
                "import-clear".into(),
                tr!(ui, "import.clear"),
                "×",
                |s, tx| {
                    if let Panel::Import(f) = &mut s.panel {
                        f.filter = TextEdit::default();
                        tx.focus("import-filter", false);
                    }
                },
            ));
        }
        body = body.child(tools).child(list);
        if matches.next().is_some() {
            body = body.child(row().key("more-servers").child(text_button(
                ui,
                "import-more",
                tr!(ui, "list.more"),
                false,
                |s, _| {
                    if let Panel::Import(f) = &mut s.panel {
                        f.limit += crate::import::PAGE_SIZE;
                    }
                },
            )));
        }
    }
    body
}

pub(super) fn panel(ui: &Ui, state: &AppState, overlays: &mut Vec<El>) -> Option<El> {
    let (title, content, save, error, delete) = match &state.panel {
        Panel::None => return None,
        #[cfg(unix)]
        Panel::Inbox => return Some(super::inbox::view(ui, state)),
        #[cfg(not(unix))]
        Panel::Inbox => return None,
        Panel::Machine(form) => {
            let local = form
                .id
                .as_deref()
                .and_then(|id| state.config.machine(id))
                .is_some_and(crate::config::Machine::is_local);
            let title = if local {
                tr!(ui, "machine.localSettings")
            } else if form.id.is_none() {
                tr!(ui, "machine.add")
            } else {
                tr!(ui, "machine.settings")
            };
            (
                title,
                machine(ui, form, local),
                if form.id.is_none() {
                    tr!(ui, "form.connect")
                } else {
                    tr!(ui, "form.save")
                }
                .to_owned(),
                form.error.as_ref(),
                !local && form.id.is_some(),
            )
        }
        Panel::Page(form) => (
            tr!(ui, "workspace.settings"),
            page(ui, form),
            tr!(ui, "form.save").into(),
            form.error.as_ref(),
            state.config.pages.len() > 1,
        ),
        Panel::Settings(form) => (
            tr!(ui, "settings.title"),
            settings::view(ui, state, form, overlays),
            tr!(ui, "form.save").into(),
            form.error.as_ref(),
            false,
        ),
        Panel::Import(form) => (
            tr!(ui, "import.title"),
            import(ui, form),
            if form.previewed != form.input.text {
                tr!(ui, "import.preview").into()
            } else if form.pending.is_some() {
                tr!(ui, "import.reading").into()
            } else {
                tr!(
                    ui,
                    "import.selected",
                    count = form.rows.iter().filter(|c| c.selected).count()
                )
            },
            None,
            false,
        ),
    };
    let mut actions = row().key("form-actions").w_full().gap(9.0).center_y();
    if let Panel::Settings(form) = &state.panel
        && form.tab == crate::manage::SettingsTab::Appearance
    {
        actions = actions.child(settings::reset(ui));
    }
    if delete {
        actions = actions.child(text_button(
            ui,
            "form-delete",
            if state.confirm_delete {
                tr!(ui, "form.confirmDelete")
            } else {
                tr!(ui, "form.delete")
            },
            false,
            |s: &mut AppState, _: &mut Tx| {
                if !s.confirm_delete {
                    s.confirm_delete = true;
                    return;
                }
                match &s.panel {
                    Panel::Page(f) => {
                        let id = f.page_id.clone();
                        s.dismiss_panel();
                        s.remove_page(&id);
                    }
                    Panel::Machine(f) => {
                        if let Some(id) = f.id.clone() {
                            s.delete_machine(&id);
                        }
                    }
                    _ => {}
                }
            },
        ));
    }
    actions = actions
        .child(el().grow(1.0))
        .child(text_button(
            ui,
            "form-cancel",
            tr!(ui, "form.cancel"),
            false,
            |s: &mut AppState, _: &mut Tx| s.dismiss_panel(),
        ))
        .child(text_button(
            ui,
            "form-save",
            save,
            true,
            |s: &mut AppState, _: &mut Tx| s.submit_form(),
        ));
    const FORM_WIDTH: f32 = 630.0;
    let mut wrap = ui.panel.column(FORM_WIDTH, 18.0).key("panel").child(
        ui.panel
            .heading(FORM_WIDTH)
            .child(
                text(title)
                    .font(TextStyle::new(21.0, 600.0))
                    .color(ui.foreground),
            )
            .child(el().grow(1.0))
            .child(icon_button(
                ui,
                "close-panel".into(),
                tr!(ui, "form.close"),
                "×",
                |s, _| s.dismiss_panel(),
            )),
    );
    let scroll_key = if let Panel::Settings(form) = &state.panel {
        wrap = wrap.child(settings::tabs(ui, form).key("settings-tabs"));
        format!("settings-scroll-{:?}", form.tab)
    } else {
        format!("form-scroll-{title}")
    };
    wrap = wrap.child(
        col()
            .key(scroll_key)
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .scroll(rune::ScrollSpec::default())
            .child(content),
    );
    if state.confirm_delete {
        wrap = wrap.child(
            hint(ui, tr!(ui, "form.deleteHelp"))
                .key("delete-help")
                .color(ui.warning),
        );
    } else if let Some(error) = error {
        wrap = wrap.child(hint(ui, error.clone()).key("field-error").color(ui.warning));
    }
    Some(present(
        state,
        col()
            .key(if matches!(state.panel, Panel::Settings(_)) {
                "section-settings".to_owned()
            } else {
                format!("section-{title}")
            })
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .center()
            .on_escape(|s: &mut AppState, _: &mut Tx| s.dismiss_panel())
            .child(wrap.child(divider(ui).key("form-separator")).child(actions)),
        0.0,
        8.0,
    ))
}
