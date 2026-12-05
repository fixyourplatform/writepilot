//! Which of the user's writing is recorded for personalization.
//!
//! The system layer gives the [`Recorder`] every snapshot of the focused field it reads, the acceptance of a
//! suggestion, and the moment focus leaves text fields. At most one [`Sample`] comes out of one visit of a field,
//! when the visit ends. A visit ends when the element, the site or the app changes (an acceptance never carries over
//! to another document), when focus leaves, and when the field is emptied: a chat input is cleared when the message
//! is sent, and the next message is another text.
//!
//! Never recorded: recording off (the default), recording off for the app or the site, an excluded app, a password
//! manager, a remote desktop, a code editor or terminal where suggestions do not run, a password field, a search field, a read-only field,
//! a short text (fewer than [`MIN_WORDS`] words or [`MIN_CHARS`] characters, counted after secrets are removed).
//! By default only visits with an accepted suggestion are recorded; «Record text even when you accept no suggestion»
//! records every visit.
//!
//! The text of a sample is the whole text of the field (before and after the caret), cleaned by
//! [`super::secrets::redact`] over the whole text, then cut to its last [`MAX_CHARS`] characters.

use crate::apps::{AppClass, app_key, classify};
use crate::suggest::{EditorArea, Field, Settings};

use super::secrets::redact;

/// A text with fewer words is not recorded («Short texts are never recorded»: searches, short forms).
pub const MIN_WORDS: usize = 6;
/// A text with fewer characters is not recorded.
pub const MIN_CHARS: usize = 30;
/// Most characters of a recorded text: its end is kept.
pub const MAX_CHARS: usize = 2000;

/// A text to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// [`app_key`] of the executable.
    pub app: String,
    pub domain: Option<String>,
    /// [`super::scope`]: the domain if there is one, otherwise the app.
    pub scope: String,
    pub text: String,
    /// A suggestion was accepted during the visit.
    pub accepted: bool,
}

#[derive(Debug, Clone)]
struct Visit {
    key: (String, Option<String>, u64),
    /// Last snapshot that could be read outside a composition.
    last: Option<Field>,
    /// A snapshot was a password, search or read-only field.
    never: bool,
    accepted: bool,
}

/// Decides what of the user's writing is recorded.
#[derive(Debug, Clone, Default)]
pub struct Recorder {
    visit: Option<Visit>,
}

fn key(f: &Field) -> (String, Option<String>, u64) {
    (app_key(&f.app), f.domain.clone(), f.element)
}

fn whole_text(f: &Field) -> String {
    format!("{}{}", f.before, f.after)
}

/// Suggestions run in this field by themselves: recording follows the same places («Record every monitored text»).
fn monitored(f: &Field, settings: &Settings) -> bool {
    // the app's own settings count on its sites too: recording off for the browser covers every site in it
    let app_rule = settings.rule(&f.app, None);
    let rule = settings.rule(&f.app, f.domain.as_deref());
    if f.read_only || app_rule.excluded || rule.excluded || app_rule.recording_disabled || rule.recording_disabled || f.access.elevated {
        return false;
    }
    match classify(&f.app) {
        AppClass::PasswordManager | AppClass::RemoteDesktop => false,
        AppClass::Terminal => f.agent_prompt,
        AppClass::CodeEditor => rule.editor_enabled && (f.editor_area == EditorArea::Chat || rule.complete_in_code_editors),
        AppClass::Normal => true,
    }
}

fn last_chars(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    s.char_indices().nth(count - n).map_or("", |(i, _)| &s[i..])
}

impl Recorder {
    pub fn new() -> Recorder {
        Recorder::default()
    }

    fn finish(visit: Option<Visit>, settings: &Settings) -> Option<Sample> {
        let v = visit?;
        let f = v.last?;
        if !settings.record || v.never || !(v.accepted || settings.record_unaccepted) || !monitored(&f, settings) {
            return None;
        }
        let clean = redact(&whole_text(&f)).text;
        if clean.split_whitespace().count() < MIN_WORDS || clean.trim().chars().count() < MIN_CHARS {
            return None;
        }
        let app = app_key(&f.app);
        Some(Sample {
            scope: super::scope(&f.app, f.domain.as_deref()),
            app,
            domain: f.domain.as_deref().map(super::site).filter(|d| !d.is_empty()),
            text: last_chars(&clean, MAX_CHARS).to_string(),
            accepted: v.accepted,
        })
    }

    /// A snapshot of the focused field. Returns the sample of the visit this snapshot ended, if it gives one.
    pub fn on_field(&mut self, field: &Field, settings: &Settings) -> Option<Sample> {
        let mut out = None;
        if self.visit.as_ref().is_none_or(|v| v.key != key(field)) {
            out = Recorder::finish(self.visit.take(), settings);
            self.visit = Some(Visit { key: key(field), last: None, never: false, accepted: false });
        }
        let v = self.visit.as_mut().expect("a visit was just ensured");
        if field.password || field.search || field.read_only {
            v.never = true;
        }
        if field.readable && !field.read_only && !field.composing {
            let emptied = whole_text(field).trim().is_empty() && v.last.as_ref().is_some_and(|l| !whole_text(l).trim().is_empty());
            if emptied {
                let done = self.visit.replace(Visit { key: key(field), last: None, never: field.password || field.search || field.read_only, accepted: false });
                out = Recorder::finish(done, settings).or(out);
            }
            let v = self.visit.as_mut().expect("a visit exists");
            v.last = Some(field.clone());
        }
        out
    }

    /// A suggestion was accepted in `field` (the field as last read). Returns the sample of a visit this ended.
    pub fn on_accepted(&mut self, field: &Field, settings: &Settings) -> Option<Sample> {
        let out = self.on_field(field, settings);
        if let Some(v) = self.visit.as_mut() {
            v.accepted = true;
        }
        out
    }

    /// Focus left every text field.
    pub fn on_focus_lost(&mut self, settings: &Settings) -> Option<Sample> {
        Recorder::finish(self.visit.take(), settings)
    }

    /// Drops the visit in progress without a sample: called with «Delete All…» and a deletion by app or site, so text
    /// typed before the deletion is not stored after it. The field the caret is in gives nothing until
    /// the visit ends, because it still holds that text; once it is emptied or left, recording goes on.
    pub fn forget(&mut self) {
        if let Some(v) = self.visit.as_mut() {
            v.never = true;
        }
    }
}
