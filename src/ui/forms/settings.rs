use super::*;
use crate::appearance::{Accent, Fonts, NERD_FONT, SYSTEM_MONO, SYSTEM_UI, Theme, UI_FONT};
use crate::i18n::Language;
use crate::manage::SettingsTab;
use crate::scratchpad::{AgentCheckStatus, RegisteredAgent};
use rune_kit_core::{Combobox, ComboboxOption, Kit, TextArea};

pub(super) fn view(ui: &Ui, state: &AppState, form: &SettingsForm, overlays: &mut Vec<El>) -> El {
    match form.tab {
        SettingsTab::Appearance => appearance(ui, state, form, overlays),
        SettingsTab::General => general(ui, state, form),
        SettingsTab::Agent => agent(ui, state, form),
        SettingsTab::Servers => servers(ui, state),
        SettingsTab::Shortcuts => shortcuts(ui, form),
        SettingsTab::Help => super::help::view(ui, state),
    }
}

fn agent(ui: &Ui, state: &AppState, form: &SettingsForm) -> El {
    let mut body = col().w_full().pb(12.).gap(10.).child(switch(
        ui,
        "setting-agent-integration",
        tr!(ui, "settings.agentIntegration"),
        tr!(ui, "settings.agentIntegrationHelp"),
        form.agent_integration,
        |s, _| {
            if let Panel::Settings(f) = &mut s.panel {
                f.agent_integration = !f.agent_integration;
            }
        },
    ));
    if !form.agent_integration {
        return body.child(
            row()
                .key("settings-pure-terminal-card")
                .w_full()
                .px(12.)
                .py(11.)
                .gap(9.)
                .center_y()
                .radius(10.)
                .fill(ui.field_bg)
                .border(1., ui.border)
                .child(symbol(&PROMPT, 15., ui.muted).shrink_by(0.))
                .child(
                    text(tr!(ui, "settings.pureTerminalNote"))
                        .font(label_font(11.5, 450.))
                        .color(ui.muted)
                        .min_w(0.)
                        .grow(1.)
                        .wrap_anywhere(),
                ),
        );
    }
    body = body
        .child(switch(
            ui,
            "setting-auto-open-scratchpad",
            tr!(ui, "settings.autoOpenScratchpad"),
            tr!(ui, "settings.autoOpenScratchpadHelp"),
            form.auto_open_scratchpad,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.auto_open_scratchpad = !f.auto_open_scratchpad;
                }
            },
        ))
        .child(agent_skill_card(ui))
        .child(reply_prefs_card(ui, form))
        .child(registered_agents_card(ui, state));
    body
}

fn general(ui: &Ui, state: &AppState, form: &SettingsForm) -> El {
    col()
        .w_full()
        .pb(12.)
        .gap(9.)
        .child(field(
            ui,
            tr!(ui, "settings.idle"),
            1,
            &form.fields[1],
            false,
            "15",
        ))
        .children(cfg!(unix).then_some(switch(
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
        )))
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
            "setting-copy-on-select",
            tr!(ui, "settings.copyOnSelect"),
            tr!(ui, "settings.copyOnSelectHelp"),
            form.copy_on_select,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.copy_on_select = !f.copy_on_select;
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
        .children(cfg!(unix).then_some(switch(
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
        )))
        .child(motion(ui, form))
        .child(switch(
            ui,
            "setting-tray",
            tr!(ui, "settings.showTray"),
            tr!(ui, "settings.showTrayHelp"),
            form.show_tray,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.show_tray = !f.show_tray;
                }
            },
        ))
        .child(switch(
            ui,
            "setting-updates",
            tr!(ui, "settings.autoUpdates"),
            tr!(ui, "settings.autoUpdatesHelp"),
            form.auto_check_updates,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.auto_check_updates = !f.auto_check_updates;
                }
            },
        ))
        .child(update_card(ui, state))
        .child(switch(
            ui,
            "setting-notify-hud",
            tr!(ui, "settings.notifyHud"),
            tr!(ui, "settings.notifyHudHelp"),
            form.notify_hud,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.notify_hud = !f.notify_hud;
                }
            },
        ))
        .child(switch(
            ui,
            "setting-notify-sound",
            tr!(ui, "settings.notifySound"),
            tr!(ui, "settings.notifySoundHelp"),
            form.notify_sound,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.notify_sound = !f.notify_sound;
                }
            },
        ))
        .child(notify_options_card(ui, form))
        .child(switch(
            ui,
            "setting-show-network-badge",
            tr!(ui, "netState.badgeToggle"),
            tr!(ui, "netState.badgeToggleHelp"),
            form.show_network_badge,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.show_network_badge = !f.show_network_badge;
                }
            },
        ))
        .children(cfg!(unix).then_some(switch(
            ui,
            "setting-auto-rebuild-remote",
            tr!(ui, "settings.autoRebuildRemote"),
            tr!(ui, "settings.autoRebuildRemoteHelp"),
            form.auto_rebuild_missing_remote,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.auto_rebuild_missing_remote = !f.auto_rebuild_missing_remote;
                }
            },
        )))
        .child(switch(
            ui,
            "setting-auto-resume-sessions",
            tr!(ui, "settings.autoResumeSessions"),
            tr!(ui, "settings.autoResumeSessionsHelp"),
            form.auto_resume_sessions,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.auto_resume_sessions = !f.auto_resume_sessions;
                }
            },
        ))
        .child(proxy_env_vars_card(ui, state))
}

