use super::*;

fn forward_label(ui: &Ui, mapping: &retty_net::forward::Mapping) -> String {
    let host = &mapping.remote_host;
    let remote = if host.contains(':') {
        format!("[{host}]:{}", mapping.remote_port)
    } else {
        format!("{host}:{}", mapping.remote_port)
    };
    tr!(
        ui,
        "sidebar.forward",
        local = mapping.local_port,
        remote = remote
    )
}

/// Only show confirmed channels. A reverse SOCKS listener is separate from
/// the number of local ports forwarding to this machine.
pub(super) fn network_badges(ui: &Ui, state: &AppState, host: &str, sidebar: bool) -> Option<El> {
    let shared = state.shared_port(host);
    let mut details = Vec::new();
    if let Some(port) = shared {
        details.push(tr!(ui, "sidebar.reverse", port = port));
    }
    let mut count = 0;
    for mapping in ui.mappings.iter().filter(|m| m.machine_id == host) {
        count += 1;
        details.push(forward_label(ui, mapping));
    }
    if details.is_empty() {
        return None;
    }

    let key = if sidebar {
        format!("network-{host}")
    } else {
        format!("status-network-{host}")
    };
    let host = host.to_owned();
    let help = details.join("\n");
    let mut group = button(ui, row())
        .key(key.clone())
        .role("button")
        .label(format!("{} · {help}", tr!(ui, "sidebar.connections")))
        .help(help)
        .h(26.)
        .px(5.)
        .gap(9.)
        .center_y()
        .radius(6.)
        .on_press(move |s: &mut AppState| s.machine_tools(&host));
    if shared.is_some() {
        group = group.child(symbol(&GLOBE, 15., ui.online).key(format!("{key}-share")));
    }
    if count > 0 {
        group = group.child(
            row()
                .key(format!("{key}-forwards"))
                .center_y()
                .gap(3.)
                .child(symbol(&PORT_FORWARD, 16., ui.accent))
                .child(
                    text(count.to_string())
                        .key(format!("{key}-count"))
                        .font(label_font(11.5, 550.).mono())
                        .color(ui.body),
                ),
        );
    }
    Some(group)
}

fn idle_label(ui: &Ui, seconds: u64) -> String {
    match seconds {
        0..=59 => tr!(ui, "tools.recent").to_owned(),
        60..=3599 => tr!(ui, "tools.minutes", minutes = seconds / 60),
        _ => tr!(ui, "tools.hours", hours = seconds / 3600),
    }
}

fn detail(ui: &Ui, label: &'static str, value: String) -> El {
    row()
        .w_full()
        .gap(14.)
        .center_y()
        .child(text(label).font(label_font(12., 550.)).color(ui.muted))
        .child(el().grow(1.))
        .child(
            text(value.clone())
                .font(label_font(12., 500.).mono())
                .help(value)
                .shrink()
                .min_w(0.)
                .truncate_fade()
                .color(ui.body),
        )
}

