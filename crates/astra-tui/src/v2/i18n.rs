//! Lightweight clean-sheet bilingual localization for Astra TUI v2.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    ZhCn,
    ZhTw,
    En,
}

impl Lang {
    pub fn from_app(lang: crate::i18n::Language) -> Self {
        match lang {
            crate::i18n::Language::Simplified => Self::ZhCn,
            crate::i18n::Language::Traditional => Self::ZhTw,
            crate::i18n::Language::English => Self::En,
        }
    }

    pub fn to_app(self) -> crate::i18n::Language {
        match self {
            Self::ZhCn => crate::i18n::Language::Simplified,
            Self::ZhTw => crate::i18n::Language::Traditional,
            Self::En => crate::i18n::Language::English,
        }
    }

    pub fn to_choice(self) -> crate::client::preferences::LanguageChoice {
        match self {
            Self::ZhCn => crate::client::preferences::LanguageChoice::Simplified,
            Self::ZhTw => crate::client::preferences::LanguageChoice::Traditional,
            Self::En => crate::client::preferences::LanguageChoice::English,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::ZhCn => Self::En,
            Self::En => Self::ZhTw,
            Self::ZhTw => Self::ZhCn,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::En => "en",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ZhCn => "简中",
            Self::ZhTw => "繁中",
            Self::En => "EN",
        }
    }
}

pub fn tr<'a>(lang: Lang, zh: &'a str, en: &'a str) -> &'a str {
    match lang {
        Lang::ZhCn | Lang::ZhTw => zh,
        Lang::En => en,
    }
}

pub fn tr3<'a>(lang: Lang, zh_cn: &'a str, zh_tw: &'a str, en: &'a str) -> &'a str {
    match lang {
        Lang::ZhCn => zh_cn,
        Lang::ZhTw => zh_tw,
        Lang::En => en,
    }
}
