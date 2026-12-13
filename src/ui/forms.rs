use super::*;
use crate::manage::{MachineForm, PageForm, SettingsForm};

fn hint(value: impl Into<String>) -> El {
    text(value.into())
        .font(field_font())
        .color(muted())
        .w_full()
        .wrap_anywhere()
}

fn field(label: &str, index: usize, edit: &TextEdit, multiline: bool, placeholder: &str) -> El {
    let mut input = text_input(edit, field_font())
        .key(format!("form-field-{index}"))
        .label(label.to_owned())
        .w_full()
        .px(11.0)
        .py(8.0)
        .radius(7.0)
        .fill(field_bg())
        .border(1.0, border())
        .hover_border(faint())
        .color(foreground())
        .placeholder(placeholder.to_owned(), faint())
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
                .color(foreground()),
        )
        .child(input)
}

fn switch(
    key: &'static str,
    label: &'static str,
    description: &str,
    on: bool,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("switch")
        .label(format!("{label} · {}", if on { "开" } else { "关" }))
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
                        .color(foreground()),
                )
                .child(hint(description)),
        )
        .child(
            el().size(36.0, 21.0)
                .radius(11.0)
                .fill(if on { accent() } else { c(0x414946) })
                .child(
                    el().key(format!("{key}-knob"))
                        .size(15.0, 15.0)
                        .radius(8.0)
                        .mt(3.0)
                        .ml(if on { 18.0 } else { 3.0 })
                        .fill(if on { bg() } else { foreground() }),
                ),
        )
}

fn divider() -> El {
    el().w_full().h(1.0).fill(border())
}

fn settings(form: &SettingsForm) -> El {
    let shortcut = if cfg!(target_os = "macos") {
        "⌘T 新建终端    ⌘D 右侧打开    ⌘F 查找    ⌘B 侧栏    ⇧⌘I 收件箱"
    } else {
        "按住 Ctrl + Shift，再按 T 新建终端、D 右侧打开、F 查找、B 切换侧栏或 I 打开收件箱。"
    };
    col()
        .w_full()
        .gap(16.0)
        .child(section_title("终端与连接"))
        .child(
            row()
                .gap(16.0)
                .child(field("终端字号（8–32）", 0, &form.fields[0], false, "13"))
                .child(field(
                    "转发闲置时间（分钟）",
                    1,
                    &form.fields[1],
                    false,
                    "15",
                )),
        )
        .child(switch(
            "setting-persist",
            "保留本机会话",
            "退出窗口后保持 Shell 运行。下次启动时生效。",
            form.persist,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.persist = !f.persist
                }
            },
        ))
        .child(switch(
            "setting-clipboard",
            "允许终端写入剪贴板",
            "允许本机及远程程序通过 OSC 52 复制文本。",
            form.allow_clipboard,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.allow_clipboard = !f.allow_clipboard
                }
            },
        ))
        .child(switch(
            "setting-paste",
            "粘贴多行前确认",
            "当程序未启用括号粘贴模式时，换行可能直接执行命令。",
            form.confirm_paste,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.confirm_paste = !f.confirm_paste;
                }
            },
        ))
        .child(switch(
            "setting-receive",
            "自动接收文件",
            "每个文件最多 128 MiB，收件箱累计超过 1 GiB 后需手动接收。关闭后仍可查看待收文件。",
            form.auto_receive,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.auto_receive = !f.auto_receive;
                }
            },
        ))
        .child(switch(
            "setting-motion",
            "减少动态效果",
            "关闭侧栏、标签与开关的弹簧过渡。",
            form.reduce_motion,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.reduce_motion = !f.reduce_motion
                }
            },
        ))
        .child(divider())
        .child(section_title("快捷键"))
        .child(hint(shortcut))
        .child(hint(
            "设备设置管理 Shell 和远程托管。工作页设置管理目录、环境变量和初始化命令。",
        ))
        .child(
            row()
                .gap(10.0)
                .child(text_button(
                    "open-config",
                    "打开配置目录",
                    false,
                    |_: &mut AppState, tx: &mut Tx| {
                        let _ = tx.open_path(crate::config::config_dir());
                    },
                ))
                .child(text_button(
                    "settings-import",
                    "导入服务器",
                    false,
                    |s: &mut AppState, _: &mut Tx| s.open_import(),
                )),
        )
}

