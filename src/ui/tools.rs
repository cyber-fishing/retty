use super::*;

fn idle_label(seconds: u64) -> String {
    match seconds {
        0..=59 => "刚刚使用".to_owned(),
        60..=3599 => format!("闲置 {} 分钟", seconds / 60),
        _ => format!("闲置 {} 小时", seconds / 3600),
    }
}

pub(super) fn tools(state: &AppState) -> El {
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

    let mut connection = col().w_full().gap(6.0).child(section_title("连接"));
    if let Some(machine) = machine {
        connection = connection
            .child(
                text(machine.name.clone())
                    .font(type_::LABEL)
                    .color(foreground())
                    .w_full()
                    .wrap_anywhere(),
            )
            .child(
                text(match machine.destination() {
                    Some(destination) => format!("SSH {destination}（共享主连接）"),
                    None => "本机".to_owned(),
                })
                .font(type_::MONO_CAPTION)
                .color(muted())
                .w_full()
                .wrap_anywhere(),
            );
    }
    connection = connection.child(
        text(format!("{running} 个终端运行中 · {}", state.daemon_label()))
            .font(type_::LABEL)
            .color(muted())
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
            "host-connect",
            if connected {
                "断开并保留会话"
            } else {
                "重新连接"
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
    let mut forwards = col().w_full().gap(8.0).child(section_title("端口转发"));
    let mappings = state.forwards.list();
    if mappings.is_empty() {
        forwards = forwards.child(
            text(if cfg!(target_os = "macos") {
                "按住 ⌘ 点击远程 localhost 链接，自动转发并打开浏览器。"
            } else {
                "按住 Ctrl 点击远程 localhost 链接，自动转发并打开浏览器。"
            })
            .font(type_::LABEL)
            .color(faint())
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
            .fill(selected_bg())
            .child(
                text(format!(
                    "{machine_name} {}:{} → localhost:{port}",
                    mapping.remote_host, mapping.remote_port
                ))
                .font(type_::MONO_CAPTION)
                .color(foreground())
                .w_full()
                .wrap_anywhere(),
            )
            .child(
                text(format!(
                    "{} 个连接 · {}{}",
                    mapping.active_connections,
                    idle_label(mapping.last_used.elapsed().as_secs()),
                    if pinned { " · 已固定" } else { "" }
                ))
                .font(type_::LABEL)
                .color(muted())
                .w_full()
                .wrap_anywhere(),
            );
        if let Some(error) = &mapping.last_error {
            item = item.child(
                text(error.clone())
                    .font(type_::LABEL)
                    .color(warning())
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
                        format!("forward-open-{id}"),
                        "打开",
                        false,
                        move |s: &mut AppState, tx: &mut Tx| {
                            if let Err(e) = tx.open_url(&link) {
                                s.notice = Some(format!("无法打开转发地址：{e:?}"));
                            }
                        },
                    )
                    .px(8.0),
                )
                .child(icon_button(
                    format!("forward-copy-{id}"),
                    "复制转发链接",
                    "copy",
                    move |s, tx| {
                        tx.copy(copy.clone());
                        s.notice = Some("已复制转发链接".into());
                    },
                ))
                .child(
                    text_button(
                        format!("forward-pin-{id}"),
                        if pinned { "取消固定" } else { "固定" },
                        false,
                        move |s: &mut AppState, _: &mut Tx| {
                            s.forwards.set_pinned(id, !pinned);
                        },
                    )
                    .px(8.0),
                )
                .child(
                    text_button(
                        format!("forward-close-{id}"),
                        "关闭",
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

    let mut share = col().w_full().gap(6.0).child(section_title("本机网络共享"));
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
                        format!("已开启：远程 socks5h://127.0.0.1:{port}，新终端自动设置 ALL_PROXY 等变量")
                    } else {
                        "关闭：远程程序使用服务器自己的网络".to_owned()
                    })
                    .font(type_::LABEL)
                    .color(muted())
                    .w_full()
                    .wrap_anywhere(),
                )
                .child(text_button(
                    "toggle-share",
                    if machine.share_network {
                        "关闭共享"
                    } else {
                        "开启共享"
                    },
                    !machine.share_network,
                    move |s: &mut AppState, _: &mut Tx| s.toggle_share(&id),
                ));
        }
        _ => {
            share = share.child(
                text("本机终端直接使用本机网络。")
                    .font(type_::LABEL)
                    .color(faint())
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
        .fill(sidebar_bg())
        .border_sides([0.0, 0.0, 0.0, 1.0], border())
        .child(
            row()
                .center_y()
                .child(text("工具").font(type_::TITLE).color(foreground()))
                .child(el().grow(1.0))
                .child(icon_button(
                    "close-tools".into(),
                    "收起工具栏",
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
