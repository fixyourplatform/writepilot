//! The emoji picker after a colon.
//!
//! Names are GitHub's (gemoji) short names from the [`emojis`] crate. The picker opens on a colon at the start of the
//! text or after whitespace. Typing filters the list; a closing colon (`:joy:`) keeps it open.
//! Order: the exact name, then names starting with the query (shorter first), then names where a part after `_`
//! starts with it; within a group, the order of the Unicode emoji list. At most [`MAX_ITEMS`] are shown.

use serde::{Deserialize, Serialize};

/// Preferences for emoji search and the Unicode value inserted by its picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub preferred_skin_tone: SkinTone,
    pub include_neutral_variant: bool,
    pub preferred_gender: Gender,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            preferred_skin_tone: SkinTone::Neutral,
            include_neutral_variant: false,
            preferred_gender: Gender::Neutral,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkinTone {
    #[default]
    Neutral,
    Light,
    MediumLight,
    Medium,
    MediumDark,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gender {
    #[default]
    Neutral,
    Female,
    Male,
}

/// Name characters needed to filter the list; a bare colon opens the unfiltered list.
pub const MIN_QUERY: usize = 1;
/// Emoji shown at most.
pub const MAX_ITEMS: usize = 8;

/// The open picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picker {
    /// Characters (Unicode scalar values) before the caret the chosen emoji replaces: the colon, the name and the
    /// closing colon if typed.
    pub delete_chars: usize,
    /// The name typed after the colon, lower case, without the closing colon.
    pub query: String,
    /// Emoji and the short name it matched, best first.
    pub items: Vec<(&'static str, &'static str)>,
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-')
}

/// How well `code` matches `query`: 0 exact, 1 starts with it, 2 a part after `_` starts with it.
fn rank(code: &str, query: &str) -> Option<(u8, usize)> {
    if code == query {
        Some((0, 0))
    } else if code.starts_with(query) {
        Some((1, code.len()))
    } else if code.split('_').skip(1).any(|part| part.starts_with(query)) {
        Some((2, 0))
    } else {
        None
    }
}

/// The picker for a field holding `before` and `after` the caret, if one is open.
pub fn picker(before: &str, after: &str) -> Option<Picker> {
    picker_with_settings(before, after, &Settings::default())
}

/// Search with the user's emoji preferences. Every returned Unicode sequence belongs to the
/// bundled Unicode database; preferences never construct an unchecked insertion string.
pub fn picker_with_settings(before: &str, after: &str, settings: &Settings) -> Option<Picker> {
    if !settings.enabled {
        return None;
    }
    if after
        .chars()
        .next()
        .is_some_and(|c| name_char(c) || c == ':')
    {
        return None; // the caret is inside a name
    }
    let (body, closing) = match before.strip_suffix(':') {
        Some(b) if b.chars().next_back().is_some_and(name_char) => (b, true),
        _ => (before, false),
    };
    let name_start = body
        .char_indices()
        .rev()
        .take_while(|&(_, c)| name_char(c))
        .last()
        .map_or(body.len(), |(i, _)| i);
    let name = &body[name_start..];
    let colon = body[..name_start].strip_suffix(':')?;
    if !colon.chars().next_back().is_none_or(char::is_whitespace) {
        return None; // «Note:jo», «10:30» and «http://» do not open it.
    }
    let query = name.to_ascii_lowercase();
    let mut found: Vec<((u8, usize), usize, &'static str, &'static str)> = emojis::iter()
        .enumerate()
        .filter_map(|(i, e)| {
            e.shortcodes()
                .filter_map(|c| rank(c, &query).map(|r| (r, i, e.as_str(), c)))
                .min_by_key(|m| m.0)
        })
        .collect();
    found.sort_by_key(|&(r, i, _, _)| (r, i));
    if found.is_empty() {
        return None;
    }
    let mut items = Vec::with_capacity(MAX_ITEMS);
    let mut seen = std::collections::HashSet::new();
    for (_, _, e, code) in found {
        // The source is always from emojis::iter(), so lookup cannot fail.
        let base = preferred_gender(emojis::get(e)?, settings.preferred_gender);
        let preferred = base
            .with_skin_tone(settings.preferred_skin_tone.unicode())
            .unwrap_or(base);
        for variant in [
            Some(preferred),
            settings.include_neutral_variant.then_some(base),
        ]
        .into_iter()
        .flatten()
        {
            if seen.insert(variant.as_str()) {
                items.push((variant.as_str(), code));
            }
            if items.len() == MAX_ITEMS {
                break;
            }
        }
        if items.len() == MAX_ITEMS {
            break;
        }
    }
    Some(Picker {
        delete_chars: 1 + name.chars().count() + usize::from(closing),
        query,
        items,
    })
}