pub(super) fn tools(ui: &Ui, state: &AppState) -> El {
    let page = state.config.active_page();
    let machine_id = state.tools_machine.as_deref().unwrap_or(&page.machine_id);
    let machine = state.config.machine(machine_id);
    let running = state
        .sessions
        .iter()
        .filter(|s| {
            s.alive()
                && state
                    .config
                    .page(&s.page_id)
                    .is_some_and(|p| p.machine_id == machine_id)
        })
        .count();

    let current = machine_id == page.machine_id;
    let online = state.machine_active(machine_id);
    let mut connection = col()
        .key("connection-card")
        .w_full()
        .px(16.)
        .py(13.)
        .radius(12.)
        .fill(ui.field_bg)
        .gap(10.);
    if let Some(machine) = machine {
        let id = machine.id.clone();
        connection = connection.child(
            row()
                .w_full()
                .center_y()
                .gap(9.)
                .child(dot(if online || machine.is_local() {
                    ui.online
                } else {
                    ui.faint
                }))
                .child(
                    text(machine.display_name(ui.messages).to_owned())
                        .font(label_font(14., 650.))
                        .color(ui.foreground)
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade(),
                )
                .child(
                    glyph_button(
                        ui,
                        "tools-machine",
                        tr!(ui, "machine.edit"),
                        &SETTINGS,
                        move |s, _| s.open_machine_form(Some(&id)),
                    )
                    .size(24., 24.),
                ),
        );
        if let Some(mut destination) = machine.destination() {
            if let Some(port) = machine.port {
                destination.push_str(&format!(":{port}"));
            }
            connection = connection.child(detail(ui, "SSH", destination));
        }
    }
    let status = if current {
        state.daemon_label()
    } else if online {
        #[cfg(unix)]
        let info = state.hosts.label(machine_id);
        #[cfg(not(unix))]
        let info: Option<String> = None;
        info.unwrap_or_else(|| tr!(ui, "session.connected").to_owned())
    } else {
        tr!(ui, "session.disconnected").to_owned()
    };
    connection = connection
        .child(detail(ui, tr!(ui, "tools.connection"), status))
        .child(detail(ui, tr!(ui, "tools.terminals"), running.to_string()));
    #[cfg(unix)]
    if state.hosts.logout_risk(machine_id) {
        connection = connection.child(
            text(tr!(ui, "host.logout"))
                .key("logout-risk")
                .font(type_::LABEL)
                .w_full()
                .wrap_anywhere()
                .color(ui.warning),
        );
    }
    if current && let Some(session) = state.focused_session() {
        connection = connection.child(detail(
            ui,
            tr!(ui, "tools.cwd"),
            session.display_cwd().display().to_string(),
        ));
    }

    #[cfg(unix)]
    if let Some(machine) = machine
        && machine.remote_daemon
        && (machine_id != page.machine_id
            || state.focused_session().is_none_or(|s| s.hosted_remote))
    {
        let host = machine.id.clone();
        let id = state.focused_id();
        let connected = state.hosts.connected(machine_id)
            || current
                && state.focused_session().is_some_and(|s| {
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
                } else if !current {
                    s.toggle_tools();
                    s.connect_machine(&host);
                } else if let Some(id) = id {
                    s.resume_page();
                    s.restart_terminal(id);
                } else {
                    s.add_terminal();
                }
            },
        )));
    }
    let mut forwards = col().w_full().gap(8.0).child(
        text(tr!(ui, "tools.forwards"))
            .font(label_font(12., 650.))
            .color(ui.muted),
    );
    let mappings: Vec<_> = ui
        .mappings
        .iter()
        .filter(|m| m.machine_id == machine_id)
        .collect();
    let show_forwards = !mappings.is_empty() || machine.is_some_and(|m| !m.is_local());
    if mappings.is_empty() {
        forwards = forwards.child(
            text(if cfg!(target_os = "macos") {
                tr!(ui, "tools.forwardMac")
            } else {
                tr!(ui, "tools.forward")
            })
            .font(label_font(12., 500.))
            .color(ui.muted)
            .w_full()
            .wrap_anywhere(),
        );
    }
    for mapping in mappings {
        let (id, port, pinned) = (mapping.id, mapping.local_port, mapping.pinned);
        let mut item = col()
            .key(format!("forward-{id}"))
            .w_full()
            .gap(4.0)
            .px(12.)
            .py(12.)
            .radius(10.)
            .fill(ui.field_bg)
            .child(
                text(forward_label(ui, mapping))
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
                                s.warn(tr!("tools.openError", error = format_args!("{e:?}")));
                            }
                        },
                    )
                    .px(8.0),
                )
                .child(glyph_button(
                    ui,
                    format!("forward-copy-{id}"),
                    tr!(ui, "tools.copy"),
                    &COPY,
                    move |s, tx| {
                        tx.copy(copy.clone());
                        s.acknowledge(tr!("tools.copied"));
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

    let sharing = if let Some(machine) = machine.filter(|m| !m.is_local()) {
        let id = machine.id.clone();
        let description = if let Some(port) = state.shared_port(machine_id) {
            tr!(ui, "tools.shared", port = port)
        } else if machine.share_network {
            tr!(ui, "tools.requested").into()
        } else {
            tr!(ui, "tools.unshared").into()
        };
        forms::switch(
            ui,
            "toggle-share",
            tr!(ui, "machine.share"),
            &description,
            machine.share_network,
            move |s, _| s.toggle_share(&id),
        )
    } else {
        row()
            .gap(9.)
            .center_y()
            .w_full()
            .px(14.)
            .py(14.)
            .radius(10.)
            .fill(ui.field_bg)
            .child(symbol(&INFO, 16., ui.accent))
            .child(
                text(tr!(ui, "tools.local"))
                    .font(label_font(12., 500.))
                    .color(ui.muted)
                    .min_w(0.)
                    .grow(1.)
                    .wrap_anywhere(),
            )
    };
    let header = row()
        .w_full()
        .h(34.)
        .center_y()
        .gap(10.)
        .window_drag()
        .preserve_focus_on_press(true)
        .child(symbol(&TOOLS, 19., ui.accent))
        .child(
            text(tr!(ui, "tools.title"))
                .font(label_font(17., 700.))
                .color(ui.foreground),
        )
        .child(el().grow(1.))
        .child(glyph_button(
            ui,
            "close-tools",
            tr!(ui, "tools.close"),
            &CLOSE,
            |s, _| s.toggle_tools(),
        ));
    col()
        .key("tools")
        .w_full()
        .h_full()
        .px(20.)
        .pt(16.)
        .gap(14.)
        .child(header)
        .child(
            col()
                .key("tool-scroll")
                .scroll(rune::ScrollSpec::default())
                .min_h(0.)
                .grow(1.)
                .w_full()
                .pb(18.)
                .gap(17.)
                .child(connection)
                .child(sharing)
                .children(show_forwards.then_some(forwards)),
        )
}
