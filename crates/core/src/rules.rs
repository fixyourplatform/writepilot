//! Settings of one application (`.exe`) or one site (domain) and how they apply to a field.
//!
//! [`Rules`] is the whole list in the order the user added it; the settings window and personalization store it as
//! JSON as they see fit (it is `serde`), there is no storage interface of its own. Keys are normalized on the way in:
//! an application by [`app_key`], a site by [`site_key`]; setting a key again replaces its entry in place.
//!
//! How [`Rules::resolve`] applies the entries to a field of application `app` on site `domain`:
//!
//! - the site entry is looked up by the exact host first, then by its parent domains from the bottom up
//!   (`a.b.example.com` → `b.example.com` → `example.com`), and the most exact one is taken; a bare top-level domain
//!   (`com`) is never looked up, and a one-word name (`localhost`) matches only exactly;
//! - the application entry is looked up by `app_key(app)`;
//! - on a site both apply: `excluded`, `tab_disabled`, `recording_disabled` and `improve_compatibility` are "or"
//!   (a ban adds up: a browser turned off is silent on every site); `instructions` are the application's first, then
//!   the site's, joined by a line break, empty ones skipped (appended after the global
//!   instructions); `language` is the site's if set, otherwise the application's; `editor_enabled` and
//!   `complete_in_code_editors` come only from the application (a site is not a code editor).

use serde::{Deserialize, Serialize};

use crate::apps::app_key;

/// Settings of one app or site. Every field has a default, so entries saved before a field existed still read.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRule {
    pub excluded: bool,
    /// None inherits the global default. Legacy `excluded` remains an explicit denial.
    pub completions: Option<bool>,
    /// None inherits the global Tab default; an explicit value is app/site specific.
    pub tab: Option<bool>,
    /// `Tab` does not accept words here; the key above `Tab` still accepts the whole suggestion.
    pub tab_disabled: bool,
    /// Appended after the general instructions.
    pub instructions: String,
    /// Language of the text here, a BCP 47 tag (`ru`, `en-US`); `None` = not set.
    pub language: Option<String>,
    /// Writing here is not recorded for personalization.
    pub recording_disabled: bool,
    /// «Improve Compatibility With This App»: the system layer uses its fallback ways of reading the field
    /// and inserting text here.
    pub improve_compatibility: bool,
    /// A code editor added in settings: suggestions in its side AI chats.
    pub editor_enabled: bool,
    /// «Complete in Code Editors»: also in the main code area.
    pub complete_in_code_editors: bool,
    /// The font family the suggestion is drawn in here, chosen by the user;
    /// `None` = as the field draws.
    pub font: Option<String>,
}

/// What an entry is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleKey {
    /// An application by its executable (normalized by [`app_key`]).
    App(String),
    /// A site by its host name (normalized by [`site_key`]).
    Site(String),
}

impl RuleKey {
    /// The key in its stored form, or `None` if it names no application or site.
    fn normalized(&self) -> Option<RuleKey> {
        match self {
            RuleKey::App(exe) => Some(app_key(exe.trim())).filter(|k| !k.is_empty()).map(RuleKey::App),
            RuleKey::Site(site) => site_key(site).map(RuleKey::Site),
        }
    }
}

/// One stored entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub key: RuleKey,
    pub rule: AppRule,
}

/// Per-app and per-site settings in the order they were added.
///
/// Stored as a JSON array of `{"key": {"App": "chrome"}, "rule": {...}}`; keys read back are normalized again and a
/// later duplicate replaces the earlier one, so a hand-edited file cannot hold two entries for one key.
///
/// The settings file of the first settings window (before this module) held the list as pairs
/// `["chrome", {...}]` and `["mail.google.com", {...}]`, a site told from a program by a dot in the key (the rule that
/// window used; a key ending in `.exe` is a program); such pairs still read and are written back in the form above.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "Vec<Stored>", into = "Vec<Entry>")]
pub struct Rules {
    entries: Vec<Entry>,
}

/// One stored entry as it may be found in a settings file.
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Entry(Entry),
    /// The form of the first settings window: key and settings.
    Pair(String, AppRule),
}