fn notify_options_card(ui: &Ui, form: &SettingsForm) -> El {
    use crate::core::notify::NotifyScope;
    let pill =
        |key: String, label: String, active: bool, action: Box<dyn Fn(&mut SettingsForm)>| {
            button(ui, row())
                .key(key)
                .role("radio")
                .checked(active)
                .label(label.clone())
                .h(26.)
                .px(9.)
                .center_y()
                .radius(6.)
                .fill(if active {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .border(1., if active { ui.accent } else { ui.border })
                .on_press(move |s: &mut AppState| {
                    if let Panel::Settings(f) = &mut s.panel {
                        action(f);
                    }
                })
                .child(
                    text(label)
                        .font(label_font(11.5, if active { 600. } else { 500. }))
                        .color(if active { ui.accent } else { ui.body })
                        .nowrap(),
                )
        };
    let mut delays = row().gap(5.).center_y().flex_wrap();
    for secs in [0u64, 3, 5, 10] {
        let label = if secs == 0 {
            tr!(ui, "settings.notifyDelayOff").to_owned()
        } else {
            tr!(ui, "settings.notifyDelaySecs", secs = secs)
        };
        delays = delays.child(pill(
            format!("setting-notify-delay-{secs}"),
            label,
            form.notify_delay_secs == secs,
            Box::new(move |f| f.notify_delay_secs = secs),
        ));
    }
    col()
        .key("settings-notify-options")
        .w_full()
        .px(12.)
        .py(10.)
        .gap(9.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    text(tr!(ui, "settings.notifyScope"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                )
                .child(
                    row()
                        .w_full()
                        .gap(6.)
                        .center_y()
                        .flex_wrap()
                        .child(pill(
                            "setting-notify-scope-all".into(),
                            tr!(ui, "settings.notifyScopeAll").into(),
                            form.notify_scope == NotifyScope::All,
                            Box::new(|f| f.notify_scope = NotifyScope::All),
                        ))
                        .child(pill(
                            "setting-notify-scope-important".into(),
                            tr!(ui, "settings.notifyScopeImportant").into(),
                            form.notify_scope == NotifyScope::ImportantOnly,
                            Box::new(|f| f.notify_scope = NotifyScope::ImportantOnly),
                        )),
                )
                .child(
                    text(tr!(ui, "settings.notifyScopeHelp"))
                        .font(label_font(11.2, 450.))
                        .color(ui.muted)
                        .w_full()
                        .wrap_anywhere(),
                ),
        )
        .child(divider(ui))
        .child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    text(tr!(ui, "settings.notifyDelay"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                )
                .child(delays)
                .child(
                    text(tr!(ui, "settings.notifyDelayHelp"))
                        .font(label_font(11.2, 450.))
                        .color(ui.muted)
                        .w_full()
                        .wrap_anywhere(),
                ),
        )
}

fn proxy_env_vars_card(ui: &Ui, state: &AppState) -> El {
    let expanded = state.net_ui.env_vars_expanded;
    let mut env_card = col()
        .key("settings-net-env-vars")
        .w_full()
        .px(12.)
        .py(9.)
        .gap(6.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            button(ui, row())
                .key("settings-net-env-vars-toggle")
                .role("button")
                .label(tr!(ui, "netState.envVarsToggle"))
                .w_full()
                .center_y()
                .gap(6.)
                .on_press(|s: &mut AppState| s.toggle_env_vars_help())
                .child(
                    text(tr!(ui, "netState.envVarsToggle"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground)
                        .grow(1.),
                )
                .child(symbol(if expanded { &UP } else { &DOWN }, 12., ui.muted)),
        );
    if expanded {
        let vars_text = crate::network_state::STANDARD_PROXY_ENV_VARS
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n");
        env_card = env_card
            .child(
                text(tr!(ui, "netState.envVarsDesc"))
                    .font(label_font(11.5, 450.))
                    .color(ui.muted)
                    .w_full()
                    .wrap_anywhere(),
            )
            .child(
                text(vars_text)
                    .font(label_font(11., 450.).mono())
                    .color(ui.body)
                    .w_full()
                    .wrap_anywhere(),
            );
    }
    env_card
}

fn agent_skill_card(ui: &Ui) -> El {
    let prompt_copy = crate::scratchpad::agent_onboarding_prompt(ui.messages);
    #[cfg(unix)]
    let copy_skill_button = {
        let skill_copy = retty_daemon::skill::SKILL_MD.to_owned();
        Some(
            text_button(
                ui,
                "settings-copy-skill",
                tr!(ui, "scratchpad.copySkill"),
                false,
                move |s, tx| {
                    tx.copy(skill_copy.clone());
                    s.acknowledge(tr!("scratchpad.skillCopied"));
                },
            )
            .h(30.)
            .px(10.),
        )
    };
    #[cfg(not(unix))]
    let copy_skill_button: Option<El> = None;

    col()
        .key("settings-agent-skill-card")
        .w_full()
        .px(12.)
        .py(11.)
        .gap(8.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            row()
                .w_full()
                .gap(6.)
                .center_y()
                .child(symbol(&PROMPT, 14., ui.accent))
                .child(
                    text(tr!(ui, "scratchpad.setupTitle"))
                        .font(label_font(12.5, 600.))
                        .color(ui.foreground),
                ),
        )
        .child(
            text(tr!(ui, "scratchpad.setupBody"))
                .font(label_font(11.5, 450.))
                .color(ui.muted),
        )
        .child(
            row()
                .w_full()
                .gap(6.)
                .center_y()
                .flex_wrap()
                .child(
                    text_button(
                        ui,
                        "settings-setup-inject",
                        tr!(ui, "scratchpad.setupInject"),
                        true,
                        |s, _| s.inject_agent_setup_prompt(),
                    )
                    .h(30.)
                    .px(12.),
                )
                .child(
                    text_button(
                        ui,
                        "settings-setup-copy",
                        tr!(ui, "scratchpad.setupCopy"),
                        false,
                        move |s, tx| {
                            tx.copy(prompt_copy.clone());
                            s.acknowledge(tr!("scratchpad.setupCopied"));
                        },
                    )
                    .h(30.)
                    .px(10.),
                )
                .children(copy_skill_button),
        )
}

fn reply_prefs_card(ui: &Ui, form: &SettingsForm) -> El {
    let k = kit(ui);
    let area = TextArea::new(&form.reply_prefs)
        .plain()
        .width(None)
        .rows(5)
        .max_height(152.)
        .scroll_bar(true)
        .return_inserts_newline(true)
        .label(tr!(ui, "scratchpad.replyPrefsTitle"))
        .placeholder(tr!(ui, "scratchpad.replyPrefsPlaceholder"))
        .on_edit(|s: &mut AppState| s.form_field(2))
        .build(&k)
        .key("settings-reply-prefs");

    col()
        .key("settings-reply-prefs-card")
        .w_full()
        .px(12.)
        .py(11.)
        .gap(8.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    text(tr!(ui, "scratchpad.replyPrefsTitle"))
                        .font(label_font(12.5, 600.))
                        .color(ui.foreground),
                )
                .child(el().grow(1.))
                .child(
                    text_button(
                        ui,
                        "settings-reply-prefs-reset",
                        tr!(ui, "scratchpad.replyPrefsReset"),
                        false,
                        |s, _| {
                            if let Panel::Settings(f) = &mut s.panel {
                                let preset = crate::config::default_reply_prefs(
                                    f.appearance.language.messages(),
                                );
                                f.reply_prefs = rune::TextEdit::new(preset);
                            }
                            s.acknowledge(tr!("scratchpad.replyPrefsResetDone"));
                        },
                    )
                    .h(24.)
                    .px(8.),
                ),
        )
        .child(
            text(tr!(ui, "scratchpad.replyPrefsHelp"))
                .font(label_font(11.5, 450.))
                .color(ui.muted),
        )
        .child(
            col()
                .w_full()
                .px(6.)
                .py(6.)
                .radius(8.)
                .clip_rounded(8.)
                .fill(ui.bg)
                .border(1., ui.border)
                .child(area),
        )
}

fn agent_hook_label(ui: &Ui, mode: &str) -> &'static str {
    match mode {
        "turn-end-hook" => tr!(ui, "scratchpad.agentsHookAuto"),
        "manual-note" => tr!(ui, "scratchpad.agentsHookManual"),
        _ => tr!(ui, "scratchpad.agentsHookNone"),
    }
}

fn agent_prefs_label(ui: &Ui, mode: &str) -> Option<&'static str> {
    match mode {
        "hook-inject" => Some(tr!(ui, "scratchpad.agentsPrefsHook")),
        "skill-read" => Some(tr!(ui, "scratchpad.agentsPrefsSkill")),
        _ => None,
    }
}

fn agent_notify_label(ui: &Ui, caps: &[String]) -> Option<&'static str> {
    let has = |token: &str| caps.iter().any(|c| c == token);
    if has("notify-hook") {
        Some(tr!(ui, "scratchpad.agentsNotifyHook"))
    } else if has("notify-osc94") {
        Some(tr!(ui, "scratchpad.agentsNotifyOsc94"))
    } else if has("notify-osc") {
        Some(tr!(ui, "scratchpad.agentsNotifyOsc"))
    } else if has("notify-bell") {
        Some(tr!(ui, "scratchpad.agentsNotifyBell"))
    } else {
        None
    }
}

