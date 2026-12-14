//! Rune builds the message tables into the binary. Views can preview a language without
//! changing the language of background jobs until the user saves the settings.

use std::sync::LazyLock;

use rune_i18n::I18n;
use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/i18n.rs"));

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "en")]
    English,
    #[default]
    #[serde(rename = "system", other)]
    System,
}

pub static APP: LazyLock<I18n> = LazyLock::new(|| {
    let messages = I18n::new(&CATALOG);
    messages.set_locale(*SYSTEM);
    messages
});

static SYSTEM: LazyLock<usize> = LazyLock::new(|| {
    let preferred = rune_i18n::system_languages();
    I18n::new(&CATALOG).negotiate(preferred.iter().map(String::as_str))
});

impl Language {
    fn index(self) -> usize {
        let catalog = &*APP;
        match self {
            Self::System => *SYSTEM,
            Self::Chinese => catalog.find_locale("zh-CN").unwrap(),
            Self::English => catalog.find_locale("en").unwrap(),
        }
    }

    pub fn apply(self) {
        APP.set_locale(self.index());
    }

    pub fn messages(self) -> &'static I18n {
        static CATALOGS: LazyLock<Vec<I18n>> = LazyLock::new(|| {
            (0..CATALOG.locales().len())
                .map(|i| {
                    let messages = I18n::new(&CATALOG);
                    messages.set_locale(i);
                    messages
                })
                .collect()
        });
        &CATALOGS[self.index()]
    }
}

/// Only translate labels that Retty originally generated. Keep the stored text intact,
/// including names users edited directly in the configuration.
pub fn default_label<'a>(name: &'a str, messages: &I18n, key: &'static str) -> &'a str {
    let key = rune_i18n::Key::named(KEYS, key);
    if [Language::Chinese, Language::English]
        .iter()
        .any(|language| language.messages().text(key) == name)
    {
        messages.text(key)
    } else {
        name
    }
}

/// Both fixed and formatted messages use compile-time checked keys. Text received from
/// shells, user-defined names and filenames are always values, never lookup keys.
macro_rules! tr {
    ($key:literal $(, $name:ident = $value:expr)* $(,)?) => {
        tr!(@get $crate::i18n::APP, $key $(, $name = $value)*)
    };
    ($ui:ident, $key:literal $(, $name:ident = $value:expr)* $(,)?) => {
        tr!(@get $ui.messages, $key $(, $name = $value)*)
    };
    (@get $messages:expr, $key:literal) => {{
        const KEY: rune_i18n::Key = rune_i18n::Key::named($crate::i18n::KEYS, $key);
        $messages.text(KEY)
    }};
    (@get $messages:expr, $key:literal, $($name:ident = $value:expr),+) => {{
        const KEY: rune_i18n::Key = rune_i18n::Key::named($crate::i18n::KEYS, $key);
        $messages.format(KEY, &[$((stringify!($name), &$value)),+])
    }};
}

macro_rules! plural {
    ($key:literal, $count:expr) => {
        plural!(@get $crate::i18n::APP, $key, $count)
    };
    ($ui:ident, $key:literal, $count:expr) => {
        plural!(@get $ui.messages, $key, $count)
    };
    (@get $messages:expr, $key:literal, $count:expr) => {{
        const KEY: rune_i18n::PluralKey = rune_i18n::PluralKey::named($crate::i18n::PLURALS, $key);
        $messages.plural_format(KEY, $count as u64, &[])
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn every_catalog_has_the_same_keys_and_placeholders() {
        fn schema(json: &str) -> BTreeMap<String, BTreeSet<String>> {
            let entries: BTreeMap<String, String> = serde_json::from_str(json).unwrap();
            entries
                .into_iter()
                .map(|(key, text)| {
                    assert!(!text.trim().is_empty(), "{key}");
                    let args = rune_i18n::parts(&text)
                        .filter_map(|part| match part {
                            rune_i18n::Part::Arg(name) => Some(name.to_owned()),
                            rune_i18n::Part::Text(text) => {
                                assert!(!text.contains(['{', '}']), "Bad placeholder in {key}");
                                None
                            }
                        })
                        .collect();
                    (key, args)
                })
                .collect()
        }
        let en = schema(include_str!("../i18n/app/en.json"));
        let zh = schema(include_str!("../i18n/app/zh-CN.json"));
        for key in en.keys().chain(zh.keys()) {
            assert_eq!(en.get(key), zh.get(key), "{key}");
        }
    }

    #[test]
    fn language_negotiation_and_english_plural_forms() {
        let en = Language::English.messages();
        assert_eq!(en.negotiate(["zh-CN"]), Language::Chinese.index());
        assert_eq!(en.negotiate(["zh-Hans"]), Language::Chinese.index());
        assert_eq!(en.negotiate(["en-GB"]), Language::English.index());
        let key = rune_i18n::PluralKey::named(PLURALS, "time.hours");
        assert_eq!(en.plural_format(key, 1, &[]), "1 hour ago");
        assert_eq!(en.plural_format(key, 2, &[]), "2 hours ago");
        assert_eq!(
            Language::Chinese.messages().plural_format(key, 2, &[]),
            "2 小时前"
        );
    }
}
