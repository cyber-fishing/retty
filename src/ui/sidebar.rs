use super::*;

fn page_row(state: &AppState, page: &crate::config::WorkPage) -> El {
    let selected = page.id == state.config.active_page().id;
    if let Some((renaming, field)) = &state.renaming
        && *renaming == page.id
    {
        return row()
            .key(format!("page-{}", page.id))
            .h(32.0)
            .pl(18.0)
            .pr(6.0)
            .center_y()
            .child(
                text_input(field, field_font())
                    .key(RENAME_FIELD)
                    .label("重命名工作页")
                    .single_line()
                    .grow(1.0)
                    .h(26.0)
                    .px(6.0)
                    .radius(5.0)
                    .fill(field_bg())
                    .border(1.0, accent())
                    .color(foreground())
                    .on_edit(|s: &mut AppState| s.rename_field())
                    .on_submit(|s: &mut AppState, _: &mut Tx| s.commit_rename())
                    .on_escape(|s: &mut AppState, _: &mut Tx| s.cancel_rename()),
            );
    }
    let page_id = page.id.clone();
    let rename_id = page.id.clone();
    let count = state.terminal_count(&page.id);
    let mut item = row()
        .key(format!("page-{}", page.id))
        .role("button")
        .label(page.name.clone())
        .h(34.0)
        .hover(foreground().alpha(0.05))
        .cursor(rune::Cursor::Pointer)
        .pl(24.0)
        .pr(4.0)
        .center_y()
        .gap(4.0)
        .radius(6.0)
        .fill(if selected {
            selected_bg()
        } else {
            sidebar_bg()
        })
        .on_press(move |s: &mut AppState, _: &mut Tx| s.select_page(&page_id))
        .on_double_press(move |s: &mut AppState, tx: &mut Tx| s.start_rename(&rename_id, tx))
        .child(symbol(
            &PAGE,
            15.0,
            if selected { accent() } else { faint() },
        ))
        .child(
            text(page.name.clone())
                .min_w(0.0)
                .shrink()
                .font(field_font())
                .color(if selected { foreground() } else { muted() })
                .truncate_fade(),
        )
        .child(el().grow(1.0));
    if selected {
        let (up, down, settings) = (page.id.clone(), page.id.clone(), page.id.clone());
        if state.config.pages_of(&page.machine_id).count() > 1 {
            item = item
                .child(icon_button(
                    format!("page-up-{}", page.id),
                    "上移工作页",
                    "↑",
                    move |s: &mut AppState, _: &mut Tx| s.move_page(&up, -1),
                ))
                .child(icon_button(
                    format!("page-down-{}", page.id),
                    "下移工作页",
                    "↓",
                    move |s: &mut AppState, _: &mut Tx| s.move_page(&down, 1),
                ));
        }
        item = item.child(icon_button(
            format!("page-settings-{}", page.id),
            "工作页设置",
            "⚙",
            move |s: &mut AppState, _: &mut Tx| s.open_page_settings(&settings),
        ));
    } else if count > 0 {
        item = item.child(
            text(count.to_string())
                .font(type_::MONO_CAPTION)
                .color(faint()),
        );
    }
    item
}