fn agent_health_color(ui: &Ui, agent: &RegisteredAgent) -> rune::Color {
    if agent.checks.is_empty() {
        ui.faint
    } else if agent.fail_count() > 0 {
        ui.danger
    } else if agent.warn_count() > 0 {
        ui.warning
    } else {
        ui.online
    }
}

fn registered_agents_card(ui: &Ui, state: &AppState) -> El {
    let mut card = col()
        .key("settings-registered-agents")
        .w_full()
        .px(12.)
        .py(11.)
        .gap(8.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            row()
                .w_full()
                .gap(6.)
                .center_y()
                .child(
                    text(tr!(ui, "scratchpad.agentsTitle"))
                        .font(label_font(12.5, 600.))
                        .color(ui.foreground),
                )
                .children((!state.scratchpad.agents.is_empty()).then(|| {
                    text(state.scratchpad.agents.len().to_string())
                        .font(label_font(11., 600.))
                        .color(ui.muted)
                        .px(6.)
                        .py(1.)
                        .radius(999.)
                        .fill(ui.raised)
                })),
        );

    if state.scratchpad.agents.is_empty() {
        return card.child(
            text(tr!(ui, "scratchpad.agentsEmpty"))
                .font(label_font(11.5, 450.))
                .color(ui.muted),
        );
    }

    for agent in &state.scratchpad.agents {
        let dot_color = agent_health_color(ui, agent);
        let pass = agent.pass_count();
        let fail = agent.fail_count();
        let check_summary = if fail > 0 {
            tr!(
                ui,
                "scratchpad.agentsChecksFailed",
                pass = pass,
                fail = fail
            )
        } else {
            tr!(ui, "scratchpad.agentsChecksPassed", pass = pass)
        };
        let mut subtitle_parts = vec![agent_hook_label(ui, &agent.hook_mode).to_owned()];
        if let Some(prefs_tag) = agent_prefs_label(ui, &agent.prefs_mode) {
            subtitle_parts.push(prefs_tag.to_owned());
        }
        if let Some(notify_tag) = agent_notify_label(ui, &agent.capabilities) {
            subtitle_parts.push(notify_tag.to_owned());
        }
        subtitle_parts.push(if agent.checks.is_empty() {
            tr!(ui, "scratchpad.agentsUnchecked").to_owned()
        } else {
            check_summary
        });
        let host_for_del = agent.host.clone();
        let id_for_del = agent.id.clone();
        let session = agent.session_id.clone();
        let binding = agent.binding_id.clone();
        subtitle_parts.push(if agent.conversation_key.is_some() {
            tr!(ui, "scratchpad.conversationBound").to_owned()
        } else {
            tr!(ui, "scratchpad.terminalOnly").to_owned()
        });
        let suffix = session
            .as_ref()
            .map_or_else(String::new, |sid| format!("-{sid}"));
        if let Some(sid) = &session {
            subtitle_parts.push(sid.chars().take(8).collect());
        }
        let del_key = format!("settings-agent-delete-{}-{}{suffix}", agent.host, agent.id);
        let row_key = format!("settings-agent-row-{}-{}{suffix}", agent.host, agent.id);

        let mut entry = col()
            .key(row_key)
            .w_full()
            .px(10.)
            .py(8.)
            .gap(4.)
            .radius(8.)
            .fill(ui.bg)
            .border(1., ui.hairline)
            .child(
                row()
                    .w_full()
                    .gap(7.)
                    .center_y()
                    .child(el().size(7., 7.).radius(4.).fill(dot_color))
                    .child(
                        text(agent.name.clone())
                            .font(label_font(12.5, 600.))
                            .color(ui.foreground),
                    )
                    .children(
                        (agent.host != "local" && !agent.machine.is_empty()).then(|| {
                            text(agent.machine.clone())
                                .font(label_font(10.5, 550.))
                                .color(ui.muted)
                                .px(6.)
                                .py(1.5)
                                .radius(5.)
                                .fill(ui.raised)
                        }),
                    )
                    .child(el().grow(1.))
                    .child(
                        button(ui, row())
                            .key(del_key)
                            .role("button")
                            .label(tr!(ui, "scratchpad.agentsRemove"))
                            .size(22., 22.)
                            .center()
                            .radius(5.)
                            .hover_fill(ui.raised)
                            .on_press(move |s: &mut AppState| {
                                s.scratchpad.delete_agent(
                                    &host_for_del,
                                    &id_for_del,
                                    session.clone(),
                                    binding.clone(),
                                );
                            })
                            .child(symbol(&CLOSE, 10., ui.muted)),
                    ),
            )
            .child(
                text(subtitle_parts.join(" · "))
                    .font(label_font(11.2, 450.))
                    .color(ui.muted),
            );

        if let Some(issue) = agent.first_issue() {
            let issue_color = if issue.status == AgentCheckStatus::Fail {
                ui.danger
            } else {
                ui.warning
            };
            entry = entry.child(
                text(format!("{}: {}", issue.name, issue.detail))
                    .font(label_font(11., 500.))
                    .color(issue_color),
            );
        }
        card = card.child(entry);
    }
    card
}

