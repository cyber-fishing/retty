//! Non-focus-stealing floating notification HUD built on Rune's native overlay surface.
//!
//! Displays up to 3 stacked compact notification cards in the top-right corner of the
//! primary display (`OverlayInput::Regions` + `KeyPolicy::None`), so empty overlay space
//! passes clicks straight through and showing a card never interrupts typing in another app.
//! Clicking a card brings Retty forward and jumps straight to the target page & terminal.

use std::time::Duration;

use rune::{
    Align, AppHandle, Color, Cx, El, KeyPolicy, OverlayHandle, OverlayInput, OverlayLevel,
    OverlayOptions, OverlaySpec, ScreenEdge, Shadow, TextStyle, col, el, row, text,
};

use crate::app::AppState;
use crate::core::notify::{AlertItem, AlertKind};

const HUD_WIDTH: f32 = 344.0;
const HUD_HEIGHT: f32 = 256.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HudCard {
    pub id: u64,
    pub kind: AlertKind,
    pub status_label: String,
    pub title: String,
    pub subtitle: String,
}

#[derive(Default)]
pub struct HudState {
    pub cards: Vec<HudCard>,
    pub dark: bool,
    pub app: Option<AppHandle<AppState>>,
}

/// Manages the optional floating notification overlay handle inside `AppState`.
#[derive(Default)]
pub struct NotificationHud {
    pub handle: Option<OverlayHandle<HudState>>,
    shown: bool,
}

impl NotificationHud {
    pub fn sync(&mut self, alerts: &[AlertItem], dark: bool, messages: &rune_i18n::I18n) {
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        if alerts.is_empty() {
            if self.shown {
                self.shown = false;
                handle.fade_out(Duration::from_millis(140));
                handle.update(|state, _| state.cards.clear());
            }
            return;
        }
        let cards: Vec<HudCard> = alerts
            .iter()
            .map(|item| {
                let status_label = match item.kind {
                    AlertKind::Blocked => tr!(@get messages, "notify.blocked").to_owned(),
                    AlertKind::Done => tr!(@get messages, "notify.done").to_owned(),
                    AlertKind::Error => tr!(@get messages, "notify.error").to_owned(),
                    AlertKind::Bell => tr!(@get messages, "notify.bell").to_owned(),
                };
                let title = match item.agent_name.as_deref() {
                    Some(agent) if !agent.is_empty() => format!("{agent} · {}", item.machine_name),
                    _ => item.machine_name.clone(),
                };
                HudCard {
                    id: item.id,
                    kind: item.kind,
                    status_label,
                    title,
                    subtitle: item.tab_title.clone(),
                }
            })
            .collect();
        handle.update(move |state, _| {
            state.cards = cards;
            state.dark = dark;
        });
        if !self.shown {
            self.shown = true;
            handle.fade_in(Duration::from_millis(140));
        }
    }
}

pub fn overlay_spec() -> OverlaySpec<HudState> {
    OverlaySpec::new("retty-notify", (HUD_WIDTH, HUD_HEIGHT), view)
        .edge(ScreenEdge::Top)
        .align(Align::End)
        .margin(16.0)
        .inset(16.0)
        .interactive(true)
        .suspend_during_file_dialog(true)
        .options(OverlayOptions {
            level: OverlayLevel::AboveStatus,
            keys: KeyPolicy::None,
            input: OverlayInput::Regions,
            ..Default::default()
        })
}

fn c(hex: u32) -> Color {
    Color::srgb(hex)
}

fn hud_font(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh((size * 1.4).round())
}

fn view(state: &HudState, _cx: &mut Cx<HudState>) -> El {
    let mut stack = col().w_full().gap(8.0);
    for card in &state.cards {
        stack = stack.child(card_el(state, card));
    }
    stack
}

fn card_el(state: &HudState, card: &HudCard) -> El {
    let (bg, border, fg, muted, close_bg) = if state.dark {
        (
            c(0x161922).alpha(0.95),
            c(0xFFFFFF).alpha(0.12),
            c(0xF1F3F9),
            c(0x9BA3B4),
            c(0xFFFFFF).alpha(0.08),
        )
    } else {
        (
            c(0xFFFFFF).alpha(0.96),
            c(0x111827).alpha(0.12),
            c(0x141720),
            c(0x5C6475),
            c(0x111827).alpha(0.06),
        )
    };
    let tone = match card.kind {
        AlertKind::Blocked => c(0xF59E0B),
        AlertKind::Error => c(0xEF4444),
        AlertKind::Done => c(0x22C55E),
        AlertKind::Bell => c(0x3B82F6),
    };
    let alert_id = card.id;
    let dismiss_id = card.id;

    let badge = row()
        .px(7.0)
        .py(2.0)
        .radius(6.0)
        .fill(tone.alpha(0.16))
        .center_y()
        .gap(5.0)
        .child(el().size(6.0, 6.0).radius(3.0).fill(tone))
        .child(
            text(card.status_label.clone())
                .font(hud_font(11.0, 600.0))
                .color(tone),
        );

    let close_btn = row()
        .key(format!("hud-dismiss-{dismiss_id}"))
        .hit()
        .size(22.0, 22.0)
        .radius(6.0)
        .center()
        .cursor(rune::Cursor::Pointer)
        .hover(close_bg)
        .on_press(move |s: &mut HudState| {
            s.cards.retain(|c| c.id != dismiss_id);
            if let Some(app) = s.app.as_ref() {
                app.update(move |state, _| state.dismiss_notification(dismiss_id));
            }
        })
        .child(text("×").font(hud_font(14.0, 600.0)).color(muted));

    let header = row()
        .w_full()
        .center_y()
        .justify_between()
        .gap(8.0)
        .child(badge)
        .child(close_btn);

    let body = col()
        .w_full()
        .gap(2.0)
        .child(
            text(card.title.clone())
                .font(hud_font(13.0, 600.0))
                .color(fg)
                .truncate_fade(),
        )
        .child(
            text(card.subtitle.clone())
                .font(hud_font(11.5, 450.0))
                .color(muted)
                .truncate_fade(),
        );

    col()
        .key(format!("hud-card-{alert_id}"))
        .hit()
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(6.0)
        .radius(12.0)
        .cursor(rune::Cursor::Pointer)
        .fill(bg)
        .border(1.0, border)
        .box_shadow(Shadow {
            y: 6.0,
            blur: 20.0,
            color: c(0x050615).alpha(0.28),
            ..Default::default()
        })
        .on_press(move |s: &mut HudState| {
            s.cards.retain(|c| c.id != alert_id);
            if let Some(app) = s.app.as_ref() {
                app.open();
                app.update(move |state, _| state.activate_notification(alert_id));
            }
        })
        .child(header)
        .child(body)
}
