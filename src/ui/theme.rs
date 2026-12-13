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
    pub dark: bool,
    pub reduce_motion: bool,
    pub bg: Color,
    pub sidebar_bg: Color,
    pub selected_bg: Color,
    pub field_bg: Color,
    pub border: Color,
    pub foreground: Color,
    pub muted: Color,
    pub faint: Color,
    pub accent: Color,
    pub online: Color,
    pub warning: Color,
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
            messages: appearance.language.messages(),
            dark,
            reduce_motion: state.reduce_motion(),
            bg: color(0x17181b, 0xf8f9fb, 0x141817),
            sidebar_bg: color(0x1c1d21, 0xf0f2f6, 0x171d1c),
            selected_bg: color(0x303238, 0xe0e5ed, 0x28312f),
            field_bg: color(0x111215, 0xffffff, 0x101413),
            border: color(0x303238, 0xd9dde5, 0x303936),
            foreground: c(terminal.foreground),
            muted: color(0xb1b4bf, 0x4d5666, 0xa4afa9),
            faint: color(0x9296a2, 0x606a7a, 0x8b9992),
            accent: c(accent),
            online: color(0x75cca0, 0x18764f, 0x7bc8a4),
            warning: color(0xf4ac82, 0xab441b, 0xe09a6b),
            track: color(0x494c55, 0xb2bac6, 0x414946),
            terminal,
        }
    }
}