fn update_card(ui: &Ui, state: &AppState) -> El {
    use crate::update::Status;

    let current = tr!(ui, "update.current", version = env!("CARGO_PKG_VERSION"));
    let (detail, detail_color) = match &state.updater.status {
        Status::Idle => (current, ui.muted),
        Status::Checking { .. } => (tr!(ui, "update.checking").into(), ui.muted),
        Status::UpToDate => (
            format!("{current} · {}", tr!(ui, "update.upToDate")),
            ui.muted,
        ),
        Status::Available(update) => (
            tr!(ui, "update.available", version = update.version),
            ui.accent,
        ),
        Status::Installing(_) => (tr!(ui, "update.installing").into(), ui.accent),
        Status::Restarting(version) => (tr!(ui, "update.restarting", version = version), ui.accent),
        Status::Downloaded {
            path, command_hint, ..
        } => {
            let text = command_hint
                .clone()
                .unwrap_or_else(|| tr!(ui, "update.downloaded", path = path.display().to_string()));
            (text, ui.accent)
        }
        Status::Error { message, .. } => (tr!(ui, "update.failed", error = message), ui.warning),
    };

    let mut actions = row().gap(8.).center_y();
    match &state.updater.status {
        Status::Available(update) => {
            if update.asset.is_some() {
                let label = if update.install_mode.can_self_replace() {
                    tr!(ui, "update.install")
                } else {
                    tr!(ui, "update.download")
                };
                actions = actions.child(
                    text_button(ui, "update-install", label, true, |s, _| {
                        s.install_available_update();
                    })
                    .h(30.)
                    .px(12.),
                );
            }
            let url = update.html_url.clone();
            actions = actions.child(
                text_button(
                    ui,
                    "update-release-page",
                    tr!(ui, "update.openRelease"),
                    false,
                    move |s, tx| {
                        if let Err(error) = tx.open_url(&url) {
                            s.warn(tr!("links.open", error = error));
                        }
                    },
                )
                .h(30.)
                .px(10.),
            );
        }
        Status::Downloaded {
            path, command_hint, ..
        } => {
            if let Some(command) = command_hint.clone() {
                actions = actions.child(
                    text_button(
                        ui,
                        "update-copy-command",
                        tr!(ui, "update.copyCommand"),
                        true,
                        move |s, tx| {
                            tx.copy(command.clone());
                            s.acknowledge(tr!("update.copied"));
                        },
                    )
                    .h(30.)
                    .px(12.),
                );
                let folder = path.parent().unwrap_or(path).to_path_buf();
                actions = actions.child(
                    text_button(
                        ui,
                        "update-open-folder",
                        tr!(ui, "update.openFolder"),
                        false,
                        move |s, tx| {
                            if let Err(error) = tx.open_path(&folder) {
                                s.warn(tr!("file.openError", error = format_args!("{error:?}")));
                            }
                        },
                    )
                    .h(30.)
                    .px(10.),
                );
            } else {
                let file = path.clone();
                actions = actions.child(
                    text_button(
                        ui,
                        "update-open-file",
                        tr!(ui, "update.openFile"),
                        true,
                        move |s, tx| {
                            if let Err(error) = tx.open_path(&file) {
                                s.warn(tr!("file.openError", error = format_args!("{error:?}")));
                            }
                        },
                    )
                    .h(30.)
                    .px(12.),
                );
            }
        }
        Status::Checking { .. } | Status::Installing(_) | Status::Restarting(_) => {}
        Status::Idle | Status::UpToDate | Status::Error { .. } => {
            actions = actions.child(
                text_button(
                    ui,
                    "update-check",
                    tr!(ui, "update.check"),
                    false,
                    |s, _| s.check_for_updates(),
                )
                .h(30.)
                .px(12.),
            );
        }
    }

    #[cfg(unix)]
    let daemon_line = {
        let bundled = if crate::deploy::has_embedded_linux_payloads() {
            tr!(ui, "daemon.remoteBundled")
        } else {
            tr!(ui, "daemon.remoteNotBundled")
        };
        Some(format!(
            "Daemon {} · {bundled}",
            retty_daemon::short_build_id(retty_daemon::build_id())
        ))
    };
    #[cfg(not(unix))]
    let daemon_line: Option<String> = None;

    row()
        .key("update-card")
        .w_full()
        .px(12.)
        .py(11.)
        .gap(12.)
        .center_y()
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(3.)
                .child(
                    text(tr!(ui, "update.title"))
                        .font(label_font(12.5, 600.))
                        .color(ui.foreground),
                )
                .child(
                    text(detail)
                        .font(label_font(11.5, 500.))
                        .color(detail_color)
                        .wrap_anywhere(),
                )
                .children(daemon_line.map(|line| {
                    text(line)
                        .key("update-daemon-version")
                        .font(label_font(10.5, 500.).mono())
                        .color(ui.faint)
                        .wrap_anywhere()
                })),
        )
        .child(actions)
}