fn machine(form: &MachineForm, local: bool) -> El {
    let f = |i: usize, placeholder: &str| {
        field(MACHINE_FIELDS[i], i, &form.fields[i], false, placeholder)
    };
    let mut body = col().w_full().gap(15.0);
    if local {
        body = body
            .child(f(0, "本机"))
            .child(f(6, "跟随系统 $SHELL"))
            .child(f(5, "~"))
            .child(hint(
                "默认目录适用于新工作页。修改 Shell 后，新建终端即会使用。",
            ));
    } else {
        let daemon = switch(
            "form-daemon",
            "在服务器上保留会话",
            "首次连接时自动上传并启动 daemon。需要已验证的主机与免交互登录。关闭后使用普通 SSH。",
            form.remote_daemon,
            |s, _| {
                if let Panel::Machine(f) = &mut s.panel {
                    f.remote_daemon = !f.remote_daemon;
                }
            },
        );
        let share = switch(
            "form-share",
            "共享本机网络",
            "新终端中支持代理的应用可通过反向 SOCKS 使用本机网络。",
            form.share_network,
            |s, _| s.toggle_form_share(),
        );
        body = body
            .child(
                row()
                    .gap(14.0)
                    .child(f(1, "dev.example.com"))
                    .child(f(0, "留空使用主机名")),
            )
            .child(
                row()
                    .gap(14.0)
                    .child(f(2, "遵循 SSH 配置"))
                    .child(f(3, "遵循 SSH 配置")),
            )
            .child(f(4, "可选，例如 ~/.ssh/id_ed25519"))
            .child(f(5, "~"))
            .child(divider())
            .child(daemon)
            .child(share);
    }
    body
}

fn page(form: &PageForm) -> El {
    let mut body = col().w_full().gap(16.0).child(hint(
        "设置仅用于新建或重建的终端。重新挂接存活的会话不会重复运行命令。",
    ));
    for (i, placeholder) in [
        "工作页名称",
        "~",
        "KEY=value",
        "例如 source .venv/bin/activate",
    ]
    .iter()
    .enumerate()
    {
        body = body.child(field(
            PAGE_FIELDS[i],
            i,
            &form.fields[i],
            i >= 2,
            placeholder,
        ));
    }
    body
}

