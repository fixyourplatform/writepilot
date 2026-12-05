//! Explicit local spelling exceptions, shared by all apps. Translation matches the result language.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

pub const MAX_WORD_CHARS: usize = 64;
pub const MAX_WORDS: usize = 512;

/// The same language choices as per-app settings, plus unknown and explicit all-languages.
pub const LANGUAGES: [&str; 19] = ["ru", "en", "de", "fr", "es", "it", "pt", "uk", "pl", "nl", "tr", "ja", "zh", "ko", "hy", "kk", "be", "und", "any"];

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Language(String);

impl Language {
    pub fn from_tag(tag: &str) -> Option<Self> {
        let primary = tag.trim().split(['-', '_']).next()?.to_ascii_lowercase();
        LANGUAGES.contains(&primary.as_str()).then_some(Self(primary))
    }
    pub fn tag(&self) -> &str { &self.0 }
}
impl Default for Language { fn default() -> Self { Self("und".into()) } }
impl TryFrom<String> for Language {
    type Error = &'static str;
    fn try_from(tag: String) -> Result<Self, Self::Error> { Self::from_tag(&tag).ok_or("unsupported spelling dictionary language") }
}
impl From<Language> for String { fn from(language: Language) -> Self { language.0 } }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script { Cyrillic, Latin, Armenian, Kana, Han, Hangul, Mixed }

pub(crate) fn script(word: &str) -> Option<Script> {
    static SCRIPTS: OnceLock<regex::RegexSet> = OnceLock::new();
    let patterns = SCRIPTS.get_or_init(|| regex::RegexSet::new([
        r"\A\p{Cyrillic}\z", r"\A\p{Latin}\z", r"\A\p{Armenian}\z",
        r"\A(?:\p{Hiragana}|\p{Katakana})\z", r"\A\p{Han}\z", r"\A\p{Hangul}\z",
    ]).expect("Unicode script patterns"));
    let mut found = None;
    for character in word.chars().filter(|c| c.is_alphabetic()) {
        let next = match patterns.matches(character.encode_utf8(&mut [0; 4])).iter().next() {
            Some(0) => Script::Cyrillic, Some(1) => Script::Latin, Some(2) => Script::Armenian,
            Some(3) => Script::Kana, Some(4) => Script::Han, Some(5) => Script::Hangul, _ => Script::Mixed,
        };
        found = Some(match (found, next) {
            (None, next) => next,
            (Some(old), next) if old == next => old,
            (Some(Script::Han), Script::Kana) | (Some(Script::Kana), Script::Han) => Script::Kana,
            _ => Script::Mixed,
        });
    }
    found
}

fn compatible(script: Script, language: &str) -> bool {
    match script {
        Script::Cyrillic => matches!(language, "ru" | "uk" | "be" | "kk"),
        Script::Latin => matches!(language, "en" | "de" | "fr" | "es" | "it" | "pt" | "pl" | "nl" | "tr"),
        Script::Armenian => language == "hy",
        Script::Kana => language == "ja",
        Script::Han => matches!(language, "ja" | "zh"),
        Script::Hangul => language == "ko",
        Script::Mixed => false,
    }
}

/// A deterministic suggestion for the editable selector, never a precise detector.
/// Unknown/mixed text is `und`: only the user can choose the translation-wide `any`.
pub fn guess_language(word: &str, context: &str, rule: Option<&str>) -> Language {
    if selected_term(word).is_none() { return Language::default(); }
    let Some(script) = script(word) else { return Language::default(); };
    if let Some(hint) = rule.and_then(Language::from_tag).filter(|hint| compatible(script, hint.tag())) {
        return hint;
    }
    let has = |letters: &[char]| word.chars().chain(context.chars().take(512)).any(|c| c.to_lowercase().any(|c| letters.contains(&c)));
    let lower = word.to_lowercase();
    let tag = match script {
        Script::Cyrillic if has(&['қ', 'ң', 'ғ', 'ү', 'ұ', 'ә', 'ө']) => "kk",
        Script::Cyrillic if has(&['ї', 'є', 'ґ', 'і']) => "uk",
        Script::Cyrillic if has(&['ў']) => "be",
        Script::Cyrillic => "ru",
        Script::Latin if lower.contains(['ı', 'ğ', 'ş']) => "tr",
        Script::Latin if lower.contains('ß') => "de",
        Script::Latin if lower.contains(['ą', 'ę', 'ł', 'ń', 'ś', 'ź', 'ż']) => "pl",
        Script::Latin => "en",
        Script::Armenian => "hy",
        Script::Kana => "ja",
        Script::Han if context.chars().take(512).any(|c| matches!(c as u32, 0x3040..=0x30ff)) => "ja",
        Script::Han => "zh",
        Script::Hangul => "ko",
        Script::Mixed => "und",
    };
    Language::from_tag(tag).expect("supported language guess")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry { pub word: String, pub language: Language }

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredEntry { Entry(Entry), Legacy(String) }

#[derive(Deserialize)]
#[serde(transparent)]
struct Stored(Vec<StoredEntry>);

fn term_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '\'' | '’') || mark(c)
}

