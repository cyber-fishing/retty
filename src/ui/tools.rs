use super::*;

fn idle_label(ui: &Ui, seconds: u64) -> String {
    match seconds {
        0..=59 => tr!(ui, "tools.recent").to_owned(),
        60..=3599 => tr!(ui, "tools.minutes", minutes = seconds / 60),
        _ => tr!(ui, "tools.hours", hours = seconds / 3600),
    }
}

pub(super) fn tools(ui: &Ui, state: &AppState) -> El {
    let page = state.config.active_page();
    let machine = state.config.machine(&page.machine_id);
    let running = state
        .sessions
        .iter()
        .filter(|s| {
            s.alive()
                && state
                    .config
                    .page(&s.page_id)
                    .is_some_and(|p| p.machine_id == page.machine_id)
        })
        .count();

    let mut connection = col()
        .w_full()
        .gap(6.0)
        .child(section_title(ui, tr!(ui, "tools.connection")));
    if let Some(machine) = machine {
        connection = connection.child(
            text(machine.display_name(ui.messages).to_owned())
                .font(type_::LABEL)
                .color(ui.foreground)
                .w_full()
                .wrap_anywhere(),
        );
        if let Some(destination) = machine.destination() {
            connection = connection.child(
                text(tr!(ui, "tools.ssh", destination = destination))
                    .font(type_::MONO_CAPTION)
                    .color(ui.muted)
                    .w_full()
                    .wrap_anywhere(),
            );
        }
    }
    connection = connection.child(
        text(tr!(
            ui,
            "tools.running",
            running = running,
            status = state.daemon_label()
        ))
        .font(type_::LABEL)
        .color(ui.muted)
        .w_full()
        .wrap_anywhere(),
    );

    #[cfg(unix)]
    if let Some(machine) = machine
        && machine.remote_daemon
        && state.focused_session().is_none_or(|s| s.hosted_remote)
    {
        let host = machine.id.clone();
        let id = state.focused_id();
        let connected = state.focused_session().is_some_and(|s| {
            s.alive() || matches!(s.status(), crate::terminal::SessionStatus::Connecting(_))
        });
        connection = connection.child(row().child(text_button(
            ui,
            "host-connect",
            if connected {
                tr!(ui, "tools.disconnect")
            } else {
                tr!(ui, "terminal.reconnect")
            },
            false,
            move |s, _| {
                if connected {
                    s.disconnect_host(&host);
                } else if let Some(id) = id {
                    s.resume_page();
                    s.restart_terminal(id);
                } else {
                    s.add_terminal();
                }
            },
        )));
    }
    let mut forwards = col()
        .w_full()
        .gap(8.0)
        .child(section_title(ui, tr!(ui, "tools.forwards")));
    let mappings = state.forwards.list();
    if mappings.is_empty() {
        forwards = forwards.child(
            text(if cfg!(target_os = "macos") {
                tr!(ui, "tools.forwardMac")
            } else {
                tr!(ui, "tools.forward")
            })
            .font(type_::LABEL)
            .color(ui.faint)
            .w_full()
            .wrap_anywhere(),
        );
    }
    for mapping in mappings {
        let machine_name = state
            .config
            .machine(&mapping.machine_id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| mapping.machine_id.clone());
        let (id, port, pinned) = (mapping.id, mapping.local_port, mapping.pinned);
        let mut item = col()
            .key(format!("forward-{id}"))
            .w_full()
            .gap(4.0)
            .px(8.0)
            .py(8.0)
            .radius(6.0)
            .fill(ui.selected_bg)
            .child(
                text(format!(
                    "{machine_name} {}:{} → localhost:{port}",
                    mapping.remote_host, mapping.remote_port
                ))
                .font(type_::MONO_CAPTION)
                .color(ui.foreground)
                .w_full()
                .wrap_anywhere(),
            )
            .child(
                text(tr!(
                    ui,
                    "tools.connections",
                    count = mapping.active_connections,
                    idle = idle_label(ui, mapping.last_used.elapsed().as_secs()),
                    pinned = if pinned {
                        format!(" · {}", tr!(ui, "tools.isPinned"))
                    } else {
                        String::new()
                    }
                ))
                .font(type_::LABEL)
                .color(ui.muted)
                .w_full()
                .wrap_anywhere(),
            );
        if let Some(error) = &mapping.last_error {
            item = item.child(
                text(error.clone())
                    .font(type_::LABEL)
                    .color(ui.warning)
                    .w_full()
                    .wrap_anywhere(),
            );
        }
        let link = state
            .forward_urls
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("http://127.0.0.1:{port}/"));
        let copy = link.clone();
        item = item.child(
            row()
                .gap(5.0)
                .center_y()
                .flex_wrap()
                .child(
                    text_button(
                        ui,
                        format!("forward-open-{id}"),
                        tr!(ui, "file.open"),
                        false,
                        move |s: &mut AppState, tx: &mut Tx| {
                            if let Err(e) = tx.open_url(&link) {
                                s.notice =
                                    Some(tr!("tools.openError", error = format_args!("{e:?}")));
                            }
                        },
                    )
                    .px(8.0),
                )
                .child(icon_button(
                    ui,
                    format!("forward-copy-{id}"),
                    tr!(ui, "tools.copy"),
                    "copy",
                    move |s, tx| {
                        tx.copy(copy.clone());
                        s.notice = Some(tr!("tools.copied").into());
                    },
                ))
                .child(
                    text_button(
                        ui,
                        format!("forward-pin-{id}"),
                        if pinned {
                            tr!(ui, "tools.unpin")
                        } else {
                            tr!(ui, "tools.pin")
                        },
                        false,
                        move |s: &mut AppState, _: &mut Tx| {
                            s.forwards.set_pinned(id, !pinned);
                        },
                    )
                    .px(8.0),
                )
                .child(
                    text_button(
                        ui,
                        format!("forward-close-{id}"),
                        tr!(ui, "terminal.dismiss"),
                        false,
                        move |s: &mut AppState, _: &mut Tx| {
                            s.forwards.close(id);
                            s.forward_urls.remove(&id);
                        },
                    )
                    .px(8.0),
                ),
        );
        forwards = forwards.child(item);
    }

    let mut share = col()
        .w_full()
        .gap(6.0)
        .child(section_title(ui, tr!(ui, "tools.share")));
    match machine {
        Some(machine) if !machine.is_local() => {
            let id = machine.id.clone();
            let port = machine
                .network_share()
                .map(|share| share.remote_port)
                .unwrap_or_else(|| retty_net::share::default_share_port(&machine.id));
            share = share
                .child(
                    text(if machine.share_network {
                        tr!(ui, "tools.shared", port = port)
                    } else {
                        tr!(ui, "tools.unshared").to_owned()
                    })
                    .font(type_::LABEL)
                    .color(ui.muted)
                    .w_full()
                    .wrap_anywhere(),
                )
                .child(text_button(
                    ui,
                    "toggle-share",
                    if machine.share_network {
                        tr!(ui, "tools.shareOff")
                    } else {
                        tr!(ui, "tools.shareOn")
                    },
                    !machine.share_network,
                    move |s: &mut AppState, _: &mut Tx| s.toggle_share(&id),
                ));
        }
        _ => {
            share = share.child(
                text(tr!(ui, "tools.local"))
                    .font(type_::LABEL)
                    .color(ui.faint)
                    .w_full()
                    .wrap_anywhere(),
            );
        }
    }

    col()
        .key("tools")
        .w(TOOLS_WIDTH)
        .h_full()
        .px(14.0)
        .pt(16.0)
        .gap(22.0)
        .fill(ui.sidebar_bg)
        .border_sides([0.0, 0.0, 0.0, 1.0], ui.border)
        .child(
            row()
                .center_y()
                .child(
                    text(tr!(ui, "tools.title"))
                        .font(type_::TITLE)
                        .color(ui.foreground),
                )
                .child(el().grow(1.0))
                .child(icon_button(
                    ui,
                    "close-tools".into(),
                    tr!(ui, "tools.close"),
                    "›",
                    |s: &mut AppState, _: &mut Tx| {
                        s.tools_open = false;
                        s.save();
                    },
                )),
        )
        .child(
            col()
                .key("tool-scroll")
                .scroll(rune::ScrollSpec::default())
                .min_h(0.0)
                .grow(1.0)
                .w_full()
                .pb(14.0)
                .gap(20.0)
                .child(connection)
                .child(forwards)
                .child(share),
        )
}