fn import(form: &crate::import::ImportForm) -> El {
    let all = form.rows.iter().all(|r| r.selected);
    let mut list = col().gap(3.0).w_full();
    let mut matches = form.matching().peekable();
    if !form.rows.is_empty() && matches.peek().is_none() {
        list = list.child(hint("没有匹配的服务器"));
    }
    for (index, candidate) in matches.by_ref().take(form.limit) {
        let picked = candidate.selected;
        let mut check = el()
            .size(17.0, 17.0)
            .center()
            .radius(5.0)
            .border(1.0, if picked { accent() } else { faint() });
        if picked {
            check = check.fill(accent()).child(symbol(&CHECK, 14.0, bg()));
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
                .hover(selected_bg())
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
                        .color(foreground())
                        .truncate_fade(),
                ),
        );
    }
    let parse = text_button(
        "import-parse",
        "预览地址",
        false,
        |s: &mut AppState, _: &mut Tx| {
            if let Panel::Import(f) = &mut s.panel {
                f.parse(&s.config);
            }
        },
    );
    let reload = text_button(
        "import-ssh",
        "重新读取 SSH 配置",
        false,
        |s: &mut AppState, _: &mut Tx| {
            if let Panel::Import(f) = &mut s.panel {
                f.load(crate::config::home_dir().join(".ssh"), s.wake.clone());
            }
        },
    );
    let daemon = switch(
        "import-daemon",
        "在服务器上保留会话",
        "连接时自动上传并启动 daemon。关闭后使用普通 SSH。",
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
        .child(hint(
            "从 ~/.ssh/config 读取具体的 Host 别名，保留密钥和跳板机配置。导入后点击工作页才会连接。",
        ))
        .child(field(
            "也可以粘贴 SSH 地址，每行一台",
            0,
            &form.input,
            true,
            "dev@host:2222\nssh -p 22 user@server",
        ))
        .child(row().gap(8.0).child(parse).child(reload))
        .child(daemon)
        .child(divider())
        .child(hint(form.summary.clone()));
    if !form.rows.is_empty() {
        let narrowed = !form.filter.text.trim().is_empty();
        let mut tools = row().center_y().gap(8.0).w_full().child(text_button(
            "import-all",
            if narrowed {
                "只选匹配"
            } else if all {
                "取消全选"
            } else {
                "全选"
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
                    .label("筛选服务器")
                    .single_line()
                    .grow(1.0)
                    .min_w(0.0)
                    .h(32.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(7.0)
                    .fill(field_bg())
                    .border(1.0, border())
                    .hover_border(faint())
                    .color(foreground())
                    .placeholder("筛选服务器名称或地址", faint())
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
                "import-clear".into(),
                "清除筛选",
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
            body = body.child(row().child(text_button(
                "import-more",
                "显示更多",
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

pub(super) fn panel(state: &AppState) -> Option<El> {
    let (title, content, save, error, delete) = match &state.panel {
        Panel::None => return None,
        #[cfg(unix)]
        Panel::Inbox => return Some(super::inbox::view(state)),
        #[cfg(not(unix))]
        Panel::Inbox => return None,
        Panel::Machine(form) => {
            let local = form
                .id
                .as_deref()
                .and_then(|id| state.config.machine(id))
                .is_some_and(crate::config::Machine::is_local);
            let title = if local {
                "本机设置"
            } else if form.id.is_none() {
                "添加服务器"
            } else {
                "服务器设置"
            };
            (
                title,
                machine(form, local),
                if form.id.is_none() {
                    "保存并连接"
                } else {
                    "保存"
                }
                .to_owned(),
                form.error.as_ref(),
                !local && form.id.is_some(),
            )
        }
        Panel::Page(form) => (
            "工作页设置",
            page(form),
            "保存".into(),
            form.error.as_ref(),
            state.config.pages.len() > 1,
        ),
        Panel::Settings(form) => (
            "设置",
            settings(form),
            "保存".into(),
            form.error.as_ref(),
            false,
        ),
        Panel::Import(form) => (
            "导入服务器",
            import(form),
            if form.previewed != form.input.text {
                "预览地址".into()
            } else if form.pending.is_some() {
                "读取中…".into()
            } else {
                format!(
                    "导入所选 ({})",
                    form.rows.iter().filter(|c| c.selected).count()
                )
            },
            None,
            false,
        ),
    };
    let mut actions = row().w_full().gap(9.0).center_y();
    if delete {
        actions = actions.child(text_button(
            "form-delete",
            if state.confirm_delete {
                "确认删除"
            } else {
                "删除"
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
            "form-cancel",
            "取消",
            false,
            |s: &mut AppState, _: &mut Tx| s.dismiss_panel(),
        ))
        .child(text_button(
            "form-save",
            save,
            true,
            |s: &mut AppState, _: &mut Tx| s.submit_form(),
        ));
    let mut wrap = col()
        .key("panel")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .max_w(630.0)
        .gap(18.0)
        .px(24.0)
        .py(22.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(title)
                        .font(TextStyle::new(21.0, 600.0))
                        .color(foreground()),
                )
                .child(el().grow(1.0))
                .child(icon_button(
                    "close-panel".into(),
                    "返回终端 (Esc)",
                    "×",
                    |s, _| s.dismiss_panel(),
                )),
        )
        .child(
            col()
                .key(format!("form-scroll-{title}"))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .scroll(rune::ScrollSpec::default())
                .child(content),
        );
    if state.confirm_delete {
        wrap = wrap.child(
            hint("删除将移除工作页并结束其中已连接的会话。离线会话无法远程结束。").color(warning()),
        );
    } else if let Some(error) = error {
        wrap = wrap.child(hint(error.clone()).color(warning()));
    }
    Some(present(
        state,
        col()
            .key(format!("section-{title}"))
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .center()
            .on_escape(|s: &mut AppState, _: &mut Tx| s.dismiss_panel())
            .child(wrap.child(divider()).child(actions)),
        0.0,
        8.0,
    ))
}