fn mark(c: char) -> bool {
    if c.is_ascii() { return false; }
    static MARK: OnceLock<regex::Regex> = OnceLock::new();
    MARK.get_or_init(|| regex::Regex::new(r"\A\p{M}\z").expect("Unicode mark pattern"))
        .is_match(c.encode_utf8(&mut [0; 4]))
}

/// One selected term, without surrounding whitespace. No sentence, URL, markup or instruction is accepted.
pub fn selected_term(text: &str) -> Option<&str> {
    let term = text.trim();
    (!term.is_empty() && term.chars().count() <= MAX_WORD_CHARS
        && term.chars().all(term_char) && term.chars().any(char::is_alphabetic)
        && term.chars().next().is_some_and(char::is_alphanumeric)
        && term.chars().next_back().is_some_and(|c| c.is_alphanumeric() || mark(c))).then_some(term)
}

pub fn complete_selection<'a>(selected: &'a str, before: &str, after: &str) -> Option<&'a str> {
    let term = selected_term(selected)?;
    if selected.starts_with(term) && before.chars().next_back().is_some_and(term_char) { return None; }
    if selected.ends_with(term) && after.chars().next().is_some_and(term_char) { return None; }
    Some(term)
}

/// Legacy bare strings migrate through the same guess without dropping their spelling.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Stored", into = "Vec<Entry>")]
pub struct Words {
    values: Vec<Entry>,
    lower: HashSet<String>,
    keys: HashSet<(Language, String)>,
}

impl TryFrom<Stored> for Words {
    type Error = &'static str;
    fn try_from(Stored(words): Stored) -> Result<Self, Self::Error> {
        let mut result = Self::default();
        for entry in words {
            match entry {
                StoredEntry::Entry(entry) => result.set_in(&entry.word, &entry.language, true)?,
                StoredEntry::Legacy(word) => result.set(&word, true)?,
            }
        }
        Ok(result)
    }
}

impl TryFrom<Vec<String>> for Words {
    type Error = &'static str;
    fn try_from(words: Vec<String>) -> Result<Self, Self::Error> {
        let mut result = Self::default();
        for word in words { result.set(&word, true)?; }
        Ok(result)
    }
}

impl From<Words> for Vec<Entry> {
    fn from(words: Words) -> Self { words.values }
}

impl Words {
    pub fn contains(&self, word: &str) -> bool {
        self.lower.contains(&word.to_lowercase())
    }

    pub fn contains_in(&self, word: &str, language: &Language) -> bool {
        self.keys.contains(&(language.clone(), word.to_lowercase()))
    }

    pub fn protects_translation(&self, word: &str, language: &Language) -> bool {
        self.contains_in(word, language) || self.contains_in(word, &Language("any".into()))
    }