impl From<Stored> for Entry {
    fn from(s: Stored) -> Entry {
        match s {
            Stored::Entry(e) => e,
            Stored::Pair(key, rule) if key.contains('.') && !key.to_ascii_lowercase().ends_with(".exe") => {
                Entry { key: RuleKey::Site(key), rule }
            }
            Stored::Pair(key, rule) => Entry { key: RuleKey::App(key), rule },
        }
    }
}

impl From<Vec<Entry>> for Rules {
    fn from(entries: Vec<Entry>) -> Rules {
        let mut rules = Rules::default();
        for e in entries {
            rules.set(e.key, e.rule);
        }
        rules
    }
}

impl From<Vec<Stored>> for Rules {
    fn from(stored: Vec<Stored>) -> Rules {
        Rules::from(stored.into_iter().map(Entry::from).collect::<Vec<_>>())
    }
}

impl From<Rules> for Vec<Entry> {
    fn from(rules: Rules) -> Vec<Entry> {
        rules.entries
    }
}

impl Rules {
    fn position(&self, key: &RuleKey) -> Option<usize> {
        self.entries.iter().position(|e| e.key == *key)
    }

    /// The entry for `key` (normalized first).
    pub fn get(&self, key: &RuleKey) -> Option<&AppRule> {
        let key = key.normalized()?;
        self.position(&key).map(|i| &self.entries[i].rule)
    }

    /// Stores `rule` under `key`: a new key goes to the end, a known one is replaced where it is. False (nothing
    /// stored) when the key names no application or site.
    pub fn set(&mut self, key: RuleKey, rule: AppRule) -> bool {
        let Some(key) = key.normalized() else { return false };
        match self.position(&key) {
            Some(i) => self.entries[i].rule = rule,
            None => self.entries.push(Entry { key, rule }),
        }
        true
    }

    /// Removes the entry for `key` and returns it.
    pub fn remove(&mut self, key: &RuleKey) -> Option<AppRule> {
        let key = key.normalized()?;
        self.position(&key).map(|i| self.entries.remove(i).rule)
    }

    /// Entries in the order they were added.
    pub fn iter(&self) -> impl Iterator<Item = (&RuleKey, &AppRule)> {
        self.entries.iter().map(|e| (&e.key, &e.rule))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The most exact site entry for `domain`: the host itself, then its parents down to a two-label domain.
    fn site(&self, domain: &str) -> Option<&AppRule> {
        let host = site_key(domain)?;
        let mut candidate = host.as_str();
        loop {
            if let Some(i) = self.position(&RuleKey::Site(candidate.to_string())) {
                return Some(&self.entries[i].rule);
            }
            // the parent must still hold a dot: a bare top-level domain is never looked up
            match candidate.split_once('.') {
                Some((_, parent)) if parent.contains('.') => candidate = parent,
                _ => return None,
            }
        }
    }

    /// Resolve the inherited switches. A denial at either app or site scope wins;
    /// an explicit allowance overrides the global default, never a source guard.
    /// This leaves all other rule fields and protected-source checks unchanged.
    pub fn resolve_with_defaults(
        &self,
        app: &str,
        domain: Option<&str>,
        completions_default: bool,
        tab_default: bool,
    ) -> AppRule {
        let mut resolved = self.merged(app, domain);
        let app_rule = self.get(&RuleKey::App(app.to_string()));
        let site_rule = domain.and_then(|d| self.site(d));
        let enabled = |default: bool, select: fn(&AppRule) -> Option<bool>, denied: fn(&AppRule) -> bool| {
            let value = |r: Option<&AppRule>| r.and_then(|r| if denied(r) { Some(false) } else { select(r) });
            merge_switch(value(app_rule), value(site_rule)).unwrap_or(default)
        };
        resolved.excluded = !enabled(completions_default, |r| r.completions, |r| r.excluded);
        resolved.tab_disabled = !enabled(tab_default, |r| r.tab, |r| r.tab_disabled);
        resolved
    }

    /// Resolve with the original enabled global defaults. Call `resolve_with_defaults`
    /// when the user has changed either global switch.
    pub fn resolve(&self, app: &str, domain: Option<&str>) -> AppRule {
        self.resolve_with_defaults(app, domain, true, true)
    }

    /// Merge the non-global properties of an application and its most exact site.
    fn merged(&self, app: &str, domain: Option<&str>) -> AppRule {
        let app_rule = self.get(&RuleKey::App(app.to_string())).cloned().unwrap_or_default();
        let Some(site) = domain.and_then(|d| self.site(d)) else { return app_rule };
        let instructions = [app_rule.instructions.trim(), site.instructions.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let set = |l: &Option<String>| l.as_ref().filter(|t| !t.trim().is_empty()).cloned();
        AppRule {
            excluded: app_rule.excluded || site.excluded,
            completions: merge_switch(app_rule.completions, site.completions),
            tab: merge_switch(app_rule.tab, site.tab),
            tab_disabled: app_rule.tab_disabled || site.tab_disabled,
            instructions,
            language: set(&site.language).or_else(|| set(&app_rule.language)),
            recording_disabled: app_rule.recording_disabled || site.recording_disabled,
            improve_compatibility: app_rule.improve_compatibility || site.improve_compatibility,
            editor_enabled: app_rule.editor_enabled,
            complete_in_code_editors: app_rule.complete_in_code_editors,
            font: set(&site.font).or_else(|| set(&app_rule.font)),
        }
    }
}

/// A local denial wins over a local allowance; None does not add an override.
fn merge_switch(app: Option<bool>, site: Option<bool>) -> Option<bool> {
    match (app, site) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), _) | (_, Some(true)) => Some(true),
        _ => None,
    }
}

