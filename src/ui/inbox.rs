//! Files sent by agents go here. The list belongs to the desktop, independent
//! of the selected device. No receipt opens an application on its own.
use super::*;
mod preview;
use crate::inbox::{Entry, Filter, Phase as FilePhase};
use retty_daemon::TransferId;

pub(super) fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.2} GiB", bytes as f64 / 1_073_741_824.0),
    }
}

fn receive(id: TransferId, label: &'static str) -> El {
    text_button(format!("receive-{id}"), label, true, move |s, _| {
        s.inbox.accept(id);
    })
}

fn actions(state: &AppState, entry: &Entry) -> El {
    let file = &entry.record.file;
    let id = file.id;
    let path = entry.record.path(&state.inbox.root);
    let copy = path.clone();
    let open = path.clone();
    let reveal = path.clone();
    let name = file.name.clone();
    let buttons = row()
        .key(format!("actions-{id}"))
        .gap(6.0)
        .center_y()
        .flex_wrap();
    if state.inbox.removing(id) {
        return buttons.child(text("正在移除…").color(muted()).font(type_::LABEL));
    }
    match &entry.phase {
        FilePhase::Waiting => buttons.child(receive(id, "接收")),
        FilePhase::Paused(_) => buttons.child(receive(id, "继续")),
        FilePhase::Receiving(n) if *n > 0 && *n < file.bytes => buttons.child(text_button(
            format!("pause-{id}"),
            "暂停",
            false,
            move |s, _| {
                s.inbox.pause(id);
            },
        )),
        FilePhase::Failed(_) => buttons.child(receive(id, "重试")),
        FilePhase::Offline => {
            let host = entry.record.host.clone();
            let buttons = if state.config.machine(&host).is_some_and(|m| m.remote_daemon) {
                buttons.child(sync_button(state, host, format!("inbox-connect-{id}")))
            } else {
                buttons.child(text("来源已断开").font(type_::LABEL).color(muted()))
            };
            if entry.record.received_at.is_none() {
                buttons.child(
                    text_button(
                        format!("discard-{id}"),
                        if state.inbox.confirm_remove == Some(id) {
                            "确认清除进度"
                        } else {
                            "清除进度"
                        },
                        false,
                        move |s, _| s.inbox.remove(id),
                    )
                    .help("仅清除本机接收进度，服务器副本不受影响"),
                )
            } else {
                buttons
            }
        }
        FilePhase::Received => {
            let buttons =
                buttons
                    .child(icon_button(
                        format!("copy-file-{id}"),
                        "复制本机文件路径",
                        "copy",
                        move |s, tx| {
                            tx.copy(copy.to_string_lossy().into_owned());
                            s.inbox.mark_read(id);
                            s.notice = Some("已复制文件路径".into());
                        },
                    ))
                    .child(
                        text_button(format!("open-file-{id}"), "打开", false, move |s, tx| {
                            match tx.open_path(&open) {
                                Ok(()) => s.inbox.mark_read(id),
                                Err(e) => s.notice = Some(format!("无法打开文件：{e:?}")),
                            }
                        })
                        .px(10.0),
                    )
                    .child(
                        text_button(
                            format!("export-file-{id}"),
                            "另存为",
                            false,
                            move |_, tx| {
                                let source = path.clone();
                                let options = rune::FileDialogOptions {
                                    title: "另存文件".into(),
                                    file_name: Some(name.clone()),
                                    ..Default::default()
                                };
                                tx.save_file(options, move |s: &mut AppState, result, _| {
                                    match result {
                                        Ok(Some(target)) => s.inbox.export(id, source, target),
                                        Ok(None) => {}
                                        Err(e) => {
                                            s.notice = Some(format!("无法打开保存对话框：{e:?}"))
                                        }
                                    }
                                });
                            },
                        )
                        .px(10.0),
                    )
                    .child(
                        text_button(format!("show-file-{id}"), "定位", false, move |s, tx| {
                            match tx.reveal_path(&reveal) {
                                Ok(()) => s.inbox.mark_read(id),
                                Err(e) => s.notice = Some(format!("无法定位文件：{e:?}")),
                            }
                        })
                        .px(10.0),
                    );
            if state.inbox.preview.is_some() {
                return buttons;
            }
            buttons.child(
                text_button(
                    format!("remove-file-{id}"),
                    if state.inbox.confirm_remove == Some(id) {
                        "确认删除副本"
                    } else {
                        "删除"
                    },
                    false,
                    move |s, _| {
                        s.inbox.remove(id);
                    },
                )
                .px(10.0),
            )
        }
        _ => buttons,
    }
}