pub(super) fn sidebar(state: &AppState) -> El {
    let mut machines = col()
        .key("machines")
        .gap(14.0)
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(rune::ScrollSpec::default());
    for machine in &state.config.machines {
        let new_page_id = machine.id.clone();
        let edit_id = machine.id.clone();
        let toggle_id = machine.id.clone();
        let hidden = state.collapsed.contains(&machine.id);
        let mut status = faint();
        for session in &state.sessions {
            if !state
                .config
                .page(&session.page_id)
                .is_some_and(|page| page.machine_id == machine.id)
            {
                continue;
            }
            match session.status() {
                crate::terminal::SessionStatus::Running => {
                    status = online();
                    break;
                }
                crate::terminal::SessionStatus::Connecting(_) => status = accent(),
                crate::terminal::SessionStatus::Lost(_) => status = warning(),
                _ => {}
            }
        }
        #[cfg(unix)]
        if state.inbox.watching(&machine.id) {
            status = online();
        }
        let label = row()
            .key(format!("machine-toggle-{}", machine.id))
            .min_w(0.0)
            .grow(1.0)
            .role("button")
            .label(machine.name.clone())
            .h(30.0)
            .px(4.0)
            .radius(6.0)
            .center_y()
            .gap(7.0)
            .cursor(rune::Cursor::Pointer)
            .hover(foreground().alpha(0.055))
            .on_press(move |s: &mut AppState, _: &mut Tx| {
                if !s.collapsed.remove(&toggle_id) {
                    s.collapsed.insert(toggle_id.clone());
                }
                s.save();
            })
            .child(symbol(if hidden { &RIGHT } else { &DOWN }, 14.0, muted()))
            .child(dot(if machine.is_local() { online() } else { status }))
            .child(
                text(machine.name.clone())
                    .font(TextStyle::new(13.0, 600.0))
                    .color(foreground())
                    .truncate_fade()
                    .shrink(),
            );
        let header = row()
            .key(format!("machine-row-{}", machine.id))
            .h(32.0)
            .w_full()
            .gap(3.0)
            .center_y()
            .pr(4.0)
            .child(label)
            .child(icon_button(
                format!("edit-machine-{}", machine.id),
                "设备设置",
                "⚙",
                move |s, _| s.open_machine_form(Some(&edit_id)),
            ))
            .child(icon_button(
                format!("new-page-{}", machine.id),
                "新建工作页",
                "+",
                move |s, _| s.new_page(&new_page_id),
            ));
        let mut group = col()
            .key(format!("machine-{}", machine.id))
            .w_full()
            .gap(3.0)
            .child(header);
        if !hidden {
            for page in state.config.pages_of(&machine.id) {
                group = group.child(present(state, page_row(state, page), 0.0, -5.0));
            }
        }
        machines = machines.child(group);
    }
    let action = |key: &'static str,
                  label: &'static str,
                  icon: &'static rune::Icon,
                  handler: fn(&mut AppState)| {
        button(row())
            .key(key)
            .role("button")
            .label(label)
            .w_full()
            .h(35.0)
            .px(10.0)
            .center_y()
            .gap(11.0)
            .radius(7.0)
            .on_press(move |s: &mut AppState, _: &mut Tx| handler(s))
            .child(symbol(icon, 17.0, muted()))
            .child(text(label).font(field_font()).color(foreground()))
    };
    let inbox = action("inbox", "收件箱", &INBOX, AppState::open_inbox);
    #[cfg(unix)]
    let inbox = {
        let n = state.inbox.unread() + state.inbox.pending();
        let row = if matches!(state.panel, Panel::Inbox) {
            inbox.fill(selected_bg())
        } else {
            inbox
        };
        if n == 0 {
            row
        } else {
            row.child(el().grow(1.0)).child(
                el().px(7.0)
                    .h(19.0)
                    .center()
                    .radius(10.0)
                    .fill(accent())
                    .child(text(n.to_string()).font(type_::MONO_CAPTION).color(bg())),
            )
        }
    };
    let bar = col()
        .key("sidebar")
        .w(SIDEBAR_WIDTH)
        .h_full()
        .px(11.0)
        .py(12.0)
        .gap(13.0)
        .fill(sidebar_bg())
        .border_sides([0.0, 1.0, 0.0, 0.0], border())
        .child(
            row()
                .key("brand")
                .h(32.0)
                .px(6.0)
                .center_y()
                .gap(10.0)
                .child(
                    el().size(25.0, 25.0)
                        .center()
                        .radius(7.0)
                        .fill(accent())
                        .child(symbol(&PROMPT, 19.0, bg())),
                )
                .child(
                    text("Retty")
                        .font(TextStyle::new(16.0, 600.0))
                        .color(foreground()),
                )
                .child(el().grow(1.0))
                .child(icon_button(
                    "collapse-sidebar".into(),
                    "收起侧栏",
                    "‹",
                    |s, _| {
                        s.sidebar_open = false;
                        s.save();
                    },
                )),
        )
        .child(machines)
        .child(
            col()
                .gap(1.0)
                .child(inbox)
                .child(action("add-machine", "添加服务器", &PLUS, |s| {
                    s.open_machine_form(None)
                }))
                .child(action(
                    "import-machines",
                    "导入服务器",
                    &IMPORT,
                    AppState::open_import,
                ))
                .child(el().w_full().h(1.0).my(7.0).fill(border()))
                .child(
                    action("settings", "设置", &SETTINGS, AppState::open_settings)
                        .child(el().grow(1.0))
                        .child(
                            text(if cfg!(target_os = "macos") {
                                "⌘ ,"
                            } else {
                                "Ctrl ,"
                            })
                            .font(type_::MONO_CAPTION)
                            .color(faint()),
                        ),
                ),
        );
    present(state, bar, -20.0, 0.0)
}
