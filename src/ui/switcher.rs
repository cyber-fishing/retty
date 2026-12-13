//! Search across machines, workspaces and commands without sending text to a PTY.

use super::*;
use rune::Key;

#[derive(Clone)]
enum Target {
    Workspace(String),
    Command(fn(&mut AppState)),
}
impl Target {
    fn open(&self, state: &mut AppState) {
        state.close_panel();
        match self {
            Self::Workspace(id) => state.select_page(id),
            Self::Command(run) => run(state),
        }
    }
}

struct Choice {
    icon: &'static rune::Icon,
    title: String,
    secondary: String,
    target: Target,
}

fn choices(ui: &Ui, state: &AppState, query: &str) -> Vec<Choice> {
    let terms = query.to_lowercase();
    let matches = |label: &str, hint: &str| {
        let searchable = format!("{label} {hint}").to_lowercase();
        terms
            .split_whitespace()
            .all(|word| searchable.contains(word))
    };
    let mut list = Vec::new();
    for machine in &state.config.machines {
        let name = machine.display_name(ui.messages);
        let keywords = machine.destination().map_or_else(
            || name.to_owned(),
            |destination| format!("{name} {destination}"),
        );
        for page in state.config.pages_of(&machine.id) {
            let title = page.display_name(ui.messages);
            if matches(title, &keywords) {
                list.push(Choice {
                    icon: &PAGE,
                    title: title.to_owned(),
                    secondary: name.to_owned(),
                    target: Target::Workspace(page.id.clone()),
                });
            }
        }
    }
    type Command = (
        &'static rune::Icon,
        &'static str,
        &'static str,
        &'static str,
        fn(&mut AppState),
    );
    let commands: &[Command] = &[
        (
            &PLUS,
            tr!(ui, "terminal.add"),
            "⌘ T",
            "Ctrl Shift T",
            AppState::add_terminal,
        ),
        (
            &SPLIT,
            tr!(ui, "terminal.toggleSplit"),
            "⌘ D",
            "Ctrl Shift D",
            AppState::open_split,
        ),
        (
            &INBOX,
            tr!(ui, "inbox.title"),
            "⇧ ⌘ I",
            "Ctrl Shift I",
            AppState::open_inbox,
        ),
        (&SERVER, tr!(ui, "machine.add"), "SSH", "SSH", |s| {
            s.open_machine_form(None)
        }),
        (
            &IMPORT_FOLDER,
            tr!(ui, "import.title"),
            "SSH",
            "SSH",
            AppState::open_import,
        ),
        (
            &SETTINGS,
            tr!(ui, "settings.title"),
            "⌘ ,",
            "Ctrl ,",
            AppState::open_settings,
        ),
        (
            &TOOLS,
            tr!(ui, "tools.title"),
            "⇧ ⌘ B",
            "Ctrl Shift Alt B",
            AppState::toggle_tools,
        ),
        (
            &PROMPT,
            tr!(ui, "terminal.clear"),
            "⇧ ⌘ K",
            "Ctrl Shift Alt K",
            AppState::clear_history,
        ),
    ];
    for &(icon, title, mac, other, run) in commands {
        let hint = if cfg!(target_os = "macos") {
            mac
        } else {
            other
        };
        if matches(title, hint) {
            list.push(Choice {
                icon,
                title: title.into(),
                secondary: hint.into(),
                target: Target::Command(run),
            });
        }
    }
    list
}

