//! UI texts in German and English, stored as Project Fluent files in `locales/`.
//!
//! Adding a language: add `locales/<code>.ftl`, a [`Language`] variant and its
//! entry in [`source`]. The tests check that every language has every key.

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use unic_langid::LanguageIdentifier;

pub use fluent_bundle::FluentValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    German,
    English,
}

impl Language {
    pub const ALL: [Language; 2] = [Language::German, Language::English];

    pub fn code(self) -> &'static str {
        match self {
            Language::German => "de",
            Language::English => "en",
        }
    }

    /// Name shown in the language picker, always in the language itself.
    pub fn native_name(self) -> &'static str {
        match self {
            Language::German => "Deutsch",
            Language::English => "English",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|lang| lang.code() == code)
    }

    /// German if Windows runs in German, English otherwise.
    pub fn system() -> Self {
        sys_locale::get_locale()
            .and_then(|tag| Self::from_code(&tag.to_ascii_lowercase()[..2.min(tag.len())]))
            .unwrap_or(Language::English)
    }
}

fn source(lang: Language) -> &'static str {
    match lang {
        Language::German => include_str!("../locales/de.ftl"),
        Language::English => include_str!("../locales/en.ftl"),
    }
}

fn bundle(lang: Language) -> FluentBundle<FluentResource> {
    let id: LanguageIdentifier = lang.code().parse().expect("valid language code");
    let resource = FluentResource::try_new(source(lang).to_owned())
        .unwrap_or_else(|(_, errors)| panic!("locales/{}.ftl: {errors:?}", lang.code()));
    let mut bundle = FluentBundle::new(vec![id]);
    // No Unicode isolation marks around arguments: egui would draw them as boxes.
    bundle.set_use_isolating(false);
    bundle
        .add_resource(resource)
        .unwrap_or_else(|errors| panic!("locales/{}.ftl: {errors:?}", lang.code()));
    bundle
}

pub struct I18n {
    language: Language,
    bundle: FluentBundle<FluentResource>,
    fallback: FluentBundle<FluentResource>,
}

impl I18n {
    pub fn new(language: Language) -> Self {
        Self {
            language,
            bundle: bundle(language),
            fallback: bundle(Language::English),
        }
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// Text for `id`; falls back to English, then to the id itself.
    pub fn tr(&self, id: &str) -> String {
        self.format(id, None)
    }

    pub fn tr_args<'a>(&self, id: &str, args: &[(&'a str, FluentValue<'a>)]) -> String {
        let mut fluent_args = FluentArgs::new();
        for (name, value) in args {
            fluent_args.set(*name, value.clone());
        }
        self.format(id, Some(&fluent_args))
    }

    fn format(&self, id: &str, args: Option<&FluentArgs>) -> String {
        for bundle in [&self.bundle, &self.fallback] {
            if let Some(pattern) = bundle.get_message(id).and_then(|msg| msg.value()) {
                let mut errors = Vec::new();
                return bundle.format_pattern(pattern, args, &mut errors).into_owned();
            }
        }
        id.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(lang: Language) -> Vec<&'static str> {
        source(lang)
            .lines()
            .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
            .filter(|key| !key.starts_with([' ', '#']))
            .collect()
    }

    #[test]
    fn all_languages_parse_and_share_keys() {
        let reference = keys(Language::English);
        assert!(!reference.is_empty());
        for lang in Language::ALL {
            let i18n = I18n::new(lang);
            let own = keys(lang);
            for key in &reference {
                assert!(own.contains(key), "{} is missing `{key}`", lang.code());
                assert!(i18n.bundle.has_message(key));
            }
            for key in &own {
                assert!(reference.contains(key), "{} has extra key `{key}`", lang.code());
            }
        }
    }

    #[test]
    fn arguments_are_inserted_without_isolation_marks() {
        let i18n = I18n::new(Language::German);
        let text = i18n.tr_args("toast-no-engine", &[("action", "Schütteln".into())]);
        assert_eq!(text, "Schütteln: Android läuft noch nicht.");
    }

    #[test]
    fn unknown_key_returns_id() {
        assert_eq!(I18n::new(Language::English).tr("does-not-exist"), "does-not-exist");
    }
}