fn item(state: &AppState, entry: &Entry) -> El {
    let file = &entry.record.file;
    let (label, ink) = match &entry.phase {
        FilePhase::Received => (
            entry.record.age(),
            if entry.unread { online() } else { muted() },
        ),
        FilePhase::Waiting => ("等待接收".into(), accent()),
        FilePhase::Queued => ("排队中".into(), muted()),
        FilePhase::Offline => ("重连后可续传".into(), warning()),
        FilePhase::Paused(n) => (format!("已暂停  {}%", 100 * n / file.bytes.max(1)), muted()),
        FilePhase::Receiving(n) if *n == file.bytes => ("正在校验".into(), accent()),
        FilePhase::Receiving(n) => {
            let mut progress = format!("接收中  {}%", 100 * n / file.bytes.max(1));
            if let Some(rate) = state.inbox.speed(&entry.record) {
                progress.push_str(&format!("   ·   {}/s", size(rate)));
            }
            (progress, accent())
        }
        FilePhase::Failed(_) => ("接收失败".into(), warning()),
    };
    let name = entry.record.machine.clone();
    let mut details = col()
        .key(format!("preview-file-{}", file.id))
        .min_w(0.0)
        .grow(1.0)
        .gap(4.0)
        .child(
            text(file.name.clone())
                .font(TextStyle::new(14.0, 500.0))
                .color(foreground())
                .w_full()
                .truncate_fade()
                .help(if entry.phase == FilePhase::Received {
                    format!("点击预览  {}", file.name)
                } else {
                    file.name.clone()
                }),
        )
        .child(
            text(format!("{name}   ·   {}   ·   {label}", size(file.bytes)))
                .font(type_::LABEL)
                .color(ink)
                .w_full()
                .truncate_fade(),
        );
    let mut document = el()
        .key(format!("drag-file-{}", file.id))
        .size(35.0, 39.0)
        .radius(7.0)
        .center()
        .fill(selected_bg())
        .child(symbol(
            &DOCUMENT,
            20.0,
            if entry.unread { accent() } else { muted() },
        ));
    if entry.phase == FilePhase::Received && !state.inbox.removing(file.id) {
        let id = file.id;
        let path = entry.record.path(&state.inbox.root);
        document = document
            .cursor(rune::Cursor::Grab)
            .help("拖出文件副本")
            .drag_out(move |_: &AppState| Some(rune::DragItem::new().file(&path)));
        details = details
            .role("button")
            .label(format!("预览 {}", file.name))
            .cursor(rune::Cursor::Pointer)
            .radius(5.0)
            .hover(foreground().alpha(0.05))
            .on_press(move |s: &mut AppState| s.inbox.preview(id));
    }
    let mut header = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(document)
        .child(details);
    let mut card = col()
        .key(format!("file-{}", file.id))
        .w_full()
        .py(14.0)
        .gap(9.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], border());
    if state.main_width >= 650.0 {
        header = header.child(actions(state, entry));
        card = card.child(header);
    } else {
        card = card.child(header).child(actions(state, entry));
    }
    if let FilePhase::Failed(error) = &entry.phase {
        card = card.child(
            text(error.clone())
                .font(type_::LABEL)
                .color(warning())
                .w_full()
                .wrap_anywhere(),
        );
    }
    if let FilePhase::Receiving(n) | FilePhase::Paused(n) = entry.phase {
        let ratio = (n as f32 / file.bytes.max(1) as f32).clamp(0.0, 1.0);
        card = card.child(
            row()
                .h(3.0)
                .w_full()
                .fill(selected_bg())
                .radius(1.5)
                .child(el().flex_basis(0.0).grow(ratio).h_full().fill(ink))
                .child(el().flex_basis(0.0).grow(1.0 - ratio)),
        );
    }
    card
}

const AGENT_INSTRUCTION: &str = r#"请把我指定的成果文件发到 Retty 桌面收件箱。在服务器执行 retty send --json -- "文件路径"，用实际路径替换占位内容。可同时传多个文件。如果找不到 retty，使用已设置的 "$RETTY_CLI"，或同一账号下的 ~/.retty/remote/daemon。请检查退出码和 JSON，告诉我已入队的文件名、传输 ID 和失败原因。入队不代表桌面已接收，请保留原文件。"#;

fn sync_button(state: &AppState, host: String, key: String) -> El {
    if state.hosts.syncing(&host) {
        text("连接中…").font(type_::LABEL).color(accent())
    } else {
        text_button(key, "连接收取", false, move |s, _| s.sync_inbox(&host))
    }
}