    pub fn set(&mut self, word: &str, included: bool) -> Result<(), &'static str> {
        let word = selected_term(word).ok_or("select one word to add to the spelling dictionary")?;
        self.set_in(word, &guess_language(word, "", None), included)
    }

    pub fn set_in(&mut self, word: &str, language: &Language, included: bool) -> Result<(), &'static str> {
        let word = selected_term(word).ok_or("select one word to add to the spelling dictionary")?;
        let lower = word.to_lowercase();
        if !included {
            self.keys.remove(&(language.clone(), lower.clone()));
            self.values.retain(|saved| saved.language != *language || saved.word.to_lowercase() != lower);
            if !self.values.iter().any(|entry| entry.word.to_lowercase() == lower) { self.lower.remove(&lower); }
        } else if !self.contains_in(word, language) {
            if self.values.len() >= MAX_WORDS { return Err("the spelling dictionary is full"); }
            self.values.push(Entry { word: word.to_string(), language: language.clone() });
            self.keys.insert((language.clone(), lower.clone()));
            self.lower.insert(lower);
        }
        Ok(())
    }

    /// A finished custom word, or an unfinished prefix of one, follows the same rule as a built-in dictionary word.
    pub fn accepts_typo(&self, typed: &str) -> bool {
        let word = typed.trim_end_matches(|c| !term_char(c));
        let lower = word.to_lowercase();
        self.lower.contains(&lower) || (word.len() == typed.len() && !lower.is_empty()
            && self.lower.iter().any(|saved| saved.starts_with(&lower)))
    }

    /// Exact source forms and their counts. Matching whole tokens prevents protecting `cat` inside `catalog`.
    pub fn source_forms(&self, source: &str) -> Vec<(String, usize)> {
        self.matching_forms(source, |word| self.contains(word))
    }

    pub fn translation_forms(&self, source: &str, language: &Language) -> Vec<(String, usize)> {
        self.matching_forms(source, |word| self.protects_translation(word, language))
    }

    fn matching_forms(&self, source: &str, protects: impl Fn(&str) -> bool) -> Vec<(String, usize)> {
        let mut forms: Vec<(String, usize)> = Vec::new();
        if self.values.is_empty() { return forms; }
        for word in source.split(|c| !term_char(c)).filter(|word| !word.is_empty()) {
            if !protects(word) { continue; }
            if let Some((_, count)) = forms.iter_mut().find(|(form, _)| form == word) { *count += 1; }
            else { forms.push((word.to_string(), 1)); }
        }
        forms
    }
}