/// The host name of an address or a host name typed by the user: lower case, without scheme, login, port, path,
/// query, fragment, a leading `www.` and a trailing dot. `None` for an empty string and for one with spaces or
/// characters a host name cannot hold (an IPv6 literal is one of those).
pub fn site_key(input: &str) -> Option<String> {
    let s = input.trim();
    if s.chars().any(char::is_whitespace) {
        return None;
    }
    let s = s.split_once("://").map_or(s, |(_, rest)| rest);
    let s = s.split(['/', '?', '#']).next().unwrap_or("");
    let s = s.rsplit_once('@').map_or(s, |(_, host)| host);
    let s = match s.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => s,
    };
    let lower = s.to_lowercase();
    let host = lower.strip_suffix('.').unwrap_or(&lower);
    let host = host.strip_prefix("www.").unwrap_or(host);
    let label_ok = |l: &str| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-');
    if host.is_empty() || !host.split('.').all(label_ok) {
        return None;
    }
    Some(host.to_string())
}

/// English name of the language of a BCP 47 tag by its primary subtag, for the model's instructions; the tag itself
/// for a language not in the list, empty for an empty tag.
pub fn language_name(tag: &str) -> String {
    let tag = tag.trim();
    let primary = tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    let name = match primary.as_str() {
        "ru" => "Russian",
        "en" => "English",
        "de" => "German",
        "fr" => "French",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "uk" => "Ukrainian",
        "pl" => "Polish",
        "nl" => "Dutch",
        "tr" => "Turkish",
        "ja" => "Japanese",
        "zh" => "Chinese",
        "ko" => "Korean",
        "cs" => "Czech",
        "sv" => "Swedish",
        "fi" => "Finnish",
        "da" => "Danish",
        "nb" | "no" => "Norwegian",
        "hy" => "Armenian",
        "kk" => "Kazakh",
        "be" => "Belarusian",
        _ => return tag.to_string(),
    };
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(k: &str) -> RuleKey {
        RuleKey::App(k.into())
    }

    fn site(k: &str) -> RuleKey {
        RuleKey::Site(k.into())
    }

    #[test]
    fn defaults_off_can_be_whitelisted_and_reset_to_inherit() {
        let mut rules: Rules = serde_json::from_str(
            r#"[{"key":{"App":"notepad"},"rule":{"completions":true,"tab":true}}]"#,
        )
        .unwrap();
        assert!(
            rules
                .resolve_with_defaults("other", None, false, false)
                .excluded
        );
        let enabled = rules.resolve_with_defaults("notepad", None, false, false);
        assert!(!enabled.excluded && !enabled.tab_disabled);
        rules.set(app("notepad"), AppRule::default());
        let inherited = rules.resolve_with_defaults("notepad", None, false, false);
        assert!(inherited.excluded && inherited.tab_disabled);
    }

    #[test]
    fn explicit_denials_win_across_app_and_site_and_legacy_json() {
        let rules: Rules = serde_json::from_str(
            r#"[
            {"key":{"App":"chrome"},"rule":{"completions":true,"tab":true}},
            {"key":{"Site":"example.com"},"rule":{"completions":false,"tab":false}},
            {"key":{"Site":"allow.example.com"},"rule":{"completions":true,"tab":true}},
            {"key":{"App":"legacy"},"rule":{"excluded":true,"tab_disabled":true}},
            {"key":{"App":"old"},"rule":{"excluded":false,"tab_disabled":false}}
        ]"#,
        )
        .unwrap();
        let denied = rules.resolve_with_defaults("chrome", Some("example.com"), true, true);
        assert!(denied.excluded && denied.tab_disabled);
        let implicit_defaults = rules.resolve("chrome", Some("example.com"));
        assert!(implicit_defaults.excluded && implicit_defaults.tab_disabled);
        let allowed =
            rules.resolve_with_defaults("chrome", Some("allow.example.com"), false, false);
        assert!(!allowed.excluded && !allowed.tab_disabled);
        let legacy = rules.resolve_with_defaults("legacy", Some("allow.example.com"), true, true);
        assert!(legacy.excluded && legacy.tab_disabled);
        let old = rules.resolve_with_defaults("old", None, true, true);
        assert!(!old.excluded && !old.tab_disabled);
        let inherited = rules.resolve_with_defaults("old", None, false, false);
        assert!(inherited.excluded && inherited.tab_disabled);
    }

    #[test]
    fn site_key_keeps_only_the_host() {
        assert_eq!(site_key("https://www.Mail.Google.com:443/x?y#z").as_deref(), Some("mail.google.com"));
        assert_eq!(site_key("docs.google.com/document/d/1").as_deref(), Some("docs.google.com"));
        assert_eq!(site_key("localhost:3000").as_deref(), Some("localhost"));
        assert_eq!(site_key("user@host.com").as_deref(), Some("host.com"));
        assert_eq!(site_key("https://user:pass@Example.ORG./a").as_deref(), Some("example.org"));
        assert_eq!(site_key("  github.com  ").as_deref(), Some("github.com"));
        assert_eq!(site_key("яндекс.рф").as_deref(), Some("яндекс.рф"));
        assert_eq!(site_key("mail.google.com#inbox").as_deref(), Some("mail.google.com"));
        assert_eq!(site_key(""), None);
        assert_eq!(site_key("a b"), None);
        assert_eq!(site_key("."), None);
        assert_eq!(site_key("https://www./").as_deref(), Some("www"), "a trailing dot goes before the leading www.");
        assert_eq!(site_key("exa_mple.com"), None);
        assert_eq!(site_key("a..b"), None);
        assert_eq!(site_key("https://"), None);
        assert_eq!(site_key("[::1]:8080"), None);
    }

    #[test]
    fn keys_are_normalized_and_set_replaces_in_place() {
        let mut r = Rules::default();
        assert!(r.set(app(r"C:\Program Files\Google\Chrome.EXE"), AppRule { excluded: true, ..AppRule::default() }));
        assert!(r.set(site("https://www.GitHub.com/x"), AppRule { tab_disabled: true, ..AppRule::default() }));
        assert!(r.set(app("Telegram.exe"), AppRule::default()));
        let keys: Vec<_> = r.iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(keys, vec![app("chrome"), site("github.com"), app("telegram")]);
        assert!(r.get(&app("chrome.exe")).unwrap().excluded);
        assert!(r.get(&site("github.com:443")).unwrap().tab_disabled);
        // the same key again replaces the entry where it is
        assert!(r.set(app("CHROME"), AppRule { instructions: "x".into(), ..AppRule::default() }));
        assert_eq!(r.len(), 3);
        let first = r.iter().next().unwrap();
        assert_eq!(first.0, &app("chrome"));
        assert_eq!(first.1, &AppRule { instructions: "x".into(), ..AppRule::default() });
        // a key that names nothing is not stored
        assert!(!r.set(site("a b"), AppRule::default()));
        assert!(!r.set(app("  "), AppRule::default()));
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn remove_takes_the_entry_out() {
        let mut r = Rules::default();
        r.set(app("a.exe"), AppRule { excluded: true, ..AppRule::default() });
        r.set(app("b.exe"), AppRule::default());
        assert_eq!(r.remove(&app("A")), Some(AppRule { excluded: true, ..AppRule::default() }));
        assert_eq!(r.remove(&app("a")), None);
        assert_eq!(r.get(&app("a")), None);
        assert_eq!(r.len(), 1);
        assert!(!r.is_empty());
    }

    #[test]
    fn site_entries_match_parent_domains_but_not_a_top_level_one() {
        let mut r = Rules::default();
        r.set(site("google.com"), AppRule { instructions: "google".into(), ..AppRule::default() });
        assert_eq!(r.resolve("chrome.exe", Some("mail.google.com")).instructions, "google");
        assert_eq!(r.resolve("chrome.exe", Some("https://a.b.mail.google.com/x")).instructions, "google");
        assert_eq!(r.resolve("chrome.exe", Some("notgoogle.com")).instructions, "");
        // the most exact entry wins
        r.set(site("mail.google.com"), AppRule { instructions: "mail".into(), ..AppRule::default() });
        assert_eq!(r.resolve("chrome.exe", Some("x.mail.google.com")).instructions, "mail");
        assert_eq!(r.resolve("chrome.exe", Some("docs.google.com")).instructions, "google");
        // an entry for a bare top-level domain never applies to a site under it
        let mut r = Rules::default();
        r.set(site("com"), AppRule { excluded: true, ..AppRule::default() });
        assert!(!r.resolve("chrome.exe", Some("google.com")).excluded);
        assert!(r.resolve("chrome.exe", Some("com")).excluded, "only by the exact name");
        // a one-word name only exactly
        let mut r = Rules::default();
        r.set(site("localhost"), AppRule { excluded: true, ..AppRule::default() });
        assert!(r.resolve("chrome.exe", Some("http://localhost:3000/")).excluded);
        assert!(!r.resolve("chrome.exe", Some("app.localhost")).excluded);
    }

    #[test]
    fn app_and_site_entries_merge_field_by_field() {
        let mut r = Rules::default();
        r.set(
            app("chrome.exe"),
            AppRule {
                excluded: true,
                instructions: "Browser note.".into(),
                language: Some("en-US".into()),
                improve_compatibility: true,
                editor_enabled: true,
                complete_in_code_editors: true,
                font: Some("SF Pro".into()),
                ..AppRule::default()
            },
        );
        r.set(
            site("mail.example.com"),
            AppRule {
                tab_disabled: true,
                instructions: "  Formal e-mail.  ".into(),
                language: Some("ru".into()),
                recording_disabled: true,
                editor_enabled: false,
                ..AppRule::default()
            },
        );
        let got = r.resolve("Chrome.exe", Some("mail.example.com"));
        assert_eq!(
            got,
            AppRule {
                excluded: true,
                tab_disabled: true,
                instructions: "Browser note.\nFormal e-mail.".into(),
                language: Some("ru".into()),
                recording_disabled: true,
                improve_compatibility: true,
                editor_enabled: true,
                complete_in_code_editors: true,
                font: Some("SF Pro".into()),
                ..AppRule::default()
            }
        );
        // no site entry: the app's as it is
        assert_eq!(r.resolve("chrome.exe", Some("other.org")), r.get(&app("chrome")).unwrap().clone());
        assert_eq!(r.resolve("chrome.exe", None), r.get(&app("chrome")).unwrap().clone());
        // a site without a language takes the app's; empty instructions are skipped
        r.set(site("plain.org"), AppRule { language: Some(" ".into()), ..AppRule::default() });
        let got = r.resolve("chrome.exe", Some("plain.org"));
        assert_eq!(got.language.as_deref(), Some("en-US"));
        assert_eq!(got.instructions, "Browser note.");
        // a site in an app without an entry: the site's own, editor fields off
        let got = r.resolve("firefox.exe", Some("mail.example.com"));
        assert_eq!(got.instructions, "Formal e-mail.");
        assert!(got.tab_disabled && got.recording_disabled && !got.excluded && !got.editor_enabled);
    }

    #[test]
    fn json_round_trip_and_old_entries_read_with_defaults() {
        let mut r = Rules::default();
        r.set(app("notepad"), AppRule { language: Some("de".into()), recording_disabled: true, ..AppRule::default() });
        r.set(site("docs.google.com"), AppRule { improve_compatibility: true, ..AppRule::default() });
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.starts_with(r#"[{"key":{"App":"notepad"},"rule":{"#), "{json}");
        let back: Rules = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);

        let old: AppRule = serde_json::from_str(r#"{"excluded":true}"#).unwrap();
        assert_eq!(old, AppRule { excluded: true, ..AppRule::default() });
        // keys read back are normalized and a duplicate replaces the earlier entry
        let hand: Rules = serde_json::from_str(
            r#"[{"key":{"App":"Chrome.exe"},"rule":{"excluded":true}},
                {"key":{"Site":"https://WWW.github.com/"},"rule":{}},
                {"key":{"App":"chrome"},"rule":{"tab_disabled":true}},
                {"key":{"Site":"not a host"},"rule":{}}]"#,
        )
        .unwrap();
        let entries: Vec<_> = hand.iter().map(|(k, r)| (k.clone(), r.clone())).collect();
        assert_eq!(
            entries,
            vec![
                (app("chrome"), AppRule { tab_disabled: true, ..AppRule::default() }),
                (site("github.com"), AppRule::default())
            ]
        );
    }

    #[test]
    fn pairs_of_the_first_settings_window_read_as_entries() {
        let old: Rules = serde_json::from_str(
            r#"[["winword",{"tab_disabled":true,"instructions":"Formal."}],
                ["mail.google.com",{"excluded":true}],
                ["Code.exe",{"editor_enabled":true,"complete_in_code_editors":true}]]"#,
        )
        .unwrap();
        let entries: Vec<_> = old.iter().map(|(k, r)| (k.clone(), r.clone())).collect();
        assert_eq!(
            entries,
            vec![
                (app("winword"), AppRule { tab_disabled: true, instructions: "Formal.".into(), ..AppRule::default() }),
                (site("mail.google.com"), AppRule { excluded: true, ..AppRule::default() }),
                (app("code"), AppRule { editor_enabled: true, complete_in_code_editors: true, ..AppRule::default() }),
            ]
        );
        // written back in the current form
        let json = serde_json::to_string(&old).unwrap();
        assert!(json.starts_with(r#"[{"key":{"App":"winword"},"rule":{"#), "{json}");
    }

    #[test]
    fn language_names_by_primary_subtag() {
        assert_eq!(language_name("ru"), "Russian");
        assert_eq!(language_name("en-US"), "English");
        assert_eq!(language_name("pt_BR"), "Portuguese");
        assert_eq!(language_name("ZH-Hant-TW"), "Chinese");
        assert_eq!(language_name("nb"), "Norwegian");
        assert_eq!(language_name("no"), "Norwegian");
        assert_eq!(language_name("hy"), "Armenian");
        assert_eq!(language_name("kk"), "Kazakh");
        assert_eq!(language_name("be"), "Belarusian");
        assert_eq!(language_name("eo"), "eo");
        assert_eq!(language_name(" gsw-CH "), "gsw-CH");
        assert_eq!(language_name(""), "");
    }
}