fn servers(state: &AppState) -> El {
    let mut list = col().w_full().py(8.0).gap(10.0).child(
        text("选择要收取文件的服务器，首次连接会自动安装 daemon。连接期间可持续收件。")
            .font(field_font())
            .color(muted())
            .wrap_anywhere(),
    );
    let mut empty = true;
    for machine in state
        .config
        .machines
        .iter()
        .filter(|m| !m.is_local() && m.remote_daemon)
    {
        empty = false;
        let host = machine.id.clone();
        let connected = state.inbox.watching(&host);
        let mut server = row()
            .key(format!("inbox-host-{host}"))
            .w_full()
            .center_y()
            .gap(12.0)
            .py(12.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], border())
            .child(dot(if connected { online() } else { faint() }))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(4.0)
                    .child(
                        text(machine.name.clone())
                            .color(foreground())
                            .font(TextStyle::new(14.0, 500.0))
                            .truncate_fade(),
                    )
                    .child(
                        text(machine.target().display_name())
                            .color(muted())
                            .font(type_::LABEL)
                            .truncate_fade(),
                    ),
            );
        if connected {
            server = server.child(text("已连接").color(online()).font(type_::LABEL));
            if state.inbox_only(&host) {
                server = server.child(text_button(
                    format!("stop-inbox-{host}"),
                    "断开",
                    false,
                    move |s, _| {
                        if s.inbox_only(&host) {
                            s.disconnect_host(&host);
                        }
                    },
                ));
            }
        } else {
            server = server.child(sync_button(
                state,
                host.clone(),
                format!("sync-inbox-{host}"),
            ));
        }
        list = list.child(server);
    }
    if empty {
        list = list.child(
            col()
                .w_full()
                .py(24.0)
                .center()
                .gap(14.0)
                .child(
                    text("还没有启用会话托管的服务器")
                        .font(field_font())
                        .color(foreground()),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(text_button(
                            "inbox-add",
                            "添加服务器",
                            false,
                            |s, _| s.open_machine_form(None),
                        ))
                        .child(text_button(
                            "inbox-import",
                            "导入服务器",
                            false,
                            |s, _| s.open_import(),
                        )),
                ),
        );
    }
    list
}

fn filter(state: &AppState, id: &'static str, label: String, choice: Filter) -> El {
    text_button(id, label, state.inbox.filter == choice, move |s, _| {
        s.inbox.select(choice);
    })
    .px(11.0)
}

fn header(state: &AppState) -> El {
    let mut row = row()
        .center_y()
        .w_full()
        .gap(10.0)
        .child(
            text("收件箱")
                .font(TextStyle::new(21.0, 600.0))
                .color(foreground()),
        )
        .child(el().grow(1.0));
    if !state.inbox.entries.is_empty() && state.inbox.filter != Filter::Servers {
        row = row.child(
            text_input(&state.inbox.query, field_font())
                .key("inbox-find")
                .label("搜索收件箱")
                .single_line()
                .w(215.0)
                .h(30.0)
                .px(10.0)
                .py(5.0)
                .radius(7.0)
                .fill(field_bg())
                .border(1.0, border())
                .hover_border(faint())
                .color(foreground())
                .placeholder("文件名、服务器或传输 ID", faint())
                .help("Enter 预览第一项已收到的文件")
                .on_submit(|s: &mut AppState, _: &mut Tx| {
                    let id = s
                        .inbox
                        .matching()
                        .find(|e| e.phase == FilePhase::Received)
                        .map(|e| e.record.file.id);
                    if let Some(id) = id {
                        s.inbox.preview(id);
                    }
                })
                .on_edit(|s: &mut AppState| {
                    s.inbox.confirm_remove = None;
                    s.inbox.limit = crate::inbox::PAGE_SIZE;
                    &mut s.inbox.query
                })
                .on_escape(|s: &mut AppState, tx: &mut Tx| {
                    if s.inbox.confirm_remove.take().is_some() {
                        tx.focus("inbox-find", false);
                    } else if s.inbox.query.text.is_empty() {
                        s.close_panel();
                    } else {
                        s.inbox.clear_search();
                        tx.focus("inbox-find", false);
                    }
                }),
        );
        if !state.inbox.query.text.is_empty() {
            row = row.child(icon_button(
                "clear-inbox-find".into(),
                "清除搜索",
                "×",
                |s, tx| {
                    s.inbox.clear_search();
                    tx.focus("inbox-find", false);
                },
            ));
        }
    }
    row.child(icon_button(
        "inbox-settings".into(),
        "接收设置",
        "⚙",
        |s, _| s.open_settings(),
    ))
    .child(icon_button(
        "close-panel".into(),
        "返回终端 (Esc)",
        "×",
        |s, _| s.close_panel(),
    ))
}

