//! Full-window page overview forest and saved-machine connection picker.
//! Browsing never logs in or starts a shell.
mod tree;

use super::*;
use crate::app::SwitchMode;
use rune::Key;

#[derive(Clone)]
enum Target {
    Page(String),
    Session { page_id: String, session_id: usize },
    Machine(String),
}

impl Target {
    fn open(&self, state: &mut AppState) {
        match self {
            Self::Page(id) if state.config.page(id).is_some() => {
                state.sidebar_open = true;
                state.select_page(id);
            }
            Self::Session {
                page_id,
                session_id,
            } => {
                state.close_panel();
                if state.config.page(page_id).is_some() {
                    state.sidebar_open = true;
                    state.select_page(page_id);
                }
                if state.session(*session_id).is_some() {
                    state.activate_terminal(*session_id);
                }
            }
            Self::Machine(id) => state.connect_machine(id),
            _ => {}
        }
    }
}

struct Choice {
    title: String,
    detail: String,
    icon: &'static rune::Icon,
    target: Target,
}

fn connect_choices(ui: &Ui, state: &AppState, query: &str) -> Vec<Choice> {
    state
        .connection_options(query)
        .map(|machine| {
            let name = machine.display_name(ui.messages);
            let address = machine.destination().unwrap_or_default();
            Choice {
                title: name.into(),
                detail: if name == address {
                    String::new()
                } else {
                    address
                },
                icon: &LINK,
                target: Target::Machine(machine.id.clone()),
            }
        })
        .collect()
}

