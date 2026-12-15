use super::*;
use crate::appearance::{Accent, Appearance, Fonts, NERD_FONT, SYSTEM_MONO, Theme};
use crate::i18n::Language;

fn settle(rt: &mut Runtime<AppState>, time: f64) {
    for step in 0..3 {
        rt.frame(time + step as f64 * 0.25);
    }
}

fn contains(rt: &Runtime<AppState>, label: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.text.as_deref() == Some(label))
}

fn fill(rt: &Runtime<AppState>, key: &str) -> rune::Color {
    rt.elements()
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap()
        .fill
}

#[test]
fn appearance_is_previewed_without_mutating_the_workspace_and_cancel_restores_it() {
    let mut state = state_with_terminal();
    state.config.appearance.language = Language::English;
    state.config.machines[0].name = "笔记本".into();
    let original = state.config.clone();
    let mut rt = runtime(state);
    settle(&mut rt, 0.0);
    let id = rt.state.focused_id();
    press_button(&mut rt, "settings");
    settle(&mut rt, 1.0);
    assert!(contains(&rt, "Settings"));
    press_button(&mut rt, "language-trigger");
    settle(&mut rt, 1.55);
    press_button(&mut rt, "language-option-zh-CN");
    settle(&mut rt, 2.0);
    assert!(contains(&rt, "终端字体") && contains(&rt, "笔记本"));
    press_button(&mut rt, "theme-light");
    settle(&mut rt, 3.0);
    assert_eq!(fill(&rt, "font-preview"), rune::Color::srgb(0xfcfcff));
    press_button(&mut rt, "accent-teal");
    settle(&mut rt, 4.0);
    assert_eq!(
        fill(&rt, "form-save"),
        rune::Color::srgb(Accent::Teal.color(false))
    );
    assert_eq!(rt.state.config, original);
    rt.state.form_field(0).text = "NaN".into();
    press_button(&mut rt, "form-save");
    settle(&mut rt, 5.0);
    assert!(contains(&rt, "字号应在 8 到 32 之间"));
    press_button(&mut rt, "form-cancel");
    settle(&mut rt, 6.0);
    assert_eq!(rt.state.config, original);
    assert!(contains(&rt, "Machines") && contains(&rt, "Settings"));
    assert_eq!(rt.state.focused_id(), id);
    assert_eq!(fill(&rt, app::PRIMARY_PANE), rune::Color::srgb(0x151620));
}

#[test]
fn font_picker_search_select_and_escape_keep_the_terminal_isolated() {
    let mut state = state_with_terminal();
    state.config.appearance.language = Language::English;
    state.open_settings();
    let mut rt = runtime(state);
    settle(&mut rt, 0.0);
    assert!(
        rt.font_families().1.contains(NERD_FONT),
        "{:?}",
        rt.font_families()
    );
    press_button(&mut rt, "terminal-family-trigger");
    settle(&mut rt, 1.0);
    assert!(rt.state.font_pickers[1].is_open());
    type_text(&mut rt, "system mono");
    settle(&mut rt, 2.0);
    assert_eq!(rt.state.font_pickers[1].search().text, "system mono");
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt, 3.0);
    assert_eq!(
        rt.state.appearance().fonts.terminal.as_deref(),
        Some(SYSTEM_MONO)
    );
    assert!(
        rt.font_families().1.starts_with(SYSTEM_MONO),
        "{:?}",
        rt.font_families()
    );
    assert!(!rt.state.font_pickers[1].is_open());
    press_button(&mut rt, "interface-family-trigger");
    settle(&mut rt, 4.0);
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt, 5.0);
    assert!(!rt.state.font_pickers[0].is_open());
    assert!(matches!(rt.state.panel, app::Panel::Settings(_)));
    press_button(&mut rt, "form-cancel");
    settle(&mut rt, 6.0);
    assert!(matches!(rt.state.panel, app::Panel::None));
    assert_eq!(rt.state.config.appearance.fonts, Fonts::default());
    assert!(!screen(&rt.state).contains("system mono"));
}

#[test]
fn save_and_reload_apply_size_theme_and_both_font_slots() {
    let mut state = state_with_terminal();
    let active = state.focused_id();
    state.open_settings();
    let mut rt = runtime(state);
    settle(&mut rt, 0.0);
    let saved = Appearance {
        theme: Theme::Light,
        accent: Accent::Violet,
        fonts: Fonts {
            interface: Some("DejaVu Sans".into()),
            terminal: Some("DejaVu Sans Mono".into()),
        },
        ..Appearance::default()
    };
    let app::Panel::Settings(form) = &mut rt.state.panel else {
        panic!()
    };
    form.appearance = saved.clone();
    form.fields[0].text = "18".into();
    press_button(&mut rt, "form-save");
    settle(&mut rt, 1.0);
    assert_eq!(rt.state.focused_id(), active);
    assert_eq!(rt.state.font_size(), 18.0);
    assert_eq!(rt.state.config.appearance, saved);
    assert!(rt.font_families().0.contains("DejaVu Sans"));
    assert!(rt.font_families().1.contains("DejaVu Sans Mono"));
    assert_eq!(fill(&rt, app::PRIMARY_PANE), rune::Color::srgb(0xfcfcff));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    rt.state.config.save(&path).unwrap();
    let config = AppConfig::load_from(&path).unwrap();
    assert_eq!(config, rt.state.config);
    let mut state = AppState::with_config(config);
    state.ensure_terminal();
    let mut reopened = runtime(state);
    settle(&mut reopened, 0.0);
    let (rect, _) = reopened.presented(app::PRIMARY_PANE).unwrap();
    let expected = (rect[2] / reopened.state.cell_width).floor() as u16;
    assert_eq!(reopened.state.focused_session().unwrap().size().1, expected);
    assert!(reopened.state.cell_width > 9.0);
    assert!(reopened.font_families().1.contains("DejaVu Sans Mono"));
}

#[test]
fn old_or_unrecognized_preferences_do_not_break_session_loading() {
    let old: AppConfig = serde_json::from_str(r#"{"font_size": 16}"#).unwrap();
    assert_eq!(old.appearance, Appearance::default());
    assert_eq!(old.font_size, 16.0);
    let newer: AppConfig = serde_json::from_str(
        r#"{"appearance":{"theme":"new","accent":"other","language":"future"}}"#,
    )
    .unwrap();
    assert_eq!(newer.appearance, Appearance::default());
}

#[test]
fn adjusting_the_sample_never_moves_the_other_controls_or_resizes_a_live_pty() {
    let mut state = state_with_terminal();
    state.open_settings();
    let mut rt = runtime(state);
    settle(&mut rt, 0.);
    let y = rt.find("language-trigger").unwrap().1;
    let size = rt.state.focused_session().unwrap().size();
    for (i, points) in [8, 18, 21, 32, 14].iter().enumerate() {
        rt.update(|s, _| s.form_field(0).text = points.to_string());
        settle(&mut rt, 1. + i as f64);
        assert!((rt.find("language-trigger").unwrap().1 - y).abs() < 0.5);
        assert_eq!(rt.state.focused_session().unwrap().size(), size);
    }
}