pub(super) fn view(state: &AppState) -> El {
    let inbox = &state.inbox;
    if let Some(view) = &inbox.preview
        && let Some(entry) = inbox
            .entries
            .iter()
            .find(|e| e.record.file.id == view.id && e.phase == FilePhase::Received)
    {
        return preview::view(state, entry, &view.content);
    }
    let pending = inbox.pending();
    let count = inbox.entries.len();
    let unread = inbox.unread();
    let online = state
        .config
        .machines
        .iter()
        .filter(|m| !m.is_local() && m.remote_daemon && inbox.watching(&m.id))
        .count();
    let mut filters = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(filter(
            state,
            "inbox-all",
            format!("全部  {count}"),
            Filter::All,
        ))
        .child(filter(
            state,
            "inbox-pending",
            format!("待接收  {pending}"),
            Filter::Pending,
        ))
        .child(filter(
            state,
            "inbox-servers",
            if online == 0 {
                "服务器".into()
            } else {
                format!("服务器  {online} 在线")
            },
            Filter::Servers,
        ))
        .child(el().grow(1.0));
    if unread > 0 && inbox.filter == Filter::All && inbox.query.text.is_empty() {
        filters = filters.child(text_button("inbox-read", "全部已读", false, |s, _| {
            s.inbox.mark_all_read();
        }));
    }
    let mut list = col()
        .key(match inbox.filter {
            Filter::All => "inbox-list",
            Filter::Pending => "pending-list",
            Filter::Servers => "server-list",
        })
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default());
    let mut matching = inbox.matching().peekable();
    if inbox.filter == Filter::Servers {
        list = list.child(servers(state));
    } else if matching.peek().is_none() {
        let (label, hint) = if inbox.loading() {
            ("正在读取收件记录…", "")
        } else if !inbox.query.text.trim().is_empty() {
            ("没有匹配的文件", "请检查文件名、服务器名称或传输 ID。")
        } else if inbox.filter == Filter::Pending {
            ("没有待接收的文件", "新文件到达后会在这里显示接收进度。")
        } else {
            (
                "还没有收到文件",
                "让云端 Agent 发送成果文件，或在「服务器」中连接收取。",
            )
        };
        list = list.child(
            col()
                .w_full()
                .gap(10.0)
                .center()
                .py(36.0)
                .child(symbol(&INBOX, 32.0, muted()))
                .child(
                    text(label)
                        .font(TextStyle::new(15.0, 500.0))
                        .color(foreground()),
                )
                .child(text(hint).font(field_font()).color(muted()).wrap_anywhere()),
        );
    } else {
        // A large archive should not build thousands of rows on each
        // progress event. Search still covers the complete collection.
        for entry in matching.by_ref().take(inbox.limit) {
            list = list.child(item(state, entry));
        }
        if matching.next().is_some() {
            list = list.child(col().w_full().py(14.0).center().child(text_button(
                "inbox-more",
                "显示更多",
                false,
                |s, _| s.inbox.limit += crate::inbox::PAGE_SIZE,
            )));
        }
    }
    let help = if state.config.auto_receive {
        "128 MiB 以内自动接收。大文件或收件箱累计超过 1 GiB 时，请手动接收。"
    } else {
        "已关闭自动接收。点击「接收」将文件保存到本机。"
    };
    let content = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .max_w(780.0)
        .px(24.0)
        .py(22.0)
        .gap(14.0)
        .child(header(state))
        .child(
            col()
                .w_full()
                .gap(8.0)
                .px(14.0)
                .py(11.0)
                .fill(sidebar_bg())
                .radius(8.0)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(10.0)
                        .child(symbol(&PROMPT, 16.0, accent()))
                        .child(
                            text("retty send ./report.pdf")
                                .font(field_font().mono())
                                .color(foreground())
                                .truncate_fade()
                                .shrink(),
                        )
                        .child(icon_button(
                            "copy-send".into(),
                            "复制示例命令",
                            "copy",
                            |s, tx| {
                                tx.copy("retty send ./report.pdf".to_owned());
                                s.notice = Some("已复制示例命令，请替换文件名后使用".into());
                            },
                        ))
                        .child(el().grow(1.0))
                        .child(
                            text_button("copy-agent", "复制给 Agent", false, |s, tx| {
                                tx.copy(AGENT_INSTRUCTION.to_owned());
                                s.notice = Some("已复制发送说明，可以粘贴给云端 Agent".into());
                            })
                            .h(28.0)
                            .px(10.0),
                        ),
                )
                .child(
                    text(help)
                        .font(type_::LABEL)
                        .color(muted())
                        .w_full()
                        .wrap_anywhere(),
                ),
        )
        .child(filters)
        .child(list);
    present(
        state,
        col()
            .key("inbox-panel")
            .grow(1.0)
            .w_full()
            .min_h(0.0)
            .center()
            .child(content),
        0.0,
        8.0,
    )
}
