//! The default example of «Custom AI Instructions»: pre-filled from the system language and region; the texts are
//! WritePilot's own. «Reset to Default» puts [`default_for_locale`] back.

/// English names of languages by their ISO 639 code.
const LANGUAGES: &[(&str, &str)] = &[
    ("ar", "Arabic"),
    ("az", "Azerbaijani"),
    ("be", "Belarusian"),
    ("bg", "Bulgarian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("et", "Estonian"),
    ("fa", "Persian"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hr", "Croatian"),
    ("hu", "Hungarian"),
    ("hy", "Armenian"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ka", "Georgian"),
    ("kk", "Kazakh"),
    ("ko", "Korean"),
    ("lt", "Lithuanian"),
    ("lv", "Latvian"),
    ("ms", "Malay"),
    ("nb", "Norwegian"),
    ("nl", "Dutch"),
    ("no", "Norwegian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sr", "Serbian"),
    ("sv", "Swedish"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("uz", "Uzbek"),
    ("vi", "Vietnamese"),
    ("zh", "Chinese"),
];

/// English names of regions by their ISO 3166 code.
const REGIONS: &[(&str, &str)] = &[
    ("AM", "Armenia"),
    ("AR", "Argentina"),
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("AZ", "Azerbaijan"),
    ("BE", "Belgium"),
    ("BR", "Brazil"),
    ("BY", "Belarus"),
    ("CA", "Canada"),
    ("CH", "Switzerland"),
    ("CN", "China"),
    ("CZ", "Czechia"),
    ("DE", "Germany"),
    ("DK", "Denmark"),
    ("ES", "Spain"),
    ("FI", "Finland"),
    ("FR", "France"),
    ("GB", "the United Kingdom"),
    ("GE", "Georgia"),
    ("GR", "Greece"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IN", "India"),
    ("IT", "Italy"),
    ("JP", "Japan"),
    ("KR", "South Korea"),
    ("KZ", "Kazakhstan"),
    ("MX", "Mexico"),
    ("NL", "the Netherlands"),
    ("NO", "Norway"),
    ("NZ", "New Zealand"),
    ("PL", "Poland"),
    ("PT", "Portugal"),
    ("RO", "Romania"),
    ("RS", "Serbia"),
    ("RU", "Russia"),
    ("SE", "Sweden"),
    ("TR", "Turkey"),
    ("TW", "Taiwan"),
    ("UA", "Ukraine"),
    ("US", "the United States"),
    ("UZ", "Uzbekistan"),
    ("ZA", "South Africa"),
];

const RUSSIAN: &str = "Я пишу в основном по-русски. Пиши естественно и коротко, в моём тоне; без канцелярита.";
const ENGLISH_END: &str = "Keep my tone natural and concise.";

fn lookup(table: &'static [(&str, &str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// Language and region of a BCP 47 tag (`ru-RU`, `en_US`, `zh-Hant-TW`) as the system gives it.
fn parse(tag: &str) -> (Option<&'static str>, Option<&'static str>) {
    let mut parts = tag.trim().split(['-', '_']);
    let lang = parts.next().unwrap_or("").to_ascii_lowercase();
    let language = (lang.len() == 2 || lang.len() == 3).then(|| lookup(LANGUAGES, &lang)).flatten();
    let region = parts.find(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic())).map(str::to_ascii_uppercase);
    (language, region.and_then(|r| lookup(REGIONS, &r)))
}

/// The default example of «Custom AI Instructions» for the system's language tag: Russian for `ru-*`, English
/// otherwise, naming the language and region of the tag; an unknown tag gives the English text without them.
pub fn default_for_locale(tag: &str) -> String {
    match parse(tag) {
        (Some("Russian"), _) => RUSSIAN.to_string(),
        (Some(language), Some(region)) => format!("I write mostly in {language} and live in {region}. {ENGLISH_END}"),
        (Some(language), None) => format!("I write mostly in {language}. {ENGLISH_END}"),
        (None, _) => format!("I write mostly in English. {ENGLISH_END}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_by_system_language() {
        assert_eq!(default_for_locale("ru-RU"), RUSSIAN);
        assert_eq!(default_for_locale("ru_KZ"), RUSSIAN);
        assert_eq!(default_for_locale("en-US"), "I write mostly in English and live in the United States. Keep my tone natural and concise.");
        assert_eq!(default_for_locale("de-DE"), "I write mostly in German and live in Germany. Keep my tone natural and concise.");
        assert_eq!(default_for_locale("zh-Hant-TW"), "I write mostly in Chinese and live in Taiwan. Keep my tone natural and concise.");
        assert_eq!(default_for_locale("fr"), "I write mostly in French. Keep my tone natural and concise.");
        // a region the table does not know: the language alone
        assert_eq!(default_for_locale("es-419"), "I write mostly in Spanish. Keep my tone natural and concise.");
        for junk in ["", "x", "qq-ZZ", "%%%", "english"] {
            assert_eq!(default_for_locale(junk), "I write mostly in English. Keep my tone natural and concise.", "{junk:?}");
        }
    }
}