pub(super) fn open_config(ui: &Ui) -> El {
    let label = tr!(ui, "settings.openConfig");
    button(ui, row())
        .key("open-config")
        .label(label)
        .role("button")
        .center_y()
        .gap(7.)
        .px(6.)
        .h(32.)
        .radius(7.)
        .on_press(|s: &mut AppState, tx: &mut Tx| {
            if let Err(error) = tx.open_path(crate::config::config_dir()) {
                s.warn(tr!("file.openError", error = format_args!("{error:?}")));
            }
        })
        .child(symbol(&FOLDER_OPEN, 15., ui.muted))
        .child(text(label).font(label_font(12., 600.)).color(ui.muted))
}

fn servers(ui: &Ui, state: &AppState) -> El {
    let mut content = col().w_full().gap(13.).child(
        row()
            .gap(9.)
            .center_y()
            .w_full()
            .child(text_button(
                ui,
                "add-machine",
                tr!(ui, "machine.add"),
                true,
                |s, _| s.open_machine_form(None),
            ))
            .child(text_button(
                ui,
                "import-machines",
                tr!(ui, "import.title"),
                false,
                |s, _| s.open_import(),
            )),
    );
    let mut active = col().key("servers-connected").w_full().gap(3.);
    let mut saved = col().key("servers-saved").w_full().gap(3.);
    let mut has_active = false;
    let mut has_saved = false;
    for machine in &state.config.machines {
        let id = machine.id.clone();
        let name = machine.display_name(ui.messages).to_owned();
        let connected = machine.is_local() || state.machine_active(&machine.id);
        let main = button(
            ui,
            row()
                .key(format!("server-settings-{id}"))
                .role("button")
                .label(name.clone())
                .w_full()
                .h(54.)
                .px(10.)
                .center_y()
                .radius(8.)
                .gap(11.),
        )
        .grow(1.)
        .min_w(0.)
        .on_press(move |s: &mut AppState| s.open_machine_form(Some(&id)));
        let mut detail = col().grow(1.).min_w(0.).gap(2.).child(
            text(name)
                .font(label_font(13., 650.))
                .color(ui.foreground)
                .truncate_fade(),
        );
        if let Some(mut dest) = machine.destination()
            && (dest != machine.name || machine.port.is_some())
        {
            if let Some(port) = machine.port {
                dest.push_str(&format!(":{port}"));
            }
            detail = detail.child(
                text(dest)
                    .font(label_font(11.5, 500.))
                    .color(ui.muted)
                    .truncate_fade(),
            );
        }
        let mut main = main.child(detail);
        if !machine.is_local() && connected {
            main = main.child(dot(ui.online).key(format!("machine-online-{}", machine.id)));
        }
        main = main
            .child(symbol(&RIGHT, 15., ui.muted).key(format!("machine-open-icon-{}", machine.id)));
        let mut row = row().w_full().h(54.).center_y().gap(6.).child(main);
        if !connected {
            let connect_id = machine.id.clone();
            row = row.child(
                text_button(
                    ui,
                    format!("connect-server-{connect_id}"),
                    tr!(ui, "machine.connect"),
                    false,
                    move |s, _| s.connect_from_settings(&connect_id),
                )
                .h(28.)
                .px(10.),
            );
        }
        if connected {
            active = active.child(row);
            has_active = true;
        } else {
            saved = saved.child(row);
            has_saved = true;
        }
    }
    content = content.child(divider(ui));
    if has_active {
        content = content
            .child(section_heading(
                ui,
                "settings-connected-heading",
                tr!(ui, "settings.connected"),
            ))
            .child(active);
    }
    if has_saved {
        content = content
            .child(section_heading(
                ui,
                "settings-saved-heading",
                tr!(ui, "settings.savedServers"),
            ))
            .child(saved);
    }
    content
}

