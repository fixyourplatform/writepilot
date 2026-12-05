//! An emoji for the meaning of a word: place 4 of the suggestion strip.
//!
//! The tables are Unicode CLDR annotations (`dict/emoji_ru.txt`, `dict/emoji_en.txt`, see `dict/README.md`):
//! for every emoji its name and its keywords. A Cyrillic word is looked up in the Russian table, a
//! Latin one in the English table, without regard to case and to «ё»/«е».
//!
//! Which emoji, best first:
//! 1. the emoji's name starts with the word («рукопожатие», «house», «дом с садом»), the name of fewer words first; a
//!    word inside a name («the» of «sign of the horns») does not count;
//! 2. the word is one of its keywords («встреча», «hello»);
//! 3. a keyword shares the word's stem: they start with the same letters, at least [`STEM_MIN`] of them and all but at
//!    most [`STEM_TAIL`] letters of the shorter one («встречу» and «встреча»).
//!
//! Within a group the emoji with more keywords of that stem goes first («привет»: 👋 has «привет» and «приветствие»,
//! 🤗 and 🫂 only «привет»), then the order of the CLDR file, which is the Unicode emoji order.

use std::sync::OnceLock;

use crate::emoji::{Settings, preferred_gender};

/// Letters two words must share from their start to count as one stem.
pub const STEM_MIN: usize = 4;
/// Letters at the end of the shorter word that may differ from the other word in one stem.
pub const STEM_TAIL: usize = 2;
/// A shorter word has no emoji looked up for it: one letter is not a meaning.
pub const MIN_LETTERS: usize = 2;

struct Row {
    emoji: &'static emojis::Emoji,
    /// The words of the name.
    name: Vec<&'static str>,
    /// Keywords, some of several words.
    keywords: Vec<&'static str>,
}

fn parse(text: &'static str) -> Vec<Row> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let cp = parts.next()?;
            let name = parts.next()?.split(' ').filter(|w| !w.is_empty()).collect();
            let keywords = parts.next()?.split('|').filter(|w| !w.is_empty()).collect();
            // CLDR writes its code points without the variation selector U+FE0F; the emoji inserted is the full one
            let emoji = emojis::get(cp).or_else(|| emojis::get(&format!("{cp}\u{fe0f}")))?;
            Some(Row { emoji, name, keywords })
        })
        .collect()
}

fn russian() -> &'static [Row] {
    static TABLE: OnceLock<Vec<Row>> = OnceLock::new();
    TABLE.get_or_init(|| parse(include_str!("../dict/emoji_ru.txt")))
}

fn english() -> &'static [Row] {
    static TABLE: OnceLock<Vec<Row>> = OnceLock::new();
    TABLE.get_or_init(|| parse(include_str!("../dict/emoji_en.txt")))
}

/// The word as the tables write it: lower case, «ё» as «е».
fn normal(word: &str) -> String {
    word.to_lowercase().replace('ё', "е")
}

/// `a` and `b` are words of one stem.
fn same_stem(a: &str, b: &str) -> bool {
    let common = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let shorter = a.chars().count().min(b.chars().count());
    common >= STEM_MIN && common + STEM_TAIL >= shorter
}

/// The emoji for the meaning of `word` (letters only; anything else gives none), with the skin tone and gender
/// preferred in the emoji settings, or `None` when the tables have no match or emoji are off.
pub fn emoji_for(word: &str, settings: &Settings) -> Option<&'static str> {
    if !settings.enabled || word.chars().count() < MIN_LETTERS || !word.chars().all(char::is_alphabetic) {
        return None;
    }
    let first = word.chars().next()?;
    let table = if ('\u{0400}'..='\u{04FF}').contains(&first) {
        russian()
    } else if first.is_ascii_alphabetic() {
        english()
    } else {
        return None;
    };
    let q = normal(word);
    // (group: 0 name, 1 keyword, 2 stem; name length; stem keywords; place in the file)
    let mut best: Option<((u8, usize, std::cmp::Reverse<usize>, usize), &Row)> = None;
    for (i, row) in table.iter().enumerate() {
        let stems = row.keywords.iter().filter(|k| same_stem(&q, k)).count();
        let exact = row.keywords.contains(&q.as_str());
        let named = row.name.first() == Some(&q.as_str());
        let group = if named {
            0
        } else if exact {
            1
        } else if stems > 0 {
            2
        } else {
            continue;
        };
        let key = (group, if named { row.name.len() } else { 0 }, std::cmp::Reverse(stems), i);
        if best.as_ref().is_none_or(|(b, _)| key < *b) {
            best = Some((key, row));
        }
    }
    let base = preferred_gender(best?.1.emoji, settings.preferred_gender);
    Some(base.with_skin_tone(settings.preferred_skin_tone.unicode()).unwrap_or(base).as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emoji(word: &str) -> Option<&'static str> {
        emoji_for(word, &Settings::default())
    }

    #[test]
    fn keywords_and_names_give_the_emoji_of_the_meaning_in_russian_and_english() {
        assert_eq!(emoji("встреча"), Some("🤝"), "only 🤝 has the keyword; 🤗 has «встречи»");
        assert_eq!(emoji("привет"), Some("👋"), "👋 has two keywords of the stem, 🤗 and 🫂 one");
        assert_eq!(emoji("Привет"), Some("👋"), "case does not matter");
        assert_eq!(emoji("hello"), Some("👋"), "👋 and 🫂 have the keyword, 👋 comes first in the Unicode order");
        assert_eq!(emoji("кофе"), Some("☕"));
        assert_eq!(emoji("coffee"), Some("☕"));
        assert_eq!(emoji("пицца"), Some("🍕"));
        assert_eq!(emoji("pizza"), Some("🍕"), "the name «pizza» beats 🍄‍🟫 whose keywords also hold it");
        assert_eq!(emoji("дом"), Some("🏠"), "the shorter name «дом» beats «дом с садом»");
        assert_eq!(emoji("house"), Some("🏠"));
        assert_eq!(emoji("fire"), Some("🔥"));
        assert_eq!(emoji("the"), None, "«sign of the horns» is not about «the»");
        assert_eq!(emoji("with"), None);
        assert_eq!(emoji("встречу"), Some("🤗"), "by the stem only: 🤗 «встречи» and 🤝 «встреча» tie, the file order decides");
    }

    #[test]
    fn no_emoji_for_unknown_short_mixed_or_switched_off_words() {
        assert_eq!(emoji("ыыыыы"), None);
        assert_eq!(emoji("я"), None, "one letter");
        assert_eq!(emoji("кот2"), None, "not only letters");
        assert_eq!(emoji("Ωμέγα"), None, "no table for Greek");
        assert_eq!(emoji_for("привет", &Settings { enabled: false, ..Settings::default() }), None);
    }

    #[test]
    fn the_preferred_skin_tone_is_applied_where_the_emoji_has_one() {
        let dark = Settings { preferred_skin_tone: crate::emoji::SkinTone::Dark, ..Settings::default() };
        assert_eq!(emoji_for("привет", &dark), Some("👋🏿"));
        assert_eq!(emoji_for("кофе", &dark), Some("☕"), "no tones");
    }

    #[test]
    fn stems_need_four_common_letters_and_at_most_two_others() {
        assert!(same_stem("встреч", "встреча"));
        assert!(same_stem("привет", "приветствие"));
        assert!(same_stem("встречу", "встречи"));
        assert!(!same_stem("кот", "котик"), "three common letters");
        assert!(!same_stem("hello", "help"));
        assert!(!same_stem("встреча", "встряска"), "four common letters, three of the shorter word differ");
    }
}
