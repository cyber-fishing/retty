//! A view takes its paint and translated strings from one immutable snapshot. Draft settings
//! update this snapshot immediately without altering the saved workspace.

use rune::Color;

use super::{PanelLayout, c};
use crate::app::AppState;
use crate::appearance::Theme;
use crate::render::Palette;

pub(super) struct Ui {
    pub panel: PanelLayout,
    pub messages: &'static rune_i18n::I18n,
    pub titles: std::collections::HashMap<usize, String>,
    pub mappings: Vec<retty_net::forward::Mapping>,
    pub dark: bool,
    pub reduce_motion: bool,
    pub bg: Color,
    pub sidebar_bg: Color,
    pub panel_bg: Color,
    pub raised: Color,
    pub body: Color,
    pub accent_text: Color,
    pub hairline: Color,
    pub selected_bg: Color,
    pub field_bg: Color,
    pub border: Color,
    pub foreground: Color,
    pub muted: Color,
    pub faint: Color,
    pub accent: Color,
    pub online: Color,
    pub warning: Color,
    pub danger: Color,
    pub track: Color,
    pub terminal: Palette,
}

impl Ui {
    pub fn new(state: &AppState, system_dark: bool, panel: PanelLayout) -> Self {
        let appearance = state.appearance();
        let dark = match appearance.theme {
            Theme::System => system_dark,
            Theme::Light => false,
            Theme::Dark | Theme::Forest => true,
        };
        let forest = appearance.theme == Theme::Forest;
        let color = |night, day, pine| {
            c(if forest {
                pine
            } else if dark {
                night
            } else {
                day
            })
        };
        let accent = appearance.accent.color(dark);
        let terminal = Palette::theme(dark, forest, accent);
        Self {
            panel,
            titles: super::tabs::titles(state),
            mappings: state.forwards.list(),
            messages: appearance.language.messages(),
            dark,
            reduce_motion: state.reduce_motion(),
            bg: color(0x1b1c29, 0xf0f1f8, 0x172324),
            sidebar_bg: color(0x25263b, 0xf2f2f9, 0x192929),
            selected_bg: color(0x30313e, 0xdcdde5, 0x2c3737),
            panel_bg: color(0x222330, 0xf9fafe, 0x1c2c2b),
            raised: color(0x2c2d3b, 0xffffff, 0x293e3d),
            body: color(0xc0c0d3, 0x41485d, 0xc5d2ce),
            accent_text: color(0x21183c, 0xffffff, 0x171624),
            field_bg: color(0x191a27, 0xedecf4, 0x121f1e),
            border: color(0x30313c, 0xdcdde5, 0x303c3b),
            hairline: color(0x282836, 0xe5e6ed, 0x242e2f),
            foreground: c(terminal.foreground),
            muted: color(0x999bb2, 0x626981, 0x94aba8),
            faint: color(0x83869e, 0x727890, 0x839995),
            accent: c(accent),
            online: color(0x62d6a4, 0x149b69, 0x74d9a4),
            danger: color(0xff939c, 0xb4293e, 0xff9995),
            warning: color(0xf0c784, 0x985611, 0xf0c784),
            track: color(0x515364, 0xb2bac6, 0x415652),
            terminal,
        }
    }
}