fn section_heading(ui: &Ui, key: &'static str, label: &'static str) -> El {
    row()
        .key(key)
        .w_full()
        .h(28.)
        .px(3.)
        .center_y()
        .child(text(label).font(label_font(11.5, 650.)).color(ui.muted))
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

pub(super) fn tabs(ui: &Ui, form: &SettingsForm) -> El {
    let mut bar = row()
        .w_full()
        .h(36.)
        .px(3.)
        .gap(3.)
        .center_y()
        .radius(9.)
        .fill(ui.field_bg)
        .role("group")
        .label(tr!(ui, "settings.tabs"));
    for (key, label, tab, icon) in [
        (
            "appearance-tab",
            tr!(ui, "settings.appearance"),
            SettingsTab::Appearance,
            &PALETTE,
        ),
        (
            "general-tab",
            tr!(ui, "settings.general"),
            SettingsTab::General,
            &SLIDERS,
        ),
        (
            "agent-tab",
            tr!(ui, "settings.agent"),
            SettingsTab::Agent,
            &DOCUMENT,
        ),
        (
            "servers-tab",
            tr!(ui, "settings.servers"),
            SettingsTab::Servers,
            &SERVER,
        ),
        (
            "shortcuts-tab",
            tr!(ui, "settings.shortcuts"),
            SettingsTab::Shortcuts,
            &KEYBOARD,
        ),
        (
            "help-tab",
            tr!(ui, "settings.help"),
            SettingsTab::Help,
            &CIRCLE_HELP,
        ),
    ] {
        let selected = tab == form.tab;
        let color = if selected { ui.foreground } else { ui.muted };
        let mut item = button(ui, row())
            .key(key)
            .label(label)
            .role("button")
            .checked(selected)
            .grow(1.)
            .flex_basis(0.)
            .min_w(0.)
            .h(30.)
            .px(4.)
            .center()
            .gap(5.)
            .radius(6.)
            .fill(if selected && ui.reduce_motion {
                ui.raised
            } else {
                rune::Color::TRANSPARENT
            })
            .on_press(move |s: &mut AppState| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.tab = tab;
                    f.recording_shortcut = None;
                    f.shortcut_error = None;
                }
                s.focus_form = false;
            });
        if selected && !ui.reduce_motion {
            item = item.child(
                el().key(format!("{key}-pill"))
                    .inert()
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .radius(6.)
                    .fill(ui.raised)
                    .matched("settings-tab-pill")
                    .matched_in_place()
                    .matched_motion(Spring::snappy(0.22, 0.04)),
            );
        }
        if ui.panel.width > 900. {
            item = item.child(symbol(icon, 14.5, color).key(format!("{key}-icon")));
        }
        bar = bar.child(
            item.child(
                text(label)
                    .key(format!("{key}-label"))
                    .min_w(0.)
                    .shrink()
                    .truncate_fade()
                    .font(label_font(12., if selected { 700. } else { 550. }))
                    .color(color),
            ),
        );
    }
    bar
}

pub(super) fn reset(ui: &Ui) -> El {
    let label = tr!(ui, "settings.reset");
    button(ui, row())
        .key("reset-appearance")
        .role("button")
        .label(label)
        .px(5.)
        .h(32.)
        .radius(6.)
        .center_y()
        .on_press(|s: &mut AppState| {
            if let Panel::Settings(f) = &mut s.panel {
                f.appearance.theme = Theme::default();
                f.appearance.accent = Accent::default();
                f.appearance.fonts = Fonts::default();
                f.fields[0] = TextEdit::new(crate::config::DEFAULT_FONT_SIZE.to_string());
                f.error = None;
            }
        })
        .child(text(label).font(label_font(12., 600.)).color(ui.muted))
}

fn setting(ui: &Ui, label: &str, control: El) -> El {
    row()
        .w_full()
        .h(50.)
        .gap(12.)
        .center_y()
        .child(
            text(label.to_owned())
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .font(label_font(13., 600.))
                .color(ui.foreground),
        )
        .child(control)
}