pub(super) fn view(ui: &Ui, state: &AppState) -> El {
    let Panel::Switcher { query, selected } = &state.panel else {
        unreachable!()
    };
    let results = choices(ui, state, &query.text);
    let count = results.len();
    let active = (*selected).min(count.saturating_sub(1));
    let choice = results.get(active).map(|c| c.target.clone());
    let mut items = col()
        .w_full()
        .gap(1.0)
        .px(10.0)
        .pb(10.0)
        .min_h(0.0)
        .grow(1.0)
        .scroll(rune::ScrollSpec::default())
        .key("quick-list");
    let mut prior_group = None;
    for (index, item) in results.into_iter().enumerate() {
        let group = matches!(item.target, Target::Workspace(_));
        if prior_group != Some(group) {
            prior_group = Some(group);
            items = items.child(
                row()
                    .key(format!("switch-section-{group}"))
                    .h(34.0)
                    .px(10.0)
                    .center_y()
                    .child(
                        text(if group {
                            tr!(ui, "switch.pages")
                        } else {
                            tr!(ui, "switch.actions")
                        })
                        .font(label_font(11.5, 600.))
                        .color(ui.muted),
                    ),
            );
        }
        let selected = index == active;
        items = items.child(
            button(ui, row())
                .key(format!("switch-item-{index}"))
                .role("button")
                .label(item.title.clone())
                .w_full()
                .h(41.)
                .px(11.)
                .radius(7.)
                .center_y()
                .gap(11.)
                .fill(if selected {
                    ui.accent.alpha(0.15)
                } else {
                    rune::Color::TRANSPARENT
                })
                .on_press(move |s: &mut AppState| item.target.open(s))
                .child(symbol(
                    item.icon,
                    16.,
                    if selected { ui.accent } else { ui.muted },
                ))
                .child(
                    text(item.title)
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade()
                        .color(ui.foreground)
                        .font(field_font()),
                )
                .child(
                    text(item.secondary)
                        .max_w(200.)
                        .truncate_fade()
                        .color(ui.muted)
                        .font(label_font(12., 500.)),
                ),
        );
    }
    if count == 0 {
        items = items.child(
            row().h(80.).w_full().center().child(
                text(tr!(ui, "switch.none"))
                    .font(field_font())
                    .color(ui.muted),
            ),
        );
    }
    let field = text_input(query, label_font(15., 500.))
        .key("quick-query")
        .label(tr!(ui, "switch.title"))
        .placeholder(tr!(ui, "switch.hint"), ui.faint)
        .single_line()
        .min_w(0.)
        .grow(1.)
        .h(35.)
        .py(6.)
        .color(ui.foreground)
        .on_edit(|s: &mut AppState| {
            if let Panel::Switcher { selected, .. } = &mut s.panel {
                *selected = 0
            }
            s.form_field(0)
        })
        .on_input_key(move |s: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
            let direction = match e.key {
                Key::Down => 1,
                Key::Up => -1,
                _ => return false,
            };
            if let Panel::Switcher { selected, .. } = &mut s.panel
                && count > 0
            {
                *selected = (active as isize + direction).rem_euclid(count as isize) as usize;
                tx.scroll_into_view(format!("switch-item-{selected}"));
            }
            true
        })
        .on_submit(move |s: &mut AppState, _: &mut Tx| {
            if let Some(item) = &choice {
                item.open(s)
            }
        })
        .on_escape(|s: &mut AppState, _: &mut Tx| s.close_panel());
    let body = col()
        .key("quick-switcher")
        .label(tr!(ui, "switch.title"))
        .w_full()
        .h_full()
        .child(
            row()
                .w_full()
                .h(64.)
                .px(18.)
                .gap(12.)
                .center_y()
                .border_sides([0., 0., 1., 0.], ui.border)
                .child(symbol(&FIND, 19., ui.muted))
                .child(field)
                .child(
                    button(ui, row())
                        .key("close-panel")
                        .px(8.)
                        .h(30.)
                        .radius(7.)
                        .on_press(|s: &mut AppState| s.close_panel())
                        .child(text("Esc").color(ui.muted).font(label_font(12., 600.))),
                ),
        )
        .child(items)
        .child(
            row()
                .w_full()
                .h(40.)
                .px(18.)
                .center_y()
                .gap(17.)
                .border_sides([1., 0., 0., 0.], ui.border)
                .child(
                    text(format!("↑ ↓  {}", tr!(ui, "switch.select")))
                        .font(label_font(11., 500.))
                        .color(ui.muted),
                )
                .child(
                    text(format!("↵  {}", tr!(ui, "switch.open")))
                        .font(label_font(11., 500.))
                        .color(ui.muted),
                ),
        );
    dialog(ui, state, body, 560., (ui.panel.height * 0.84).min(474.))
}