fn option(ui: &Ui, state: &AppState, item: &Choice, index: usize, selected: bool) -> El {
    let target = item.target.clone();
    let item_row = button(ui, row())
        .key(format!("switch-item-{index}"))
        .role("button")
        .label(format!("{} {}", item.title, item.detail))
        .w_full()
        .h(42.)
        .px(11.)
        .radius(8.)
        .center_y()
        .gap(10.)
        .fill(if selected {
            ui.accent.alpha(0.12)
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(move |s: &mut AppState, _: &mut Tx| target.open(s))
        .child(symbol(
            item.icon,
            16.,
            if selected { ui.accent } else { ui.muted },
        ))
        .child(
            text(item.title.clone())
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .color(ui.foreground)
                .font(field_font()),
        )
        .child(
            text(item.detail.clone())
                .max_w(210.)
                .truncate_fade()
                .color(ui.muted)
                .font(label_font(12., 500.)),
        );
    let Target::Machine(id) = &item.target else {
        return item_row;
    };
    let endpoint = state
        .config
        .machine(id)
        .and_then(crate::latency::Endpoint::machine);
    let id = id.clone();
    item_row
        .children(latency(
            ui,
            state,
            endpoint,
            format!("switch-latency-{index}"),
        ))
        .on_hover_change(move |s: &mut AppState, inside, _: &mut Tx| {
            if inside {
                s.probe_hover = Some(id.clone())
            } else if s.probe_hover.as_ref() == Some(&id) {
                s.probe_hover = None
            }
        })
}

fn connect_view(
    ui: &Ui,
    state: &AppState,
    query: &rune::TextEdit,
    selected: usize,
    selected_for: &str,
) -> El {
    let available = ui.panel.width - 48.;
    let results = connect_choices(ui, state, query.text.trim());
    let count = results.len();
    let active = if selected_for == query.text {
        selected.min(count.saturating_sub(1))
    } else {
        0
    };
    let choice = results.get(active).map(|c| c.target.clone());
    let width = f32::min(490., available);
    let mut scroller = col()
        .w_full()
        .gap(2.)
        .px(14.)
        .py(10.)
        .min_h(0.)
        .grow(1.)
        .scroll(rune::ScrollSpec::default())
        .key("quick-list");
    for (i, item) in results.iter().enumerate() {
        scroller = scroller.child(option(ui, state, item, i, active == i));
    }
    if count == 0 {
        let label = if query.text.is_empty() {
            tr!(ui, "switch.noMachines")
        } else {
            tr!(ui, "switch.none")
        };
        scroller = scroller.child(
            row()
                .key("switch-empty")
                .w_full()
                .h(68.)
                .center()
                .child(text(label).font(field_font()).color(ui.muted)),
        );
    }
    let height = (126. + 44. * count as f32)
        .clamp(192., 475.)
        .min(ui.panel.height - 52.);
    let title = tr!(ui, "sidebar.connectMachine");
    let field = text_input(query, label_font(14., 500.))
        .key("quick-query")
        .label(title)
        .placeholder(tr!(ui, "switch.machines"), ui.faint)
        .single_line()
        .min_w(0.)
        .grow(1.)
        .h(35.)
        .py(6.)
        .color(ui.foreground)
        .on_edit(|s: &mut AppState| s.form_field(0))
        .on_input_key(move |s: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
            if count == 0 {
                return false;
            }
            let next = match e.key {
                Key::Down => (active + 1).min(count - 1),
                Key::Up => active.saturating_sub(1),
                _ => return false,
            };
            if let Panel::Switcher {
                selected,
                selected_for,
                query,
                ..
            } = &mut s.panel
            {
                selected_for.clone_from(&query.text);
                *selected = next;
                tx.scroll_into_view(format!("switch-item-{next}"));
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
        .label(title)
        .w_full()
        .h_full()
        .child(
            row()
                .w_full()
                .h(55.)
                .px(17.)
                .gap(11.)
                .center_y()
                .border_sides([0., 0., 1., 0.], ui.hairline)
                .child(symbol(&LINK, 17., ui.accent))
                .child(field)
                .child(glyph_button(
                    ui,
                    "close-panel",
                    tr!(ui, "form.close"),
                    &CLOSE,
                    |s, _| s.close_panel(),
                )),
        )
        .child(scroller)
        .child(
            row()
                .h(50.)
                .px(12.)
                .center_y()
                .w_full()
                .border_sides([1., 0., 0., 0.], ui.hairline)
                .child(text_button(
                    ui,
                    "manage-servers",
                    tr!(ui, "switch.manage"),
                    false,
                    |s, _| s.open_servers_settings(),
                )),
        );
    dialog(ui, state, body, width, height)
}

fn overview_view(ui: &Ui, state: &AppState, selected: usize, selected_for: &str) -> El {
    let model = tree::build(ui, state);
    let stats = model.stats;
    let count = model.nav.len();
    let active = if selected_for == tree::OVERVIEW_INIT_MARKER {
        model.default_selected.min(count.saturating_sub(1))
    } else {
        selected.min(count.saturating_sub(1))
    };
    let choice = model.nav.get(active).map(|n| n.target.clone());
    let moves: Vec<tree::NavMoves> = model.nav.iter().map(tree::NavNode::moves).collect();
    let header_h = 52.;
    let strip_h = if count > 0 { 36. } else { 0. };
    let viewport_w = ui.panel.width;
    let viewport_h = (ui.panel.height - header_h - strip_h).max(0.);
    let mut scroller = col()
        .w_full()
        .min_h(0.)
        .grow(1.)
        .scroll_xy()
        .key("quick-list");
    if count == 0 {
        scroller = scroller.child(
            row()
                .key("switch-empty")
                .w_full()
                .min_h(viewport_h)
                .center()
                .child(
                    text(tr!(ui, "switch.noActiveConnections"))
                        .font(field_font())
                        .color(ui.muted),
                ),
        );
    } else {
        scroller = scroller.child(tree::view(
            ui, state, &model, active, viewport_w, viewport_h,
        ));
    }

    let title = tr!(ui, "switch.title");
    let mut body = col()
        .key("quick-switcher")
        .label(title)
        .w_full()
        .h_full()
        .focusable(true)
        .on_key(move |s: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
            if crate::shortcuts::matches_action(
                &s.config.shortcuts,
                crate::shortcuts::ShortcutAction::QuickSwitch,
                e,
            ) || e.key == Key::Escape
            {
                s.close_panel();
                return true;
            }
            if e.key == Key::Enter {
                if let Some(item) = &choice {
                    item.open(s);
                }
                return true;
            }
            if count == 0 {
                return false;
            }
            let m = moves[active];
            let next = match e.key {
                Key::Down => m.next.unwrap_or_else(|| (active + 1).min(count - 1)),
                Key::Up => m.prev.unwrap_or_else(|| active.saturating_sub(1)),
                Key::Left => m.parent.unwrap_or(active),
                Key::Right => m.first_child.unwrap_or(active),
                _ => return false,
            };
            if let Panel::Switcher {
                selected,
                selected_for,
                ..
            } = &mut s.panel
            {
                selected_for.clear();
                *selected = next;
                tx.scroll_into_view(format!("switch-item-{next}"));
            }
            true
        })
        .child(
            row()
                .w_full()
                .h(header_h)
                .pl(20. + ui.panel.chrome.leading)
                .pr(20. + ui.panel.chrome.trailing)
                .gap(10.)
                .center_y()
                .border_sides([0., 0., 1., 0.], ui.hairline)
                .child(symbol(&GRID, 17., ui.accent))
                .child(
                    text(title)
                        .font(label_font(14.5, 650.))
                        .color(ui.foreground),
                )
                .child(el().grow(1.))
                .child(glyph_button(
                    ui,
                    "close-panel",
                    tr!(ui, "form.close"),
                    &CLOSE,
                    |s, _| s.close_panel(),
                )),
        );
    if count > 0 {
        let stat_item = |icon_el: El, label: String, color: rune::Color| {
            row()
                .shrink_by(0.)
                .gap(5.)
                .center_y()
                .child(row().size(14., 14.).center().shrink_by(0.).child(icon_el))
                .child(
                    text(label)
                        .font(label_font(11.5, 550.))
                        .color(color)
                        .nowrap(),
                )
        };
        let mut strip = row()
            .key("overview-status-strip")
            .w_full()
            .min_h(strip_h)
            .px(20.)
            .py(6.)
            .gap(16.)
            .center_y()
            .flex_wrap()
            .fill(ui.field_bg.alpha(0.55))
            .border_sides([0., 0., 1., 0.], ui.hairline)
            .child(stat_item(
                symbol(&SERVER, 13., ui.online),
                tr!(ui, "switch.treeStatOnline", count = stats.machines),
                ui.body,
            ))
            .child(stat_item(
                if stats.working > 0 {
                    spinner(ui, 12., ui.accent)
                } else {
                    symbol(&PROMPT, 12.5, ui.faint)
                },
                tr!(ui, "switch.treeStatWorking", count = stats.working),
                if stats.working > 0 {
                    ui.accent
                } else {
                    ui.muted
                },
            ));
        if stats.attention > 0 {
            strip = strip.child(stat_item(
                symbol(&ALERT, 13., ui.warning),
                tr!(ui, "switch.treeStatAttention", count = stats.attention),
                ui.warning,
            ));
        }
        strip = strip.child(stat_item(
            symbol(&PROMPT, 12.5, ui.muted),
            tr!(ui, "switch.treeStatIdle", count = stats.idle),
            ui.muted,
        ));
        body = body.child(strip);
    }
    body = body.child(scroller);
    full_overlay(ui, state, body)
}

pub(super) fn view(ui: &Ui, state: &AppState) -> El {
    let Panel::Switcher {
        query,
        selected,
        selected_for,
        mode,
    } = &state.panel
    else {
        unreachable!()
    };
    if matches!(mode, SwitchMode::Connect) {
        connect_view(ui, state, query, *selected, selected_for)
    } else {
        overview_view(ui, state, *selected, selected_for)
    }
}