fn swatches(ui: &Ui, form: &SettingsForm) -> El {
    let mut choices = row().gap(6.).center_y();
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
        let mut swatch = row().size(20., 20.).center().fill(shade).radius(10.);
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
                .size(28., 28.)
                .radius(14.)
                .center()
                .border(
                    1.5,
                    if selected {
                        shade
                    } else {
                        rune::Color::TRANSPARENT
                    },
                )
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
            "JetBrains Mono Nerd",
            fonts.terminal.as_deref(),
        )
    } else {
        (
            "interface-family",
            tr!(ui, "settings.interfaceFont"),
            UI_FONT,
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
    } else {
        options.push(ComboboxOption::new(SYSTEM_UI, tr!(ui, "font.system")));
    }
    let families = state.font_catalog.families;
    if picker.is_open()
        && let Some(families) = families
    {
        for family in families {
            if terminal && (!family.monospace() || family.name() == NERD_FONT)
                || !terminal && family.name() == UI_FONT
            {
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
    let kit = kit(ui);
    let width = if terminal {
        if ui.panel.width < 580. { 151. } else { 174. }
    } else if value.is_some() {
        184.
    } else {
        106.
    };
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
    .width(width)
    .menu_width(300.)
    .surface_fill(ui.panel_bg)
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
    // Keep the controls below the specimen still while the user adjusts the
    // point size. At large sizes, show a single unscaled line instead.
    let compact = size > 19.;
    let mut preview = col()
        .key("font-preview")
        .w_full()
        .h(69.)
        .center_y()
        .clip_rounded(9.0)
        .fill(c(ui.terminal.background))
        .border(1.0, ui.border)
        .radius(9.0)
        .px(16.0)
        .gap(1.);
    if !compact {
        preview = preview.child(
            row()
                .center_y()
                .child(sample(" ~/aurora ", c(Accent::Blue.color(ui.dark))))
                .child(sample(" main", ui.accent)),
        );
    }
    preview.child(
        row()
            .center_y()
            .child(sample("❯ ", ui.online))
            .child(sample("AaBb 0O1l → ", ui.foreground))
            .child(if compact {
                sample(" main", ui.accent)
            } else {
                sample(tr!(ui, "settings.preview"), ui.foreground)
            })
            .child(el().w(8.))
            .child(
                el().size(size * 0.56, size * 1.14)
                    .radius(1.0)
                    .fill(ui.accent),
            ),
    )
}

pub(super) fn reset_shortcuts(ui: &Ui) -> El {
    let label = tr!(ui, "shortcuts.resetAll");
    button(ui, row())
        .key("reset-shortcuts")
        .role("button")
        .label(label)
        .px(5.)
        .h(32.)
        .radius(6.)
        .center_y()
        .on_press(|s: &mut AppState| s.reset_all_shortcuts())
        .child(text(label).font(label_font(12., 600.)).color(ui.muted))
}

fn shortcuts(ui: &Ui, form: &SettingsForm) -> El {
    use crate::shortcuts::{ShortcutAction, effective_binding, is_customized};

    let mut list = col().w_full().pb(12.).gap(5.0).child(
        text(tr!(ui, "shortcuts.hint"))
            .font(label_font(11.5, 450.))
            .color(ui.muted)
            .w_full()
            .wrap_anywhere(),
    );
    if let Some(error) = &form.shortcut_error {
        list = list.child(
            row()
                .key("shortcut-error")
                .w_full()
                .px(10.)
                .py(7.)
                .gap(7.)
                .center_y()
                .radius(8.)
                .fill(ui.warning.alpha(0.12))
                .border(1., ui.warning.alpha(0.35))
                .child(symbol(&ALERT, 14., ui.warning))
                .child(
                    text(error.clone())
                        .font(label_font(11.5, 550.))
                        .color(ui.warning)
                        .min_w(0.)
                        .grow(1.)
                        .wrap_anywhere(),
                ),
        );
    }

    for &action in ShortcutAction::visible() {
        let label = action.label(ui.messages);
        let id = action.id();
        let recording = form.recording_shortcut == Some(action);
        let customized = is_customized(&form.shortcuts, action);
        let binding_text = if recording {
            tr!(ui, "shortcuts.recording").to_owned()
        } else {
            effective_binding(&form.shortcuts, action).display()
        };
        let pill = button(ui, row())
            .key(format!("shortcut-bind-{id}"))
            .role("button")
            .label(format!("{label}: {binding_text}"))
            .h(26.)
            .px(10.)
            .center_y()
            .radius(6.)
            .fill(if recording {
                ui.accent.alpha(0.18)
            } else if customized {
                ui.raised
            } else {
                ui.field_bg
            })
            .border(
                1.,
                if recording {
                    ui.accent
                } else if customized {
                    ui.accent.alpha(0.45)
                } else {
                    ui.border
                },
            )
            .on_press(move |s: &mut AppState| s.start_shortcut_record(action))
            .child(
                text(binding_text)
                    .font(if recording {
                        label_font(11., 600.)
                    } else {
                        type_::MONO_CAPTION
                    })
                    .color(if recording {
                        ui.accent
                    } else if customized {
                        ui.foreground
                    } else {
                        ui.muted
                    })
                    .nowrap(),
            );
        let mut line = row()
            .key(format!("shortcut-row-{id}"))
            .w_full()
            .h(34.0)
            .gap(8.)
            .center_y()
            .child(
                text(label)
                    .font(field_font())
                    .color(ui.foreground)
                    .min_w(0.)
                    .grow(1.)
                    .truncate_fade(),
            )
            .child(pill);
        if customized {
            line = line.child(
                glyph_button(
                    ui,
                    format!("shortcut-reset-{id}"),
                    tr!(ui, "shortcuts.reset"),
                    &RESTORE_TAB,
                    move |s, _| s.reset_shortcut(action),
                )
                .size(24., 24.),
            );
        }
        list = list.child(line);
    }

    list = list.child(divider(ui).mt(6.)).child(section_heading(
        ui,
        "shortcuts-fixed-heading",
        tr!(ui, "shortcuts.reference"),
    ));
    for (label, mac, linux) in [
        (tr!(ui, "keys.focus"), "⇧ ⌘ ← ↑ ↓ →", "Ctrl Shift ← ↑ ↓ →"),
        (
            tr!(ui, "keys.resize"),
            "⇧ ⌥ ⌘ ← ↑ ↓ →",
            "Ctrl Shift Alt ← ↑ ↓ →",
        ),
        (tr!(ui, "shortcuts.tabsJump"), "⌘ 1–9", "Ctrl Shift 1–9"),
    ] {
        list = list.child(
            row()
                .w_full()
                .h(30.0)
                .center_y()
                .child(text(label).font(field_font()).color(ui.muted))
                .child(el().grow(1.0))
                .child(
                    text(if cfg!(target_os = "macos") {
                        mac
                    } else {
                        linux
                    })
                    .font(type_::MONO_CAPTION)
                    .color(ui.faint),
                ),
        );
    }
    list
}

fn kit(ui: &Ui) -> Kit {
    super::super::ui_kit(ui)
}

fn appearance(ui: &Ui, state: &AppState, form: &SettingsForm, overlays: &mut Vec<El>) -> El {
    use rune_kit_core::{Select, SelectOption};
    let selected = match form.appearance.language {
        Language::Chinese => "zh-CN",
        Language::English => "en",
        Language::System => "system",
    };
    let language = Select::options(
        "language",
        [
            SelectOption::new("system", tr!(ui, "settings.system")),
            SelectOption::new("zh-CN", Language::Chinese.messages().info().label()),
            SelectOption::new("en", Language::English.messages().info().label()),
        ],
    )
    .label(tr!(ui, "settings.language"))
    .current(Some(selected))
    .width(112.)
    .menu_width(158.)
    .open_state(&state.language_picker, |s: &mut AppState| {
        &mut s.language_picker
    })
    .on_choose(|s: &mut AppState, id, _| {
        if let Panel::Settings(form) = &mut s.panel {
            form.appearance.language = match id {
                "zh-CN" => Language::Chinese,
                "en" => Language::English,
                _ => Language::System,
            };
            form.error = None;
        }
    })
    .build(&kit(ui), overlays);
    let step = |delta: i32| {
        let (key, label, icon) = if delta < 0 {
            ("size-down", tr!(ui, "settings.smaller"), &MINUS)
        } else {
            ("size-up", tr!(ui, "settings.larger"), &PLUS)
        };
        glyph_button(ui, key, label, icon, move |s, _| {
            if let Panel::Settings(f) = &mut s.panel {
                let n = f.fields[0]
                    .text
                    .parse::<f32>()
                    .unwrap_or(crate::config::DEFAULT_FONT_SIZE);
                f.fields[0] = TextEdit::new(
                    (n.round() as i32)
                        .saturating_add(delta)
                        .clamp(8, 32)
                        .to_string(),
                );
                f.error = None;
            }
        })
        .size(27., 28.)
    };
    let size = text_input(&form.fields[0], label_font(12., 600.))
        .key("form-field-0")
        .label(tr!(ui, "settings.sizeHint"))
        .single_line()
        .w(35.)
        .h(30.)
        .px(8.)
        .py(6.)
        .color(ui.foreground)
        .on_edit(|s: &mut AppState| s.form_field(0))
        .on_escape(|s: &mut AppState, _: &mut Tx| s.dismiss_panel());
    let size = row()
        .h(32.)
        .center_y()
        .gap(1.)
        .radius(8.)
        .fill(ui.raised)
        .border(1., ui.foreground.alpha(0.10))
        .child(step(-1))
        .child(size)
        .child(step(1));
    let terminal = row()
        .gap(12.)
        .center_y()
        .child(font_picker(ui, state, form, true, overlays))
        .child(size);
    col()
        .w_full()
        .pt(4.)
        .child(themes(ui, form))
        .child(setting(ui, tr!(ui, "settings.accent"), swatches(ui, form)))
        .child(divider(ui))
        .child(setting(ui, tr!(ui, "settings.terminalFont"), terminal))
        .child(preview(ui, form).mb(5.))
        .child(setting(
            ui,
            tr!(ui, "settings.interfaceFont"),
            font_picker(ui, state, form, false, overlays),
        ))
        .child(divider(ui))
        .child(setting(ui, tr!(ui, "settings.language"), language))
}

fn themes(ui: &Ui, form: &SettingsForm) -> El {
    let system = form.appearance.theme == Theme::System;
    let toggle = button(ui, row())
        .key("theme-system")
        .role("switch")
        .checked(system)
        .label(tr!(ui, "settings.systemTheme"))
        .radius(8.)
        .gap(12.)
        .center_y()
        .h(30.)
        .on_press(move |s: &mut AppState| {
            if let Panel::Settings(f) = &mut s.panel {
                f.appearance.theme = if system { Theme::Dark } else { Theme::System };
            }
        })
        .child(
            text(tr!(ui, "settings.systemTheme"))
                .font(label_font(12., 500.))
                .color(ui.muted),
        )
        .child(
            el().size(34., 20.)
                .radius(10.)
                .fill(if system { ui.accent } else { ui.track })
                .child(
                    el().key("theme-knob")
                        .size(14., 14.)
                        .mt(3.)
                        .ml(if system { 17. } else { 3. })
                        .radius(7.)
                        .fill(c(0xffffff)),
                ),
        );
    let mut cards = row().w_full().gap(8.);
    for (key, name, theme, colors) in [
        (
            "theme-dark",
            tr!(ui, "theme.dark"),
            Theme::Dark,
            [0x151620, 0x292b3d, 0xb5a2ff, 0x62677e],
        ),
        (
            "theme-light",
            tr!(ui, "theme.light"),
            Theme::Light,
            [0xffffff, 0xe8eaf2, 0x7862cd, 0xb0b6c6],
        ),
        (
            "theme-forest",
            tr!(ui, "theme.forest"),
            Theme::Forest,
            [0x101c1b, 0x233937, 0x7cd5b4, 0x537167],
        ),
    ] {
        let [paper, side, accent, ink] = colors.map(c);
        let selected = form.appearance.theme == theme
            || (system && (if ui.dark { Theme::Dark } else { Theme::Light }) == theme);
        let dash = |w: f32, color| el().w_full().max_w(w).h(3.).radius(1.5).fill(color);
        let thumb = row()
            .h(77.)
            .w_full()
            .fill(paper)
            .radius(8.)
            .clip_rounded(8.)
            .border(1., ui.foreground.alpha(0.07))
            .child(
                col()
                    .h_full()
                    .w(43.)
                    .gap(6.)
                    .pt(7.)
                    .px(6.)
                    .fill(side)
                    .child(
                        row().h(8.).gap(3.).children(
                            [0xff7475, 0xffc369, 0x62d6a4]
                                .map(|t| el().size(4., 4.).radius(2.).fill(c(t))),
                        ),
                    )
                    .child(dash(31., ink.alpha(0.46)))
                    .child(dash(31., accent.alpha(0.62)).h(6.))
                    .child(dash(30., ink.alpha(0.46))),
            )
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .child(
                        row()
                            .h(17.)
                            .w_full()
                            .px(6.)
                            .center_y()
                            .fill(side)
                            .child(dash(42., ink.alpha(0.36)).h(8.).radius(4.)),
                    )
                    .child(
                        col()
                            .w_full()
                            .pt(8.)
                            .px(8.)
                            .gap(5.)
                            .child(dash(43., accent))
                            .child(dash(88., ink))
                            .child(dash(56., ink.alpha(0.65)))
                            .child(el().size(5., 8.).radius(1.).fill(accent)),
                    ),
            );
        cards = cards.child(
            button(ui, col())
                .key(key)
                .label(name)
                .role("button")
                .checked(selected)
                .grow(1.)
                .min_w(0.)
                .flex_basis(0.)
                .radius(11.)
                .gap(2.)
                .center()
                .on_press(move |s: &mut AppState| {
                    if let Panel::Settings(f) = &mut s.panel {
                        f.appearance.theme = theme
                    }
                })
                .child(
                    col()
                        .w_full()
                        .padding(4.)
                        .radius(12.)
                        .border(
                            2.,
                            if selected {
                                ui.accent
                            } else {
                                rune::Color::TRANSPARENT
                            },
                        )
                        .child(thumb),
                )
                .child(
                    text(name)
                        .font(label_font(12., if selected { 650. } else { 500. }))
                        .color(if selected { ui.foreground } else { ui.muted }),
                ),
        );
    }
    col()
        .w_full()
        .gap(4.)
        .child(setting(ui, tr!(ui, "settings.theme"), toggle).h(32.))
        .child(cards)
}