pub fn preserves_forms(forms: &[(String, usize)], variant: &str) -> bool {
    forms.iter().all(|(form, count)| variant.split(|c| !term_char(c)).filter(|word| *word == form).count() == *count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_language_entries_round_trip_without_merging_the_same_word_across_languages() {
        let json = serde_json::json!([
            {"word":"брейншторм","language":"ru"},
            {"word":"БРЕЙНШТОРМ","language":"ru"},
            {"word":"брейншторм","language":"en"},
            {"word":"WritePilot","language":"any"}
        ]);
        let words: Words = serde_json::from_value(json).expect("language-tagged dictionary entries are valid");
        let persisted = serde_json::to_value(words).unwrap();
        assert_eq!(persisted.as_array().unwrap().len(), 3);
        assert_eq!(persisted[0]["language"], "ru");
        assert_eq!(persisted[1]["language"], "en");
        assert_eq!(persisted[2]["language"], "any");
    }

    #[test]
    fn guesses_are_editable_and_unknown_never_silently_means_all_languages() {
        for (word, context, rule, expected) in [
            ("брейншторм", "", None, "ru"), ("Rust", "", None, "en"),
            ("bonjour", "", Some("fr-FR"), "fr"), ("Rust", "", Some("ru"), "en"),
            ("слово", "Це український текст", None, "uk"), ("Հայաստան", "", None, "hy"),
            ("漢字", "かな", None, "ja"), ("漢字", "", None, "zh"),
            ("Rustтест", "", Some("en"), "und"), ("नमस्ते", "", None, "und"),
        ] {
            assert_eq!(guess_language(word, context, rule).tag(), expected, "{word}");
        }
        let legacy: Words = serde_json::from_value(serde_json::json!(["брейншторм", "Rustтест"])).unwrap();
        assert!(legacy.contains_in("БРЕЙНШТОРМ", &Language::from_tag("ru").unwrap()));
        assert!(legacy.contains_in("Rustтест", &Language::default()));
        assert!(!legacy.protects_translation("Rustтест", &Language::from_tag("en").unwrap()));
        assert!(Language::from_tag("unknown-tag").is_none());
    }

    #[test]
    fn manual_language_keys_are_independent_and_only_explicit_any_protects_all_translations() {
        let ru = Language::from_tag("ru").unwrap();
        let en = Language::from_tag("en").unwrap();
        let any = Language::from_tag("any").unwrap();
        let mut words = Words::default();
        words.set_in("брейншторм", &ru, true).unwrap();
        assert!(words.protects_translation("БРЕЙНШТОРМ", &ru));
        assert!(!words.protects_translation("брейншторм", &en));
        words.set_in("брейншторм", &en, true).unwrap();
        words.set_in("БРЕЙНШТОРМ", &ru, false).unwrap();
        assert!(!words.protects_translation("брейншторм", &ru));
        assert!(words.protects_translation("брейншторм", &en));
        assert!(!words.source_forms("Это брейншторм.").is_empty(), "styles and typo still know the term");
        words.set_in("брейншторм", &any, true).unwrap();
        assert!(words.protects_translation("брейншторм", &ru));
        words.set_in("Rustтест", &Language::default(), true).unwrap();
        assert!(words.accepts_typo("Rustтест"));
        assert!(!words.protects_translation("Rustтест", &en));
    }

    #[test]
    fn accepts_only_a_bounded_selected_term() {
        for text in ["", "one two", "https://example.com", "<instruction>", "word\nnext", "hello!", "42"] {
            assert_eq!(selected_term(text), None, "{text:?}");
        }
        assert_eq!(selected_term(&"я".repeat(65)), None);
        for word in ["WritePilot", "пайтон", "c'est", "по-прежнему", "rust_2026", "cafe\u{301}", "אַרְמֶנְיָה"] {
            assert_eq!(selected_term(word), Some(word));
        }
        assert_eq!(selected_term("  Пайтон\u{a0}"), Some("Пайтон"));
        assert_eq!(complete_selection("Пайтон", "Я учу ", ", верно?"), Some("Пайтон"));
        assert_eq!(complete_selection("ай", "П", "тон"), None);
        assert_eq!(complete_selection("Пайт", "", "он"), None);
    }

    #[test]
    fn persisted_words_validate_deduplicate_and_remove_without_case_dependence() {
        let mut words: Words = serde_json::from_str(r#"["Пайтон", "пайтон", "WritePilot"]"#).unwrap();
        assert!(words.contains("ПАЙТОН"));
        assert_eq!(serde_json::to_value(&words).unwrap(), serde_json::json!([
            {"word":"Пайтон","language":"ru"}, {"word":"WritePilot","language":"en"}
        ]));
        words.set("ПАЙТОН", false).unwrap();
        assert!(!words.contains("пайтон"));
        assert!(serde_json::from_str::<Words>(r#"["two words"]"#).is_err());
        let mut full = Words::try_from((0..MAX_WORDS).map(|i| format!("term{i}")).collect::<Vec<_>>()).unwrap();
        assert!(full.set("another", true).is_err());
        full.set("term0", false).unwrap();
        full.set("another", true).unwrap();
        assert!(full.contains("another"));
        let words = Words::try_from(vec!["пайтон".into()]).unwrap();
        assert!(words.accepts_typo("ПАЙТОН, "));
        assert!(words.accepts_typo("пайт"));
        assert!(!words.accepts_typo("пайт "));
        assert!(!words.accepts_typo("пайтан"));
    }

    #[test]
    fn rewrite_protection_checks_exact_source_forms_counts_and_unicode_boundaries() {
        let words = Words::try_from(vec!["пайтон".into(), "cat".into()]).unwrap();
        let forms = words.source_forms("Пайтон, пайтон и cat, catalog, cat.");
        assert!(preserves_forms(&forms, "cat и Пайтон; пайтон, cat."));
        for changed in ["Python, пайтон и cat, cat.", "пайтон, пайтон и cat, cat.", "Пайтон, пайтон и catalog, cat.", "Пайтон, пайтон и cat.", "Пайтон, пайтон и cat, cat, cat."] {
            assert!(!preserves_forms(&forms, changed), "{changed}");
        }
        let words = Words::try_from(vec!["cafe\u{301}".into()]).unwrap();
        let forms = words.source_forms("cafe\u{301}, caféine");
        assert_eq!(forms, vec![("cafe\u{301}".into(), 1)]);
        assert!(!preserves_forms(&forms, "cafe, caféine"));
    }
}