impl SkinTone {
    pub(crate) fn unicode(self) -> emojis::SkinTone {
        match self {
            Self::Neutral => emojis::SkinTone::Default,
            Self::Light => emojis::SkinTone::Light,
            Self::MediumLight => emojis::SkinTone::MediumLight,
            Self::Medium => emojis::SkinTone::Medium,
            Self::MediumDark => emojis::SkinTone::MediumDark,
            Self::Dark => emojis::SkinTone::Dark,
        }
    }
}

/// Resolve the two Unicode encodings of gender variants: person/man/woman bases and
/// ZWJ female/male signs. A replacement is used only when the full sequence is in Unicode.
/// Multi-person and unsupported families keep their original meaning.
pub(crate) fn preferred_gender(emoji: &'static emojis::Emoji, gender: Gender) -> &'static emojis::Emoji {
    let mut neutral = emoji
        .as_str()
        .replace("\u{200d}♀\u{fe0f}", "")
        .replace("\u{200d}♂\u{fe0f}", "");
    let bases = [('🧑', '👩', '👨'), ('🧒', '👧', '👦'), ('🧓', '👵', '👴')];
    for &(person, woman, man) in &bases {
        if neutral.starts_with([woman, man]) {
            let candidate = format!("{person}{}", &neutral[woman.len_utf8()..]);
            if emojis::get(&candidate).is_some() {
                neutral = candidate;
            }
            break;
        }
    }
    let Some(neutral_emoji) = emojis::get(&neutral) else {
        return emoji;
    };
    if gender == Gender::Neutral {
        return neutral_emoji;
    }
    for &(person, woman, man) in &bases {
        if neutral.starts_with(person) {
            let prefix = if gender == Gender::Female { woman } else { man };
            if let Some(variant) =
                emojis::get(&format!("{prefix}{}", &neutral[person.len_utf8()..]))
            {
                return variant;
            }
        }
    }
    let sign = if gender == Gender::Female {
        "\u{200d}♀\u{fe0f}"
    } else {
        "\u{200d}♂\u{fe0f}"
    };
    if let Some(variant) = emojis::get(&format!("{neutral}{sign}")) {
        return variant;
    }
    // Directional activity emoji place gender before the final direction, not after it.
    if let Some(body) = neutral.strip_suffix("\u{200d}➡\u{fe0f}") {
        if let Some(variant) = emojis::get(&format!("{body}{sign}\u{200d}➡\u{fe0f}")) {
            return variant;
        }
    }
    neutral_emoji
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(before: &str) -> Option<&'static str> {
        picker(before, "").map(|p| p.items[0].0)
    }

    #[test]
    fn shortcode_filters_and_the_exact_name_comes_first() {
        let p = picker("so funny :joy", "").unwrap();
        assert_eq!(p.items[0], ("😂", "joy"));
        assert_eq!((p.delete_chars, p.query.as_str()), (4, "joy"));
        assert!(
            p.items.len() <= MAX_ITEMS && p.items.len() > 1,
            "{:?}",
            p.items
        );
        assert!(
            p.items.iter().any(|&(_, c)| c == "joy_cat"),
            "names starting with the query follow"
        );
        let p = picker(":joy:", "").unwrap();
        assert_eq!(
            (p.items[0].0, p.delete_chars),
            ("😂", 5),
            "the closing colon is replaced too"
        );
        assert_eq!(top(":JOY"), Some("😂"), "case does not matter");
        assert_eq!(top(":+1"), Some("👍"));
        assert_eq!(top(":100"), Some("💯"));
        assert_eq!(top(":-1"), Some("👎"));
    }

    #[test]
    fn order_exact_then_prefix_shorter_first_then_word_part() {
        let p = picker(":smile", "").unwrap();
        let codes: Vec<&str> = p.items.iter().map(|&(_, c)| c).collect();
        assert_eq!(codes[0], "smile");
        let prefix: Vec<usize> = codes
            .iter()
            .take_while(|c| c.starts_with("smile"))
            .map(|c| c.len())
            .collect();
        assert!(prefix.windows(2).all(|w| w[0] <= w[1]), "{codes:?}");
        let p = picker(":cat", "").unwrap();
        let codes: Vec<&str> = p.items.iter().map(|&(_, c)| c).collect();
        assert_eq!(codes[0], "cat");
        assert!(codes.iter().all(|c| c.starts_with("cat") || c.split('_').skip(1).any(|w| w.starts_with("cat"))), "{codes:?}");
        assert_eq!(codes.len(), MAX_ITEMS);
    }

    #[test]
    fn where_the_picker_does_not_open() {
        for before in [
            "Note:jo",
            "10:30",
            "a:jo",
            "http://exa",
            ":joy ",
            ":joy:x",
            ":zzzzqq",
        ] {
            assert_eq!(picker(before, ""), None, "{before:?}");
        }
        assert_eq!(picker(":jo", "y"), None, "the caret is inside a name");
        assert!(picker("text :jo", " more").is_some());
        assert!(picker("line\n:jo", "").is_some(), "after a line break");
    }

    #[test]
    fn disabled_preferences_close_the_picker() {
        let s = Settings {
            enabled: false,
            ..Settings::default()
        };
        assert_eq!(picker_with_settings(":joy", "", &s), None);
    }

    #[test]
    fn colon_opens_a_list_and_each_character_filters_it() {
        for before in [":", "text :", "line\n:", "  :"] {
            let p = picker_with_settings(before, "", &Settings::default()).unwrap();
            assert_eq!(p.delete_chars, 1);
            assert_eq!(p.query, "");
            assert_eq!(p.items.len(), MAX_ITEMS);
        }
        let p = picker(":j", "").unwrap();
        assert!(p.items.iter().all(|(_, c)| rank(c, "j").is_some()));
        for (before, after) in [
            ("12:", ""),
            ("time 10:30", ""),
            ("http:", ""),
            ("https://host:", ""),
            ("word:", ""),
            (":", "joy"),
            (":", ":"),
            ("::", ""),
            (":joy:x", ""),
        ] {
            assert_eq!(picker(before, after), None, "{before:?}|{after:?}");
        }
    }

    #[test]
    fn all_five_skin_tones_change_the_inserted_unicode() {
        for (tone, expected) in [
            (SkinTone::Light, "👍🏻"),
            (SkinTone::MediumLight, "👍🏼"),
            (SkinTone::Medium, "👍🏽"),
            (SkinTone::MediumDark, "👍🏾"),
            (SkinTone::Dark, "👍🏿"),
        ] {
            let s = Settings {
                preferred_skin_tone: tone,
                ..Settings::default()
            };
            let p = picker_with_settings(":+1:", "", &s).unwrap();
            assert_eq!(p.items[0].0, expected);
            assert_eq!(p.delete_chars, 4);
            assert!(p.items.iter().all(|(e, _)| emojis::get(e).is_some()));
        }
    }

    #[test]
    fn gender_and_tone_choose_existing_complete_zwj_sequences() {
        for (gender, expected) in [
            (Gender::Neutral, "🧑🏽‍⚕️"),
            (Gender::Female, "👩🏽‍⚕️"),
            (Gender::Male, "👨🏽‍⚕️"),
        ] {
            let s = Settings {
                preferred_gender: gender,
                preferred_skin_tone: SkinTone::Medium,
                ..Settings::default()
            };
            let p = picker_with_settings(":health_worker", "", &s).unwrap();
            assert_eq!(p.items[0].0, expected);
            assert_eq!(p.items.iter().filter(|(e, _)| *e == expected).count(), 1);
            assert!(p.items.iter().all(|(e, _)| emojis::get(e).is_some()));
        }
        let s = Settings {
            preferred_gender: Gender::Female,
            preferred_skin_tone: SkinTone::Dark,
            ..Settings::default()
        };
        assert_eq!(
            picker_with_settings(":runner", "", &s).unwrap().items[0].0,
            "🏃🏿‍♀️"
        );
        assert_eq!(
            picker_with_settings(":artist", "", &s).unwrap().items[0].0,
            "👩🏿‍🎨"
        );
        assert_eq!(
            picker_with_settings(":joy", "", &s).unwrap().items[0].0,
            "😂"
        );
    }

    #[test]
    fn neutral_variant_is_adjacent_and_deduplicated() {
        let s = Settings {
            preferred_skin_tone: SkinTone::Dark,
            preferred_gender: Gender::Female,
            include_neutral_variant: true,
            ..Settings::default()
        };
        let p = picker_with_settings(":health_worker", "", &s).unwrap();
        let values: Vec<_> = p.items.iter().map(|(e, _)| *e).collect();
        assert_eq!(&values[..2], &["👩🏿‍⚕️", "👩‍⚕️"]);
        assert_eq!(
            values
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            values.len()
        );
        let s = Settings {
            include_neutral_variant: true,
            ..Settings::default()
        };
        assert_eq!(picker_with_settings(":joy", "", &s), picker(":joy", ""));
        let p = picker_with_settings(":+1", "", &s).unwrap();
        assert_eq!(p.items.iter().filter(|(e, _)| *e == "👍").count(), 1);
    }

    #[test]
    fn empty_and_partial_json_keep_original_preference_defaults() {
        assert_eq!(
            serde_json::from_str::<Settings>("{}").unwrap(),
            Settings::default()
        );
        let settings: Settings = serde_json::from_str(
            r#"{"preferred_skin_tone":"medium_dark","preferred_gender":"female"}"#,
        )
        .unwrap();
        assert!(settings.enabled);
        assert!(!settings.include_neutral_variant);
        assert_eq!(
            serde_json::to_value(&settings).unwrap()["preferred_skin_tone"],
            "medium_dark"
        );
        assert_eq!(settings.preferred_gender, Gender::Female);
    }

    #[test]
    fn preferences_replace_only_the_shortcode_and_preserve_surrounding_unicode() {
        let s = Settings {
            preferred_skin_tone: SkinTone::MediumDark,
            preferred_gender: Gender::Male,
            ..Settings::default()
        };
        let before = "Привет 🙂 :artist:";
        let after = " — дальше";
        let p = picker_with_settings(before, after, &s).unwrap();
        let prefix: String = before
            .chars()
            .take(before.chars().count() - p.delete_chars)
            .collect();
        assert_eq!(
            format!("{prefix}{}{after}", p.items[0].0),
            "Привет 🙂 👨🏾‍🎨 — дальше"
        );
    }

    #[test]
    fn every_supported_gender_and_skin_combination_stays_valid_and_idempotent() {
        for source in emojis::iter() {
            for gender in [Gender::Neutral, Gender::Female, Gender::Male] {
                let variant = preferred_gender(source, gender);
                assert_eq!(emojis::get(variant.as_str()), Some(variant));
                assert_eq!(
                    preferred_gender(variant, gender),
                    variant,
                    "{} {gender:?}",
                    source.as_str()
                );
                for tone in [
                    SkinTone::Neutral,
                    SkinTone::Light,
                    SkinTone::MediumLight,
                    SkinTone::Medium,
                    SkinTone::MediumDark,
                    SkinTone::Dark,
                ] {
                    let toned = variant.with_skin_tone(tone.unicode()).unwrap_or(variant);
                    assert_eq!(emojis::get(toned.as_str()), Some(toned));
                }
            }
        }
    }

    #[test]
    fn directional_activity_places_the_gender_before_its_direction() {
        let source = emojis::get("🏃‍➡️").unwrap();
        assert_eq!(preferred_gender(source, Gender::Female).as_str(), "🏃‍♀️‍➡️");
        assert_eq!(
            preferred_gender(emojis::get("🏃‍♀️‍➡️").unwrap(), Gender::Male).as_str(),
            "🏃‍♂️‍➡️"
        );
        assert_eq!(
            preferred_gender(emojis::get("🏃‍♀️‍➡️").unwrap(), Gender::Neutral).as_str(),
            "🏃‍➡️"
        );
    }
}
