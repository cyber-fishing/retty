//! Persisted appearance choices and the two Rune font slots. The bundled NL face has no
//! programming ligatures, and its Mono variant keeps prompt icons on the terminal grid.

use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::i18n::Language;

pub const NERD_FONT: &str = "JetBrainsMonoNL Nerd Font Mono";
pub const UI_FONT: &str = "Manrope";
pub const SYSTEM_UI: &str = "system-ui";
pub const SYSTEM_MONO: &str = "ui-monospace";
pub const UI_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Manrope.ttf");
pub const MONO_REGULAR_BYTES: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMonoNLNerdFontMono-Regular.ttf");
pub const MONO_BOLD_BYTES: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMonoNLNerdFontMono-Bold.ttf");
pub const FACES: &[&[u8]] = &[MONO_REGULAR_BYTES, MONO_BOLD_BYTES];

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    System,
    Light,
    Forest,
    #[default]
    #[serde(other)]
    Dark,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    Blue,
    Teal,
    Amber,
    Coral,
    Pink,
    #[default]
    #[serde(other)]
    Violet,
}

impl Accent {
    pub const ALL: [Self; 6] = [
        Self::Violet,
        Self::Blue,
        Self::Teal,
        Self::Amber,
        Self::Coral,
        Self::Pink,
    ];

    /// Each pair stays readable on the corresponding window and button surfaces.
    pub fn color(self, dark: bool) -> u32 {
        let (night, day) = match self {
            Self::Blue => (0x86baff, 0x3065b4),
            Self::Violet => (0xb5a2ff, 0x7655c2),
            Self::Teal => (0x75dcca, 0x147868),
            Self::Amber => (0xf0c484, 0x975a0e),
            Self::Coral => (0xff9f89, 0xad4432),
            Self::Pink => (0xf1a4cf, 0xaa3a75),
        };
        if dark { night } else { day }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Appearance {
    pub language: Language,
    pub theme: Theme,
    pub accent: Accent,
    pub fonts: Fonts,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Fonts {
    /// None uses Manrope, with the system font covering CJK and other scripts.
    pub interface: Option<String>,
    /// None uses the embedded face. "ui-monospace" selects the platform monospace.
    pub terminal: Option<String>,
}

impl Fonts {
    pub fn repair(&mut self) {
        for name in [&mut self.interface, &mut self.terminal] {
            if name.as_ref().is_some_and(|s| {
                s.trim().is_empty() || s.len() > 256 || s.chars().any(char::is_control)
            }) {
                *name = None;
            }
        }
    }

    fn families(&self) -> (String, String) {
        // Quote a family as a single CSS name, even if it contains commas or quotes.
        fn with_fallback(name: Option<&str>, fallback: &str) -> String {
            match name {
                Some(name) => format!(
                    r#""{}", {fallback}"#,
                    name.replace('\\', "\\\\").replace('"', "\\\"")
                ),
                None => fallback.to_owned(),
            }
        }
        let ui = match self.interface.as_deref() {
            Some(SYSTEM_UI) => format!("system-ui, {UI_FONT}, Inter"),
            other => with_fallback(other, &format!("{UI_FONT}, system-ui, Inter")),
        };
        let mono = match self.terminal.as_deref() {
            Some(SYSTEM_MONO) => format!(r#"ui-monospace, "{NERD_FONT}""#),
            other => with_fallback(other, &format!(r#""{NERD_FONT}", ui-monospace"#)),
        };
        (ui, mono)
    }

    pub fn apply(&self, tx: &mut Tx, first: bool) {
        if first {
            tx.add_static_font(UI_FONT_BYTES);
            for face in FACES {
                tx.add_static_font(face);
            }
        }
        let (sans, mono) = self.families();
        tx.set_font_families(sans, mono);
    }
}

/// Extracting system font metadata can take hundreds of milliseconds on a cold machine.
/// Both pickers stay usable with their built-in choices while Core Text/fontconfig works.
#[derive(Default)]
pub struct FontCatalog {
    pub families: Option<&'static [rune::text::InstalledFamily]>,
    pending: Option<std::sync::mpsc::Receiver<&'static [rune::text::InstalledFamily]>>,
}

impl FontCatalog {
    pub fn load(&mut self, wake: crate::terminal::SharedWaker) {
        if self.families.is_some() || self.pending.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("retty-fonts".into())
            .spawn(move || {
                if tx.send(rune::text::installed_families()).is_ok() {
                    crate::terminal::wake(&wake);
                }
            })
            .is_ok()
        {
            self.pending = Some(rx);
        }
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending else {
            return false;
        };
        match rx.try_recv() {
            Ok(list) => self.families = Some(list),
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
        }
        self.pending = None;
        true
    }
}

impl Theme {
    pub fn scheme(self) -> rune::ColorScheme {
        match self {
            Self::Dark | Self::Forest => rune::ColorScheme::Dark,
            Self::Light => rune::ColorScheme::Light,
            Self::System => rune::ColorScheme::System,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_faces_cover_prompt_symbols_at_a_single_cell_advance() {
        for (index, bytes) in FACES.iter().enumerate() {
            let face = ttf_parser::Face::parse(bytes, 0).unwrap();
            assert!(face.is_monospaced());
            assert_eq!(face.is_bold(), index == 1);
            assert!(
                face.names()
                    .into_iter()
                    .any(|n| n.to_string().as_deref() == Some(NERD_FONT))
            );
            let advance = |c| {
                face.glyph_hor_advance(face.glyph_index(c).unwrap())
                    .unwrap()
            };
            for glyph in [
                'i', '0', '\u{e0b0}', '\u{e0a0}', '\u{e5ff}', '\u{e725}', '\u{f15b}', '\u{f120}',
                '\u{f07b}',
            ] {
                assert_eq!(advance(glyph), advance('M'), "U+{:04X}", glyph as u32);
            }
        }
    }

    #[test]
    fn names_are_quoted_as_one_family_and_keep_a_nerd_fallback() {
        let mut fonts = Fonts {
            terminal: Some(r#"One, "Two""#.into()),
            interface: Some("bad\nname".into()),
        };
        fonts.repair();
        assert!(fonts.interface.is_none());
        let (_, mono) = fonts.families();
        assert!(mono.starts_with(r#""One, \"Two\"", "#));
        assert!(mono.contains(NERD_FONT));
    }
}
