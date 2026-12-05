//! The typing suggestion as a state machine, without Windows, the model or a clock of its own.
//!
//! The system layer reports what the focused field holds ([`Suggester::on_field`]) — after every key and every
//! [`crate::keys::RECHECK_MS`] while a suggestion or a list is visible ([`Suggester::list_visible`]); the engine reports replies ([`Suggester::on_reply`]);
//! the keyboard hook reports swallowed keys ([`Suggester::on_command`]); a timer calls [`Suggester::tick`] at
//! [`Suggester::next_tick`]. Every
//! call takes the clock reading in milliseconds and returns [`Effect`]s for the caller to carry out; after every call
//! the caller publishes [`Suggester::keys`] to the hook.
//!
//! - The suggestion shortens by the text the field actually accepted, not by the key pressed: with an input
//!   method, dead keys or autocorrect a key press is not yet a letter. If the field holds anything other than the old
//!   text plus letters of the suggestion, the suggestion is dropped and a new one is requested.
//! - While text is being composed, or the field state is unknown, no suggestion key is swallowed and nothing is shown.
//! - A reply to an older request (another field, older text) is dropped: only the latest request is current.
//! - Requests are tickets of this machine; the caller maps them to the engine's request numbers.
//!
//! - A typo in the word being typed ([`crate::typo`]) and the emoji picker after a colon
//!   ([`crate::emoji`]) hold the suggestion back and are offered instead: `Tab` (or the key above `Tab`) replaces
//!   the text before the caret ([`Effect::Replace`]), `Esc` dismisses the offer for that word in that place.
//! - Labs ([`crate::labs`]): Word Alternatives after a pause with a suggestion visible (off by
//!   default) and Synonyms of a selection that stayed put; both also by an assigned key. A digit chooses an item, any
//!   change of the field, the selection or the suggestion hides the list and cancels its request.
//! - Word Alternatives come as the suggestion strip: places 0 (Rewrite),
//!   1 (the typed word, with a typo fix only), 2 (what `Tab` takes), 3 (another word or the second fix) and 4 (an emoji
//!   for the word's meaning, [`crate::emoji_meaning`]); the digits `0`–`4` and a click choose a place.

#[path = "suggest_resume.rs"]
mod resume;
pub use resume::SuspendedSuggestion;

use std::sync::Arc;

use crate::apps::{AppClass, app_key, classify};
use crate::emoji::{self, Picker};
use crate::emoji_meaning;
use crate::keys::{Bindings, Chord, Command, KeySnapshot, NO_MODS, Offered, Pick, RewriteKey, RewritePass, SCAN_TAB, STALE_MS, SwapOffer, digit_key};
use crate::labs::{self, Labs, ShowMode, SynonymsRequest};
use crate::personal::{self, profile::Strength, profile::Writing};
use crate::power::{self, BatterySettings};
use crate::prompt::{self, CompletionLength, Context, SuggestPrompt};
use crate::protocol::{Alternative, WorkerMsg};
use crate::rules::{Rules, language_name};
use crate::typo::{self, Speller, Typo};
use serde::{Deserialize, Serialize};

/// `Esc` pauses suggestions in the field for this long («they resume on their own after a few seconds»).
pub const ESC_PAUSE_MS: u64 = 5_000;
/// «Temporarily toggle completions in the current app»: «for a few minutes».
pub const APP_TOGGLE_MS: u64 = 5 * 60_000;
/// In a field with fewer words than this (text before and after the caret together) no suggestion is offered by itself.
pub const MIN_WORDS: usize = 2;

/// What `Esc` does with a visible suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EscMode {
    /// Dismiss and pause in this field for [`ESC_PAUSE_MS`] or until typing goes on.
    #[default]
    Pause,
    /// Dismiss and turn suggestions off in this app until another app is active.
    OffInApp,
    /// Leave `Esc` alone.
    Ignore,
}

pub use crate::rules::AppRule;

/// General → Autocorrect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Autocorrect {
    /// «Show suggested fixes».
    pub show_fixes: bool,
    /// «Don't show completions when typo suspected».
    pub hold_back: bool,
}

impl Default for Autocorrect {
    fn default() -> Autocorrect {
        Autocorrect { show_fixes: true, hold_back: true }
    }
}

/// The suggestion settings; in the settings file under `suggest` (`crate::settings`). A field missing from the file
/// takes its default, so a file of an older version reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub bindings: Bindings,
    /// Completions are enabled in apps without an explicit override (default-off is a whitelist).
    pub enabled_by_default: bool,
    pub emoji: crate::emoji::Settings,
    /// `Tab` accepts words (off = off everywhere; the key above `Tab` stays).
    pub tab_enabled: bool,
    /// «Include trailing space after single-word completions».
    pub trailing_space: bool,
    /// «Complete inside existing text».
    pub complete_inside: bool,
    pub length: CompletionLength,
    pub esc_mode: EscMode,
    /// «Custom AI Instructions».
    pub instructions: String,
    /// Per-app and per-site settings.
    pub rules: Rules,
    /// «Record your writing for personalization»: off by default.
    pub record: bool,
    /// «Record text even when you accept no suggestion»: off by default, so only field visits with an
    /// accepted suggestion are recorded.
    pub record_unaccepted: bool,
    /// «Personalize word choice».
    pub personalize: Strength,
    /// «Use the writing profile in Rewrite»: off by default, also in a file without the field. Off, no
    /// Rewrite action gets the profile; on, the editing actions get it as before. The suggestions take the profile
    /// either way.
    pub rewrite_profile: bool,
    pub autocorrect: Autocorrect,
    /// Labs: Word Alternatives and Synonyms.
    pub labs: Labs,
    /// «Battery Settings».
    pub battery: BatterySettings,
    /// The suggestion, its panel, the lists and the field icon stay out of screenshots and screen recordings:
    /// on by default.
    pub hide_from_capture: bool,
    /// A quick second `Space` after a word types «. » in place of the first: on by default.
    pub double_space_period: bool,
    /// «Show the icon at the field»: on by default; off, the icon is not drawn at any field.
    pub show_field_icon: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            bindings: Bindings::default(),
            enabled_by_default: true,
            emoji: crate::emoji::Settings::default(),
            tab_enabled: true,
            trailing_space: false,
            complete_inside: false,
            length: CompletionLength::Medium,
            esc_mode: EscMode::Pause,
            instructions: String::new(),
            rules: Rules::default(),
            record: false,
            record_unaccepted: false,
            personalize: Strength::Medium,
            rewrite_profile: false,
            autocorrect: Autocorrect::default(),
            labs: Labs::default(),
            battery: BatterySettings::default(),
            hide_from_capture: true,
            double_space_period: true,
            show_field_icon: true,
        }
    }
}

impl Settings {
    /// The settings of the app and of the site the field is on, merged ([`Rules::resolve`]).
    pub fn rule(&self, app: &str, domain: Option<&str>) -> AppRule {
        self.rules.resolve_with_defaults(app, domain, self.enabled_by_default, self.tab_enabled)
    }
}

/// Part of a code editor the caret is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorArea {
    #[default]
    Unknown,
    Main,
    Chat,
}

/// What is confirmed for Rewrite in the focused field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RewriteAccess {
    /// The selected text can be read.
    pub selection: bool,
    /// The selection can be set back.
    pub restore_selection: bool,
    /// Inserting text is allowed.
    pub replace: bool,
    /// The app runs with higher rights than WritePilot.
    pub elevated: bool,
}

/// Identity of a field: app, site, element.
type FieldKey = (String, Option<String>, u64);

/// The focused field as the system layer read it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Field {
    /// Executable of the app.
    pub app: String,
    /// Site of a browser field.
    pub domain: Option<String>,
    /// Identity of the field inside the app.
    pub element: u64,
    /// The text is readable, but the system layer found no safe way to edit this element.
    pub read_only: bool,
    /// Short UI Automation element label; never the text surrounding the caret.
    pub element_name: String,
    /// Short UI Automation class name.
    pub class_name: String,
    /// UI Automation provider framework; rendering capabilities follow the
    /// provider, independently of the application's executable name.
    pub framework_id: String,
    /// Short UI Automation AutomationId.
    pub automation_id: String,
    /// Text and caret are readable; false when the state is unknown or only the caret position is known.
    pub readable: bool,
    pub password: bool,
    /// An input method, a dead key or another composition is in progress.
    pub composing: bool,
    /// `Some(true)` for a one-line field; `None` if the field does not say.
    pub single_line: Option<bool>,
    pub search: bool,
    /// A terminal field recognized as an AI agent's prompt by [`crate::agent::detect`]; `before` and `after` then hold
    /// the text of the agent's prompt, not the whole screen.
    pub agent_prompt: bool,
    pub editor_area: EditorArea,
    pub before: String,
    pub after: String,
    pub has_selection: bool,
    /// The selected text (`before` and `after` are the text around it); empty when unknown or nothing is selected.
    pub selected: String,
    pub access: RewriteAccess,
}

impl Field {
    /// A readable multi-line field with an empty selection.
    pub fn text(app: &str, element: u64, before: &str, after: &str) -> Field {
        Field {
            app: app.to_string(),
            element,
            readable: true,
            single_line: Some(false),
            before: before.to_string(),
            after: after.to_string(),
            ..Field::default()
        }
    }

    fn key(&self) -> FieldKey {
        (app_key(&self.app), self.domain.clone(), self.element)
    }
}

/// Why there is no suggestion: shown on the diagnostics screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Silence {
    NoAccess,
    Password,
    Excluded,
    /// Remote desktops and virtual machines.
    Unsupported,
    /// A code editor not added in settings.
    CodeEditorOff,
    /// The main code area of an added editor without «Complete in Code Editors».
    CodeArea,
    GlobalOff,
    /// Off in this app: for a few minutes or until the app changes.
    AppOff,
    Composing,
    Selection,
    EscPause,
    /// A terminal outside an AI agent's prompt: only by the force key.
    Terminal,
    SmallField,
    FewWords,
    /// Text after the caret without «Complete inside existing text».
    MidText,
    /// Text after the caret, and nothing typed at this place since the caret came here.
    NotTypedHere,
    /// The word being typed looks like a typo.
    Typo,
    /// The emoji picker is open.
    Emoji,
    /// The Rewrite window is open (`Ctrl+D` until it closes): `Enter` and `Tab` are its keys, and no
    /// hint is drawn over it.
    Rewrite,
    /// On battery with «Show completions only when I ask»: only by the force key.
    Battery,
    /// There is a suggestion, but the field tells neither where its caret nor where it itself is: nothing can be
    /// drawn, so nothing is offered to the keys.
    CaretUnknown,
}

impl Silence {
    pub fn label_ru(self) -> &'static str {
        match self {
            Silence::NoAccess => "нет доступа",
            Silence::Password => "поле пароля",
            Silence::Excluded => "исключено",
            Silence::Unsupported => "удалённый рабочий стол не поддерживается",
            Silence::CodeEditorOff => "редактор кода выключен",
            Silence::CodeArea => "основная область редактора кода",
            Silence::GlobalOff => "выключено везде",
            Silence::AppOff => "выключено в приложении",
            Silence::Composing => "составной ввод",
            Silence::Selection => "выделен текст",
            Silence::EscPause => "пауза по Esc",
            Silence::Terminal => "терминал: только по принудительной клавише",
            Silence::SmallField => "маленькое поле",
            Silence::FewWords => "мало слов в поле",
            Silence::MidText => "середина текста",
            Silence::NotTypedHere => "середина текста: здесь ещё не печатали",
            Silence::Typo => "подозрение на опечатку",
            Silence::Emoji => "подбор эмодзи",
            Silence::Rewrite => "открыт Rewrite",
            Silence::Battery => "на батарее: только по запросу",
            Silence::CaretUnknown => "положение каретки неизвестно",
        }
    }

    pub fn label_en(self) -> &'static str {
        match self {
            Silence::NoAccess => "no access",
            Silence::Password => "password field",
            Silence::Excluded => "excluded",
            Silence::Unsupported => "remote desktop is not supported",
            Silence::CodeEditorOff => "code editor is off",
            Silence::CodeArea => "main code area",
            Silence::GlobalOff => "off everywhere",
            Silence::AppOff => "off in this app",
            Silence::Composing => "composing input",
            Silence::Selection => "text selected",
            Silence::EscPause => "paused by Esc",
            Silence::Terminal => "terminal: force key only",
            Silence::SmallField => "small field",
            Silence::FewWords => "too few words",
            Silence::MidText => "inside existing text",
            Silence::NotTypedHere => "inside existing text: nothing typed here yet",
            Silence::Typo => "typo suspected",
            Silence::Emoji => "emoji picker",
            Silence::Rewrite => "Rewrite is open",
            Silence::Battery => "on battery: on request only",
            Silence::CaretUnknown => "caret position unknown",
        }
    }
}

/// Why a visible suggestion was hidden: states only, never text, for the application log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HideReason {
    /// The typed text no longer continues the suggestion.
    TextChanged,
    /// No document text remains; even a fading previous suggestion must disappear immediately.
    EmptyField,
    /// The caret moved within the same text (a click, arrows).
    CaretMoved,
    /// The field did not take the accepted words.
    Unconfirmed,
    /// The field is composing (IME), unreadable or read-only.
    NotEditable,
    /// Everything shown was typed or accepted and nothing more is coming.
    UsedUp,
    /// The rest of the suggestion is only spaces.
    NothingLeft,
    /// The model's answer copies the text around the caret.
    Copy,
    /// The finished answer failed the checks (markup, repeats, cycles).
    Rejected,
    /// The model's answer no longer starts with what was already accepted.
    Diverged,
    /// Accepted to the end.
    Accepted,
    /// `Esc`.
    Dismissed,
    /// Another field got the focus.
    OtherField,
    /// The focus left every text field.
    FocusLost,
    /// Settings, battery mode or deleted texts changed what the suggestion is made with.
    Settings,
    /// The force key, the per-app toggle or a Labs list item.
    Command,
    /// The window could not draw it (no caret or field rectangle).
    CannotDraw,
    /// The field's window moves or is minimized.
    WindowMoving,
    /// The field's text scrolled under the caret.
    FieldScrolled,
}

/// What the caller does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Ask the engine for a suggestion of at most `max_words` words; replies come back under `ticket`.
    Request { ticket: u64, prompt: SuggestPrompt, max_words: u32 },
    Cancel { ticket: u64 },
    /// Show this text as the suggestion (replaces what is shown).
    Show { text: String },
    /// Hide the suggestion; the reason goes to the log of short-lived suggestions.
    Hide(HideReason),
    /// Type this text into the field (marked as WritePilot's own input).
    Insert { text: String },
    /// Send this key to the application: a swallowed key turned out to have nothing to act on.
    SendKey(Chord),
    /// `Ctrl+D`: start Rewrite in the focused field.
    StartRewrite,
    /// Show the fix of the word being typed in the line, the way a suggestion is shown: `typed` (the word and what
    /// follows it) becomes `fix` on `Tab`.
    ShowFix { typed: String, fix: String },
    HideFix,
    /// Delete `delete` characters (Unicode scalar values) before the caret and `after` right after it, and type `text`
    /// (WritePilot's own input); `after` is the rest of a misspelled word the caret stands in.
    Replace { delete: usize, after: usize, text: String },
    /// Show a list near the caret or the selection (replaces a shown list); drawn by the list window.
    ShowList(List),
    HideList,
    /// Ask the engine for `count` next-word alternatives at the end of `typed` after the field's `stable` start
    /// (`ClientMsg::Alts`; the two travel apart, as in [`Effect::Request`], so the engine cuts only the typed text);
    /// the reply comes back as [`Reply::Alts`] under `ticket`.
    RequestAlts { ticket: u64, stable: String, typed: String, count: u32 },
    /// Ask the engine to score `words` at the end of `typed` after the field's `stable` start (`ClientMsg::Score`):
    /// the misspelled word first, then its candidates; the reply comes back as [`Reply::Scores`].
    RequestScore { ticket: u64, stable: String, typed: String, words: Vec<String> },
    /// Ask the local model for synonyms of the selection (`ClientMsg::Rewrite`); the text comes back as
    /// [`Reply::Done`] under `ticket`.
    RequestSynonyms { ticket: u64, request: SynonymsRequest },
    /// Put `text` in place of the selection (WritePilot's own input).
    ReplaceSelection { text: String },
    /// `Enter` in the open Rewrite window: the variant replaces the text.
    AcceptRewrite,
    /// A key for the open Rewrite window itself: `Tab` and `Shift+Tab` step through its actions, `Esc`
    /// goes back from the options of Style or Translate or closes the window (the window decides), a digit starts its
    /// action.
    RewriteKey(RewriteWindowKey),
    /// `Esc` in the open Rewrite window, or the focus left the field `Ctrl+D` was pressed in: the window closes, the
    /// text stays.
    CancelRewrite,
    /// The field now holds `text` WritePilot typed by an [`Effect::Insert`] (an accepted suggestion or a Word
    /// Alternative): what Statistics counts. Nothing for the caller to carry out.
    Completed { text: String },
}

/// A key the open Rewrite window acts on itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteWindowKey {
    Next,
    Previous,
    /// `Esc`: the window goes back from the options of Style or Translate to the actions, or closes.
    Escape,
    /// `1` Translate, `2` Improve, `3` Fix.
    Digit(u8),
}

/// What a list window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// The emoji picker after a colon.
    Emoji,
    /// Labs «Word Alternatives» as the suggestion strip: one row of places 0–4, each item's
    /// label its place number.
    Strip,
    /// Labs «Synonyms» of the selected word.
    Synonyms,
}

/// One line of a list: what it inserts and how it is labelled (the emoji's short name, a number, a hint).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub text: String,
    pub label: String,
    /// The WritePilot mark in place of a text: place 0 of the strip, Rewrite.
    pub mark: bool,
    /// The text is an emoji drawn in colour: place 4 of the strip, the emoji of the word's meaning.
    pub emoji: bool,
}

/// Where a list window is placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Caret,
    Selection,
}

/// A list for the list window to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    pub kind: ListKind,
    pub items: Vec<ListItem>,
    /// Items are numbered and chosen by their number.
    pub numbered: bool,
    /// The marked item: the one `Tab` takes.
    pub selected: Option<usize>,
    pub anchor: Anchor,
    /// Which show of a Labs list this is (its request's ticket, as `Command::Pick::lineage`): a click names it, and
    /// a click on a list already replaced chooses nothing; 0 for the emoji picker, which takes no clicks.
    pub ticket: u64,
}

/// A reply of the engine to a suggestion, alternatives or synonyms request.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// The suggestion so far (one more word finished).
    Word { ticket: u64, text: String },
    Done { ticket: u64, text: String },
    /// Superseded, cancelled or failed: nothing comes for this ticket any more.
    Ended { ticket: u64 },
    /// Next-word alternatives, most likely first.
    Alts { ticket: u64, words: Vec<Alternative> },
    /// Log probabilities of the words of a [`Effect::RequestScore`], in its order.
    Scores { ticket: u64, logprobs: Vec<f64> },
}

impl Reply {
    /// The reply carried by a worker message, with the engine's request number in place of the ticket.
    pub fn from_worker(msg: &WorkerMsg) -> Option<Reply> {
        match msg {
            WorkerMsg::Word { id, text } => Some(Reply::Word { ticket: *id, text: text.clone() }),
            WorkerMsg::Done { id, text } => Some(Reply::Done { ticket: *id, text: text.clone() }),
            WorkerMsg::Alts { id, words } => Some(Reply::Alts { ticket: *id, words: words.clone() }),
            WorkerMsg::Scores { id, logprobs } => Some(Reply::Scores { ticket: *id, logprobs: logprobs.clone() }),
            WorkerMsg::Superseded { id } | WorkerMsg::Cancelled { id } | WorkerMsg::Error { id: Some(id), .. } => {
                Some(Reply::Ended { ticket: *id })
            }
            _ => None,
        }
    }
}

/// The current suggestion: `full` is the model's continuation; `consumed` bytes of it are in the field, `claimed`
/// bytes are in the field or being inserted.
#[derive(Debug, Clone)]
struct Shown {
    lineage: u64,
    full: String,
    consumed: usize,
    claimed: usize,
    /// A space after the last word is being inserted (trailing-space option).
    pending_space: bool,
    /// The model finished this suggestion.
    done: bool,
    /// A cancelled stream preserved as a finite visible snapshot; distinct from model Done.
    closed_snapshot: bool,
    /// Shown on screen (hidden while composing).
    visible: bool,
    /// When the last accepted part was sent for insertion.
    claimed_at: u64,
}

impl Shown {
    fn rest(&self) -> &str {
        &self.full[self.claimed..]
    }

    fn used_up(&self) -> bool {
        self.full[self.consumed..].trim().is_empty() && !self.pending_space
    }

    /// The field gained `appended` after the text the suggestion was made for: true if it is the suggestion's own
    /// letters (typed or inserted), which then count as consumed.
    fn advance(&mut self, appended: &str) -> bool {
        let rest = &self.full[self.consumed..];
        if rest.starts_with(appended) {
            self.consumed += appended.len();
            self.claimed = self.claimed.max(self.consumed);
            return true;
        }
        if self.pending_space && appended.strip_suffix(' ') == Some(rest) {
            self.consumed = self.full.len();
            self.claimed = self.consumed;
            self.pending_space = false;
            return true;
        }
        false
    }

    /// The text before the caret the suggestion was made for, given the text before the caret now (`base`, which ends
    /// with the consumed part); `None` while accepted words are still being typed.
    fn origin<'a>(&self, base: &'a str) -> Option<&'a str> {
        (self.claimed == self.consumed && !self.pending_space && base.ends_with(&self.full[..self.consumed]))
            .then(|| &base[..base.len() - self.consumed])
    }

    /// The field holds `before` = `origin` + the suggestion's first letters ending at a word's edge (none, or up to a
    /// space), and something of it is left: those letters count as consumed again. False otherwise,
    /// the suggestion unchanged: a word erased half-way is not finished by the rest of the suggestion.
    fn rewind(&mut self, origin: &str, before: &str) -> bool {
        let Some(typed) = before.strip_prefix(origin) else { return false };
        if !self.full.starts_with(typed) || self.full[typed.len()..].trim().is_empty() {
            return false;
        }
        let rest = &self.full[typed.len()..];
        let at_edge = typed.is_empty() || typed.ends_with(char::is_whitespace) || rest.starts_with(char::is_whitespace);
        if !at_edge {
            return false;
        }
        self.consumed = typed.len();
        self.claimed = self.consumed;
        true
    }
}

#[derive(Debug, Clone)]
struct Current {
    field: Field,
    /// Text before the caret the suggestion state refers to (the last one read outside a composition).
    base: String,
    /// Index of the first character of `base` in the field's text as it was first read: the field reader gives a
    /// window that slides on in a long document, and the cut of the request is counted from here so that it stays
    /// put ([`prompt::before_window_at`]).
    origin: usize,
    /// Context frozen when the field was entered.
    ctx: Context,
    stable: String,
    forced: bool,
    /// Text before the caret of the last request: the periodic re-read of an unchanged field asks again only once.
    asked_for: Option<String>,
    /// The screen text of this field came ([`Suggester::on_screen`]).
    screen_set: bool,
    /// The clipboard text of this field came ([`Suggester::on_clipboard`]).
    clipboard_set: bool,
    /// The user has just typed at this place:
    /// set when the text before the caret grew with the text after it unchanged; kept while the text is edited at the
    /// caret (Backspace, Delete); cleared when the field is entered and when the caret goes elsewhere (a click, an
    /// arrow). With text after the caret on its line a suggestion comes only while it is set.
    typed_here: bool,
}

/// A context part that arrives after the field was entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Late {
    Screen,
    Clipboard,
}

/// A typo or an open emoji picker in the field text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    Typo(Typo),
    Emoji(Picker),
}

impl Found {
    /// Characters before the caret an applied offer replaces.
    fn delete(&self) -> usize {
        match self {
            Found::Typo(t) => t.delete_chars,
            Found::Emoji(p) => p.delete_chars,
        }
    }

    /// Where the offer's word starts in `before` and the word, to remember a dismissal: a typo keeps its whole word, so
    /// a caret moved inside it does not bring the dismissed fix back.
    fn key(&self, before: &str) -> (usize, String) {
        let (start, word) = word_key(before, self.delete());
        match self {
            Found::Typo(t) => (start, t.typed.trim_end_matches(|c: char| !c.is_alphanumeric()).to_string()),
            Found::Emoji(_) => (start, word),
        }
    }
}

/// [`Found`] for the field text it was computed for.
#[derive(Debug, Clone)]
struct Check {
    before: String,
    after: String,
    found: Option<Found>,
    score: Score,
    /// The field and the prompt start the score was asked under: another field or start asks again.
    scored_for: Option<(FieldKey, String)>,
}

/// The model's scoring of a typo's candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Score {
    /// Not asked yet (or nothing to score).
    #[default]
    Unasked,
    /// Asked under `ticket`; the dictionary's fix is offered if no answer came by `deadline`.
    Pending { ticket: u64, deadline: u64 },
    /// Answered, timed out or failed: the typo holds the fix to offer.
    Settled,
}

/// How long a typo fix waits for the model's scores before the dictionary's own fix is offered (ms).
pub const SCORE_TIMEOUT_MS: u64 = 400;

/// The typo fix or emoji on offer.
#[derive(Debug, Clone)]
struct Offer {
    lineage: u64,
    delete: usize,
    /// Characters after the caret the offer replaces ([`Effect::Replace`]).
    after: usize,
    text: String,
    /// [`Effect::ShowFix`] or [`Effect::ShowList`].
    show: Effect,
}

impl Offer {
    fn hide(&self) -> Effect {
        match self.show {
            Effect::ShowFix { .. } => Effect::HideFix,
            _ => Effect::HideList,
        }
    }
}

/// A Labs list on screen or being asked for.
#[derive(Debug, Clone)]
struct Lab {
    kind: ListKind,
    /// Ticket of the request; also the list's number for the digit keys.
    ticket: u64,
    /// The field as it was when the list was asked for: any change makes the list stale.
    key: FieldKey,
    before: String,
    after: String,
    selected: String,
    /// The suggestion the alternatives belong to: the list goes when it is no longer visible.
    with: Option<u64>,
    /// What each number puts in place of the selection (synonyms) or each place of the strip does; `None` while
    /// waiting.
    items: Option<Vec<Choice>>,
}

/// One item of a Labs list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Choice {
    /// A synonym: it takes the place of the selection.
    Selection(String),
    /// Place `n` of the suggestion strip.
    Place(u8, Place),
}

/// What choosing a place of the suggestion strip does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// 0: Rewrite of the sentence at the caret, as `Ctrl+D` without a selection.
    Rewrite,
    /// 1: the typed word stays: its fix goes and is not offered again for it in this place, as by `Esc`.
    Keep,
    /// 2 without a typo: what `Tab` takes, bytes `from..to` of suggestion `lineage`, with a space after it if `space`.
    Word { lineage: u64, from: usize, to: usize, space: bool },
    /// 2 and 3 with a typo: `text` (a fix with what followed the word) in place of `delete` characters before the caret
    /// and `after` right after it (the rest of a misspelled word under the caret).
    Fix { delete: usize, after: usize, text: String },
    /// 3 without a typo (the rest of another word) and 4 (an emoji): `text` typed at the caret.
    Type(String),
}

/// The word of a typed or fixed text without what follows it («приьвет » → «приьвет»).
fn bare_word(text: &str) -> &str {
    text.trim_end_matches(|c: char| !c.is_alphanumeric())
}

/// The letters at the end of `text`, after the last character that is not a letter.
fn last_letters(text: &str) -> &str {
    let start = text.char_indices().rev().take_while(|(_, c)| c.is_alphabetic()).last().map_or(text.len(), |(i, _)| i);
    &text[start..]
}

/// Where the last `delete` characters of `before` start (byte offset) and the word they hold, without what follows it.
fn word_key(before: &str, delete: usize) -> (usize, String) {
    let start = before.char_indices().rev().nth(delete.saturating_sub(1)).map_or(0, |(i, _)| i);
    (start, before[start..].trim_end_matches(|c: char| !c.is_alphanumeric()).to_string())
}

/// Silences that still let a typo fix or the emoji picker be offered; on battery «only when I ask» limits the
/// model's suggestions, not these.
fn swap_allowed(s: Option<Silence>) -> bool {
    matches!(s, None | Some(Silence::FewWords | Silence::MidText | Silence::Typo | Silence::Emoji | Silence::Battery))
}

/// Byte offsets where `Tab` stops in `full` from `from` on: a word is leading spaces plus a run of non-space
/// characters; with the trailing-space option one following space joins the word, and a space is added after the
/// last word.
fn word_ends(full: &str, from: usize, trailing_space: bool) -> Vec<(usize, bool)> {
    let mut out = Vec::new();
    let mut i = from;
    while i < full.len() {
        let rest = &full[i..];
        let lead = rest.len() - rest.trim_start().len();
        if lead == rest.len() {
            break;
        }
        let word = rest[lead..].find(char::is_whitespace).unwrap_or(rest.len() - lead);
        let mut end = i + lead + word;
        let mut space = false;
        if trailing_space {
            if full[end..].starts_with(' ') {
                end += 1;
            } else if end == full.len() {
                space = true;
            }
        }
        out.push((end, space));
        i = end;
    }
    out
}

/// The first line after the caret holds text: the caret stands inside the text, not at its end.
pub fn mid_text(after: &str) -> bool {
    !after.split(['\n', '\r']).next().unwrap_or("").trim().is_empty()
}

/// Blank lines between the caret's line and the next line that holds the field's own text, counted in `after` (the
/// text after the caret); `None` when no text follows on the lines below the caret's. A hint wrapped past the caret's
/// line never reaches that text: the window cannot move it aside and would cover it.
pub fn free_lines_below(after: &str) -> Option<u32> {
    let after = after.replace("\r\n", "\n");
    let mut free = 0u32;
    for line in after.split(['\n', '\r']).skip(1) {
        if !line.trim().is_empty() {
            return Some(free);
        }
        free = free.saturating_add(1);
    }
    None
}

/// Where the suggestion is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Grey text in the line right after the caret, in the field's font.
    Inline,
    /// The compact window above the field.
    Mirror,
}

pub use crate::screen::Rect;

/// What the field tells about its geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Geometry {
    pub caret: Option<Rect>,
    /// The field's font and size are known.
    pub font_known: bool,
    /// Right edge of the field's text area.
    pub field_right: Option<i32>,
}

/// In the line if the caret and the font are known, the field's right edge is known and no text follows the caret on
/// its line (the window cannot move foreign text aside and would cover it); otherwise the mirror window. A suggestion
/// longer than the rest of the line is still in the line: the window wraps it like the field's own text. The mirror window is the fallback, not a mode to choose.
pub fn placement(g: &Geometry, after: &str) -> Placement {
    match (g.caret, g.font_known, g.field_right) {
        (Some(_), true, Some(_)) if !mid_text(after) => Placement::Inline,
        _ => Placement::Mirror,
    }
}

/// The suggestion state machine.
#[derive(Debug, Clone, Default)]
pub struct Suggester {
    settings: Settings,
    /// Latest context from the context sources; taken over when a field is entered.
    context: Context,
    cur: Option<Current>,
    shown: Option<Shown>,
    request: Option<u64>,
    next_ticket: u64,
    validated_at: u64,
    silence: Option<Silence>,
    /// Esc pause: field key and end.
    paused: Option<(FieldKey, u64)>,
    /// Esc mode «off until the app changes»: the app.
    off_in_app: Option<String>,
    /// Temporary toggle: app and end of the off period.
    toggled_off: Vec<(String, u64)>,
    global_off: bool,
    /// Stored texts the profile is built from.
    writing: Vec<Writing>,
    /// The store's generation of the last deletion seen: texts read at an older one may hold deleted text.
    deleted_generation: i64,
    /// Without it typos are not checked; the emoji picker works without it.
    speller: Option<Arc<Speller>>,
    spellcheck_words: crate::spelling::Words,
    check: Option<Check>,
    /// The engine can score a typo's candidates (it is ready); without it the dictionary's fix is offered at once.
    model_scoring: bool,
    /// A scoring request of a check that was replaced: cancelled at the next [`Suggester::sync_offer`].
    stale_score: Option<u64>,
    offer: Option<Offer>,
    /// The word whose offer was dismissed or applied: field, byte offset where it starts, the word.
    dismissed: Option<(FieldKey, usize, String)>,
    swap_seq: u64,
    lab: Option<Lab>,
    /// When the field (text, selection, state) last changed: the start of the current pause.
    changed_at: u64,
    /// The pause (its `changed_at`) Word Alternatives or Synonyms were already asked for: one request per pause.
    alts_pause: Option<u64>,
    syn_pause: Option<u64>,
    /// A Rewrite started by `Ctrl+D` is running (until [`Suggester::rewrite_finished`]).
    rewriting: bool,
    /// The field `Ctrl+D` was pressed in: the Rewrite window's keys are taken only while the focus is there, and the
    /// Rewrite closes when the focus goes to another field or application.
    rewrite_field: Option<FieldKey>,
    /// WritePilot's own executables ([`Suggester::add_own_app`]): the focus in one of their windows does not close a
    /// Rewrite.
    own_apps: Vec<String>,
    /// The window could not draw the visible suggestion (the fix of a typo): it is not offered to the keys
    /// ([`Suggester::set_suggestion_drawn`], [`Suggester::set_fix_drawn`]).
    suggestion_undrawn: bool,
    fix_undrawn: bool,
    /// The last [`Effect::ShowList`] could not be drawn: its digits and the emoji it offers are not given to the keys.
    list_undrawn: bool,
    /// The number of the last strip shown: a digit swallowed for it after it went is given back as that place's key.
    last_strip: Option<u64>,
    /// The key whose command made the last [`Effect::Insert`]: given back to the application when the text could not
    /// be typed into the same field ([`Suggester::on_insert_failed`]).
    insert_key: Option<Chord>,
    /// The user is typing in the Rewrite window's instruction field: `Enter`, `Tab` and `Esc` are the window's.
    rewrite_window_focused: bool,
    /// Text typed by [`Effect::Insert`] not yet seen in the field: what `before` should start with, and the text.
    inserted: Vec<(String, String)>,
    /// The machine runs on battery; reported by [`Suggester::set_on_battery`].
    on_battery: bool,
    /// The finished suggestion the last typed text dropped, with the text before the caret it was made for: when the
    /// text comes back to it (the letter or space erased), it is shown again at once.
    dropped: Option<(String, Shown)>,
    /// A reading with new text right after an unmoved caret, held back once: the field, its text before
    /// and after the caret.
    held: Option<(FieldKey, String, String)>,
    /// How many readings were held back so far, for the application log.
    held_count: u64,
    /// A key passed the hook since the last reading with new text before the caret ([`Suggester::on_key_typed`]): only
    /// then can a reading tell the typed text early, and a recheck after the key follows it.
    key_typed: bool,
}

impl Suggester {
    pub fn new(settings: Settings) -> Suggester {
        Suggester { settings, deleted_generation: i64::MIN, ..Suggester::default() }
    }

    /// Check typos with these dictionaries from the next field read on.
    /// Readings held back so far as told before the caret's move.
    pub fn held_readings(&self) -> u64 {
        self.held_count
    }

    /// A key typed by the user passed the hook: the next reading may tell its text after the unmoved caret
    /// and is held back once. Without a key (a program, an accessibility event) nothing is held: no reading after a
    /// key would follow it.
    pub fn on_key_typed(&mut self) {
        self.key_typed = true;
    }

    /// Whether the engine is ready to score typo candidates; a request under way is let go.
    pub fn set_model_scoring(&mut self, on: bool) {
        self.model_scoring = on;
    }

    pub fn set_speller(&mut self, speller: Arc<Speller>) {
        self.speller = Some(speller);
        self.check = None;
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn set_spellcheck_words(&mut self, words: crate::spelling::Words) {
        if self.spellcheck_words != words { self.spellcheck_words = words; self.check = None; }
    }

    pub fn spellcheck_words(&self) -> &crate::spelling::Words { &self.spellcheck_words }

    /// Why the current field has no suggestion, for the diagnostics screen. A suggestion (or the fix of a typo) the
    /// window could not draw counts as none.
    pub fn silence(&self) -> Option<Silence> {
        let undrawn = (self.suggestion_undrawn && self.visible().is_some()) || (self.fix_undrawn && self.offer.is_some());
        self.silence.or(undrawn.then_some(Silence::CaretUnknown))
    }

    /// Whether the window drew the suggestion of the last [`Effect::Show`]. One it could not draw (the field tells
    /// neither its caret nor its own place) is not offered to the keys: `Tab` would type text the user never saw.
    pub fn set_suggestion_drawn(&mut self, drawn: bool) {
        self.suggestion_undrawn = !drawn;
    }

    /// The same for the fix of a typo of the last [`Effect::ShowFix`].
    pub fn set_fix_drawn(&mut self, drawn: bool) {
        self.fix_undrawn = !drawn;
    }

    /// The same for the list of the last [`Effect::ShowList`] (emoji picker, Labs lists): a list the window could not
    /// draw gives neither its digits nor `Tab` to the keys, so nothing the user never saw is typed.
    pub fn set_list_drawn(&mut self, drawn: bool) {
        self.list_undrawn = !drawn;
    }

    /// Something on screen takes keys only while fresh readings confirm the field: a visible suggestion, the open
    /// Rewrite window, a typo fix or emoji offer, a Labs list shown or asked for. The caller re-reads the field every
    /// [`crate::keys::RECHECK_MS`] while this holds, so the hook's snapshot does not run out under them.
    pub fn wants_fresh_readings(&self) -> bool {
        self.visible().is_some() || self.rewrite_open() || self.offer.is_some() || self.lab.is_some()
    }

    /// The suggestion on screen: its reply number, the offset its visible part starts at (what the hook's [`Offered`]
    /// counts from) and that part, the text an [`Effect::Show`] for it draws.
    pub fn shown_offer(&self) -> Option<(u64, usize, &str)> {
        self.shown.as_ref().filter(|s| s.visible).map(|s| (s.lineage, s.claimed, s.rest()))
    }

    /// The suggestion is there but was not drawn: the caller tries again when the field's geometry is read anew.
    pub fn undrawn(&self) -> Option<&str> {
        self.visible().filter(|_| self.suggestion_undrawn)
    }

    /// An executable of WritePilot itself (the main process, the window process `WritePilot.UI.exe`): its Rewrite
    /// window taking the focus is not «another application».
    pub fn add_own_app(&mut self, exe: &str) {
        let key = app_key(exe);
        if !self.own_apps.contains(&key) {
            self.own_apps.push(key);
        }
    }

    /// The Rewrite window is open and the focus is in the field `Ctrl+D` was pressed in: `Enter`, `Esc`, `Tab`,
    /// `Shift+Tab` and the digits `1`-`3` are the window's. The caller keeps re-reading the field while this holds, as for a visible suggestion.
    pub fn rewrite_open(&self) -> bool {
        self.rewriting
            && !self.rewrite_window_focused
            && self.rewrite_field.is_some()
            && self.cur.as_ref().map(|c| c.field.key()) == self.rewrite_field
    }

    /// [`Effect::Insert`] could not type its text. `same_target`: the field is the same and only the input did not go
    /// through, so the key that asked for the text does what it does without a suggestion; otherwise the
    /// focus went elsewhere and the key is not repeated there.
    pub fn on_insert_failed(&mut self, same_target: bool) -> Vec<Effect> {
        let mut fx = self.on_focus_lost();
        fx.extend(self.insert_key.take().filter(|_| same_target).map(Effect::SendKey));
        fx
    }

    /// The visible suggestion text, if any.
    pub fn visible(&self) -> Option<&str> {
        self.shown.as_ref().filter(|s| s.visible && !s.rest().trim().is_empty()).map(Shown::rest)
    }

    /// New context (general instructions come from the settings, the profile from [`Suggester::set_writing`]): used
    /// from the next field on, so the start of the request does not change while the user types in one field.
    pub fn set_context(&mut self, ctx: Context) {
        self.context = ctx;
    }

    /// Stored texts after a new one was recorded, read at the store's `generation`: the profile changes from the
    /// next field on, like the screen context, so the start of the request stays while the user types.
    /// Texts read before the last deletion given to [`Suggester::delete_writing`] are ignored: a read that was under
    /// way when the user deleted could bring the deleted text back.
    pub fn set_writing(&mut self, texts: Vec<Writing>, generation: i64) {
        if generation >= self.deleted_generation {
            self.writing = texts;
        }
    }

    /// Withdraw cached writing before a deletion that may partly succeed or fail
    /// during the following reload. Preserve the last proven generation barrier.
    pub fn forget_writing(&mut self, now: u64) -> Vec<Effect> {
        self.delete_writing(Vec::new(), self.deleted_generation, now)
    }

    /// Stored texts after «Delete All…» or a deletion by app or site, read at the store's `generation`
    /// after the deletion (an older call is ignored): the profile is rebuilt at once,
    /// also for the field the caret is in, and a request made with the old profile is cancelled, so nothing of the
    /// deleted texts reaches the model after the deletion.
    pub fn delete_writing(&mut self, texts: Vec<Writing>, generation: i64, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        if generation < self.deleted_generation {
            return fx;
        }
        self.deleted_generation = generation;
        self.writing = texts;
        let Some(field) = self.cur.as_ref().map(|c| c.field.clone()) else { return fx };
        let profile = self.profile_for(&field);
        if let Some(cur) = self.cur.as_mut() {
            cur.ctx.profile = profile;
        }
        // unlike a late screen text, a suggestion made with the deleted texts is not left on screen either, nor Word
        // Alternatives asked for with the old start (synonyms are asked without it)
        if self.rebuild_start() {
            self.drop_suggestion(&mut fx, HideReason::Settings);
            if self.lab.as_ref().is_some_and(|l| l.kind == ListKind::Strip) {
                self.drop_lab(&mut fx);
            }
            self.request_new(now, &mut fx);
        }
        fx
    }

    fn profile_for(&self, field: &Field) -> String {
        personal::profile::build(&self.writing, &personal::scope(&field.app, field.domain.as_deref()), self.settings.personalize)
    }

    /// The screen text of a field ([`crate::screen::ScreenContext`]). The capture is taken when the field is entered and
    /// comes tens of milliseconds later, so unlike [`Suggester::set_context`] it applies to the field it was taken for:
    /// if that is the current field and its screen text has not come yet, the text becomes the screen context and the
    /// stable start is rebuilt once; a request under way is cancelled and sent again with the new start, a visible
    /// suggestion stays until the new reply replaces it. A second text for the same field changes nothing (the start
    /// stays for the engine's cache); a text for another field is ignored.
    pub fn on_screen(&mut self, app: &str, domain: Option<&str>, element: u64, text: &str, now: u64) -> Vec<Effect> {
        self.late(Late::Screen, (app_key(app), domain.map(str::to_string), element), text, now)
    }

    /// The clipboard text of a field ([`crate::screen::clipboard_context`]), read when the field is entered: the same
    /// rule as [`Suggester::on_screen`].
    pub fn on_clipboard(&mut self, app: &str, domain: Option<&str>, element: u64, text: &str, now: u64) -> Vec<Effect> {
        self.late(Late::Clipboard, (app_key(app), domain.map(str::to_string), element), text, now)
    }

    /// The screen context or the clipboard option was turned off: their text leaves the current request at once.
    pub fn forget_context(&mut self, screen: bool, clipboard: bool, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        if screen {
            self.context.screen.clear();
        }
        if clipboard {
            self.context.clipboard.clear();
        }
        let Some(cur) = self.cur.as_mut() else { return fx };
        if screen {
            cur.ctx.screen.clear();
        }
        if clipboard {
            cur.ctx.clipboard.clear();
        }
        self.restart_with_new_start(now, &mut fx);
        fx
    }

    fn late(&mut self, part: Late, key: FieldKey, text: &str, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        let Some(cur) = self.cur.as_mut().filter(|c| c.field.key() == key) else { return fx };
        let (slot, set) = match part {
            Late::Screen => (&mut cur.ctx.screen, &mut cur.screen_set),
            Late::Clipboard => (&mut cur.ctx.clipboard, &mut cur.clipboard_set),
        };
        if *set {
            return fx;
        }
        *set = true;
        *slot = text.to_string();
        // the answer of the request under way is already on screen: it stays and the new start waits for the next
        // request. Sent again, the request's other answer replaced the hint 30–50 ms after it appeared
        // (seen as `suggestion_replaced` in claude.exe).
        if self.shown.as_ref().is_some_and(|s| s.visible && self.request == Some(s.lineage)) {
            self.rebuild_start();
            return fx;
        }
        self.restart_with_new_start(now, &mut fx);
        fx
    }

    /// Rebuilds the stable start of the current field from its context: true if it changed.
    fn rebuild_start(&mut self) -> bool {
        let Some(cur) = self.cur.as_mut() else { return false };
        let stable = prompt::stable_part(&cur.ctx, &cur.field.after);
        if stable == cur.stable {
            return false;
        }
        cur.stable = stable;
        true
    }

    /// Rebuilds the stable start of the current field; if it changed, a request under way is sent again with it.
    fn restart_with_new_start(&mut self, now: u64, fx: &mut Vec<Effect>) {
        if !self.rebuild_start() {
            return;
        }
        if let Some(t) = self.request.take() {
            fx.push(Effect::Cancel { ticket: t });
            self.request_new(now, fx);
        }
    }

    pub fn set_settings(&mut self, settings: Settings, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        if settings == self.settings {
            return fx;
        }
        self.settings = settings;
        self.drop_suggestion(&mut fx, HideReason::Settings);
        self.drop_lab(&mut fx);
        if let Some(cur) = self.cur.as_mut() {
            let rule = self.settings.rule(&cur.field.app, cur.field.domain.as_deref());
            cur.ctx.instructions = self.settings.instructions.clone();
            cur.ctx.app_instructions = rule.instructions;
            cur.ctx.language = rule.language.as_deref().map(language_name).unwrap_or_default();
            cur.ctx.profile = personal::profile::build(&self.writing, &personal::scope(&cur.field.app, cur.field.domain.as_deref()), self.settings.personalize);
            cur.stable = prompt::stable_part(&cur.ctx, &cur.field.after);
        }
        self.check = None;
        self.refresh_check();
        self.request_new(now, &mut fx);
        self.sync_offer(now, &mut fx);
        self.sync_labs(now, &mut fx);
        fx
    }

    /// The machine went on battery (`true`) or back to mains: with «Show completions only when I ask» or «Suggest
    /// shorter completions» the suggestion is dropped and asked for again under the new rules.
    pub fn set_on_battery(&mut self, on: bool, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        if on == self.on_battery {
            return fx;
        }
        self.on_battery = on;
        let b = self.settings.battery;
        if !b.on_demand_only && !b.shorter {
            return fx;
        }
        self.drop_suggestion(&mut fx, HideReason::Settings);
        self.drop_lab(&mut fx);
        self.request_new(now, &mut fx);
        self.sync_offer(now, &mut fx);
        self.sync_labs(now, &mut fx);
        fx
    }

    /// «Maximum Completion Length» in force: one step shorter on battery with «Suggest shorter completions».
    fn length(&self) -> CompletionLength {
        power::effective_length(self.settings.length, &self.settings.battery, self.on_battery)
    }

    fn drop_suggestion(&mut self, fx: &mut Vec<Effect>, why: HideReason) {
        self.dropped = None;
        if let Some(t) = self.request.take() {
            fx.push(Effect::Cancel { ticket: t });
        }
        if self.shown.take().is_some_and(|s| s.visible) {
            fx.push(Effect::Hide(why));
        }
    }

    fn toggled(&self, app: &str, now: u64) -> bool {
        self.toggled_off.iter().any(|(a, until)| a == app && now < *until)
    }

    /// The user has just typed at the caret of field `f` ([`Current::typed_here`]).
    fn typed_here(&self, f: &Field) -> bool {
        self.cur.as_ref().is_some_and(|c| c.typed_here && c.field.key() == f.key())
    }

    fn paused(&self, f: &Field, now: u64) -> bool {
        self.paused.as_ref().is_some_and(|(k, until)| *k == f.key() && now < *until)
    }

    /// Why a field gets no suggestion by itself (`forced` = after the force key).
    fn silence_for(&self, f: &Field, forced: bool, now: u64) -> Option<Silence> {
        let app = app_key(&f.app);
        let class = classify(&f.app);
        let rule = self.settings.rule(&f.app, f.domain.as_deref());
        if !f.readable || f.read_only || f.access.elevated {
            return Some(Silence::NoAccess);
        }
        if f.password {
            return Some(Silence::Password);
        }
        if class == AppClass::PasswordManager || rule.excluded {
            return Some(Silence::Excluded);
        }
        if class == AppClass::RemoteDesktop {
            return Some(Silence::Unsupported);
        }
        if class == AppClass::CodeEditor && !rule.editor_enabled {
            return Some(Silence::CodeEditorOff);
        }
        if self.global_off {
            return Some(Silence::GlobalOff);
        }
        if self.off_in_app.as_deref() == Some(app.as_str()) || self.toggled(&app, now) {
            return Some(Silence::AppOff);
        }
        // Not even the force key: while the window is open its keys take `Tab` and `Enter`, so a hint could be
        // neither accepted nor drawn under the window.
        if self.rewriting {
            return Some(Silence::Rewrite);
        }
        if f.composing {
            return Some(Silence::Composing);
        }
        if f.has_selection {
            return Some(Silence::Selection);
        }
        // Force bypasses the minimum word count, never the need for actual writing to continue.
        if f.before.trim().is_empty() && f.after.trim().is_empty() {
            return Some(Silence::FewWords);
        }
        if class == AppClass::CodeEditor && f.editor_area != EditorArea::Chat && !rule.complete_in_code_editors {
            return Some(Silence::CodeArea);
        }
        if !forced {
            if self.on_battery && self.settings.battery.on_demand_only {
                return Some(Silence::Battery);
            }
            if self.paused(f, now) {
                return Some(Silence::EscPause);
            }
            if class == AppClass::Terminal && !f.agent_prompt {
                return Some(Silence::Terminal);
            }
            if f.single_line == Some(true) || f.search {
                return Some(Silence::SmallField);
            }
            let caret_splits_word = f.before.chars().next_back().is_some_and(|c| !c.is_whitespace())
                && f.after.chars().next().is_some_and(|c| !c.is_whitespace());
            let words = f.before.split_whitespace().count() + f.after.split_whitespace().count()
                - usize::from(caret_splits_word);
            if words < MIN_WORDS {
                return Some(Silence::FewWords);
            }
            // inside the text only right after typing at this place, never after a click or an arrow
            if self.settings.complete_inside && mid_text(&f.after) && !self.typed_here(f) {
                return Some(Silence::NotTypedHere);
            }
        }
        if mid_text(&f.after) && !self.settings.complete_inside {
            return Some(Silence::MidText);
        }
        let ac = self.settings.autocorrect;
        match self.found(f) {
            Some(Found::Emoji(_)) => Some(Silence::Emoji),
            Some(Found::Typo(t)) if ac.hold_back || (ac.show_fixes && t.fix.is_some()) => Some(Silence::Typo),
            _ => None,
        }
    }

    /// Checks the settled text of the current field for a typo or an emoji name, once per text.
    fn refresh_check(&mut self) {
        let Some(f) = self.cur.as_ref().map(|c| &c.field) else { return };
        if f.composing || !f.readable || f.read_only || self.check.as_ref().is_some_and(|c| c.before == f.before && c.after == f.after) {
            return;
        }
        let class = classify(&f.app);
        // text of password fields and excluded apps is not looked at
        let private = f.password
            || f.access.elevated
            || matches!(class, AppClass::PasswordManager | AppClass::RemoteDesktop)
            || self.settings.rule(&f.app, f.domain.as_deref()).excluded;
        let found = if private || f.has_selection {
            None
        } else {
            emoji::picker_with_settings(&f.before, &f.after, &self.settings.emoji)
                .map(Found::Emoji)
                .or_else(|| self.speller.as_ref().and_then(|s| s.check(&f.before, &f.after))
                    .filter(|typo| !self.spellcheck_words.accepts_typo(&typo.typed)).map(Found::Typo))
        };
        if let Some(Check { score: Score::Pending { ticket, .. }, .. }) = self.check {
            self.stale_score = Some(ticket);
        }
        self.check = Some(Check { before: f.before.clone(), after: f.after.clone(), found, score: Score::Unasked, scored_for: None });
    }

    /// The typo or picker of field `f`, unless it was dismissed for that word in that place.
    fn found(&self, f: &Field) -> Option<&Found> {
        let found = self.check.as_ref().filter(|c| c.before == f.before && c.after == f.after)?.found.as_ref()?;
        let (start, word) = found.key(&f.before);
        let dismissed = self.dismissed.as_ref().is_some_and(|(k, s, w)| *k == f.key() && *s == start && *w == word);
        (!dismissed).then_some(found)
    }

    /// The current word is not offered a fix or a picker any more (until it changes).
    fn dismiss_found(&mut self) {
        let Some(f) = self.cur.as_ref().map(|c| &c.field) else { return };
        if let Some(found) = self.found(f) {
            let (start, word) = found.key(&f.before);
            self.dismissed = Some((f.key(), start, word));
        }
    }

    /// Asks the engine to score the candidates of a typo just found, cancels the request of a replaced check, and
    /// settles a request without an answer by its deadline on the dictionary's fix.
    fn sync_score(&mut self, now: u64, fx: &mut Vec<Effect>) {
        if let Some(ticket) = self.stale_score.take() {
            fx.push(Effect::Cancel { ticket });
        }
        let Some(cur) = self.cur.as_ref() else { return };
        // the scores weigh the word in the field's context: in another field, or under other instructions or
        // context, the same text is checked and scored again
        let for_now = (cur.field.key(), cur.stable.clone());
        if self.check.as_ref().is_some_and(|c| c.scored_for.as_ref().is_some_and(|f| *f != for_now)) {
            if let Some(Check { score: Score::Pending { ticket, .. }, .. }) = self.check {
                fx.push(Effect::Cancel { ticket });
            }
            self.check = None;
            self.refresh_check();
        }
        let Some(cur) = self.cur.as_ref() else { return };
        let Some(check) = self.check.as_mut().filter(|c| c.before == cur.field.before && c.after == cur.field.after) else { return };
        match check.score {
            Score::Pending { ticket, deadline } if now >= deadline => {
                check.score = Score::Settled;
                fx.push(Effect::Cancel { ticket });
            }
            Score::Unasked => {
                let Some(Found::Typo(t)) = check.found.as_ref().filter(|_| self.model_scoring && self.settings.autocorrect.show_fixes) else {
                    return;
                };
                if t.candidates.is_empty() {
                    check.score = Score::Settled;
                    return;
                }
                let window = prompt::before_window_at(&cur.base, cur.origin);
                let keep = window.chars().count().saturating_sub(t.delete_chars);
                let typed: String = window.chars().take(keep).collect();
                let mut words = vec![t.word.clone()];
                words.extend(t.candidates.iter().take(typo::MAX_SCORED - 1).cloned());
                // the rest of a word under the caret is part of what is weighed, not context after it
                let stable = if t.delete_after == 0 {
                    cur.stable.clone()
                } else {
                    prompt::stable_part(&cur.ctx, &cur.field.after.chars().skip(t.delete_after).collect::<String>())
                };
                self.next_ticket += 1;
                let ticket = self.next_ticket;
                check.score = Score::Pending { ticket, deadline: now + SCORE_TIMEOUT_MS };
                check.scored_for = Some(for_now);
                fx.push(Effect::RequestScore { ticket, stable, typed, words });
            }
            _ => {}
        }
    }

    /// The engine's answer to a scoring request: the best candidate the model prefers enough becomes the fix; if it
    /// prefers none, there is no fix. `None` for a reply that is not to a scoring request.
    fn score_reply(&mut self, reply: &Reply, now: u64) -> Option<Vec<Effect>> {
        let (ticket, logprobs) = match reply {
            Reply::Scores { ticket, logprobs } => (*ticket, Some(logprobs)),
            Reply::Ended { ticket } | Reply::Done { ticket, .. } => (*ticket, None),
            _ => return None,
        };
        let check = self.check.as_mut().filter(|c| matches!(c.score, Score::Pending { ticket: t, .. } if t == ticket));
        let Some(check) = check else {
            // an answer to a replaced check, or the empty Done after the scores
            return matches!(reply, Reply::Scores { .. }).then(Vec::new);
        };
        check.score = Score::Settled;
        let mut fx = Vec::new();
        if let (Some(lp), Some(Found::Typo(t))) = (logprobs, check.found.as_mut())
            && lp.len() == t.candidates.len().min(typo::MAX_SCORED - 1) + 1
        {
            match typo::choose(lp, typo::MIN_LOGPROB_DELTA) {
                (Some(i), j) => {
                    t.fix = Some(t.fix_with(&t.candidates[i]));
                    t.second = j.map(|j| t.fix_with(&t.candidates[j]));
                }
                // the model prefers the word as typed: no fix, the dictionary's suspicion stays
                (None, _) => (t.fix, t.second) = (None, None),
            }
        }
        if self.shown.is_none() && self.request.is_none() {
            self.request_new(now, &mut fx);
        } else {
            self.update_silence(now);
        }
        self.sync_offer(now, &mut fx);
        Some(fx)
    }

    /// Shows, replaces or hides the typo fix or the emoji picker to match the field.
    fn sync_offer(&mut self, now: u64, fx: &mut Vec<Effect>) {
        self.sync_score(now, fx);
        let scoring = matches!(self.check, Some(Check { score: Score::Pending { .. }, .. }));
        let want = self.cur.as_ref().and_then(|cur| {
            let f = &cur.field;
            let silence = self.silence_for(f, cur.forced, now);
            // the misspelled word under the caret is offered its fix even with nothing typed here, right after a click
            // or an arrow; a suggestion or the emoji picker is not
            let typo_here = silence == Some(Silence::NotTypedHere) && matches!(self.found(f), Some(Found::Typo(_)));
            // the battery silence comes before the Esc pause, which still holds the offers back
            if !f.readable || f.composing || !(swap_allowed(silence) || typo_here) || (silence == Some(Silence::Battery) && self.paused(f, now)) {
                return None;
            }
            match self.found(f)? {
                Found::Typo(_) if scoring => None, // the model has not weighed the candidates yet
                Found::Typo(t) => {
                    let fix = t.fix.clone().filter(|_| self.settings.autocorrect.show_fixes)?;
                    Some((t.delete_chars, t.delete_after, fix.clone(), Effect::ShowFix { typed: t.typed.clone(), fix }))
                }
                Found::Emoji(p) => {
                    let items = p.items.iter().map(|(e, c)| ListItem { text: e.to_string(), label: format!(":{c}:"), mark: false, emoji: false }).collect();
                    let list = List { kind: ListKind::Emoji, items, numbered: false, selected: Some(0), anchor: Anchor::Caret, ticket: 0 };
                    Some((p.delete_chars, 0, p.items[0].0.to_string(), Effect::ShowList(list)))
                }
            }
        });
        if let (Some(o), Some((delete, after, text, show))) = (self.offer.as_ref(), want.as_ref())
            && o.delete == *delete
            && o.after == *after
            && o.text == *text
            && o.show == *show
        {
            return;
        }
        // a new offer of the same kind replaces the shown one: hide only when it goes or changes kind, show only what
        // looks different
        let old = self.offer.take();
        if let Some(o) = old.as_ref()
            && want.as_ref().is_none_or(|(_, _, _, show)| std::mem::discriminant(show) != std::mem::discriminant(&o.show))
        {
            fx.push(o.hide());
        }
        if let Some((delete, after, text, show)) = want {
            self.swap_seq += 1;
            if old.as_ref().is_none_or(|o| o.show != show) {
                fx.push(show.clone());
            }
            self.offer = Some(Offer { lineage: self.swap_seq, delete, after, text, show });
        }
    }

    fn request_new(&mut self, now: u64, fx: &mut Vec<Effect>) {
        let Some(cur) = self.cur.as_ref() else { return };
        self.silence = self.silence_for(&cur.field, cur.forced, now);
        if self.silence.is_some() {
            if let Some(t) = self.request.take() {
                fx.push(Effect::Cancel { ticket: t });
            }
            return;
        }
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        let max_words = self.length().max_words() as u32;
        fx.push(Effect::Request { ticket, prompt: prompt::build_at(&cur.stable, &cur.base, cur.origin), max_words });
        self.request = Some(ticket);
        let base = cur.base.clone();
        if let Some(cur) = self.cur.as_mut() {
            cur.asked_for = Some(base);
        }
    }

    fn enter(&mut self, field: Field, now: u64, fx: &mut Vec<Effect>) {
        self.drop_suggestion(fx, HideReason::OtherField);
        let app = app_key(&field.app);
        if self.off_in_app.as_ref().is_some_and(|a| *a != app) {
            self.off_in_app = None;
        }
        let rule = self.settings.rule(&field.app, field.domain.as_deref());
        let ctx = Context {
            instructions: self.settings.instructions.clone(),
            app_instructions: rule.instructions,
            language: rule.language.as_deref().map(language_name).unwrap_or_default(),
            profile: self.profile_for(&field),
            ..self.context.clone()
        };
        let stable = prompt::stable_part(&ctx, &field.after);
        self.cur = Some(Current {
            base: field.before.clone(),
            origin: 0,
            field,
            ctx,
            stable,
            forced: false,
            asked_for: None,
            screen_set: false,
            clipboard_set: false,
            typed_here: false,
        });
        self.validated_at = now;
        self.refresh_check();
        self.request_new(now, fx);
    }

    /// Focus left any text field.
    pub fn on_focus_lost(&mut self) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.drop_suggestion(&mut fx, HideReason::FocusLost);
        if let Some(o) = self.offer.take() {
            fx.push(o.hide());
        }
        self.drop_lab(&mut fx);
        self.inserted.clear();
        self.cur = None;
        self.silence = None;
        fx
    }

    /// What the focused field holds now.
    pub fn on_field(&mut self, field: Field, now: u64) -> Vec<Effect> {
        let field = editor_field(agent_field(field));
        let empty = field.readable && !field.composing && field.before.trim().is_empty() && field.after.trim().is_empty();
        self.note_change(&field, now);
        let mut fx = Vec::new();
        let left = self.rewrite_field.as_ref().is_some_and(|k| *k != field.key());
        let own_window = self.rewrite_window_focused || self.own_apps.contains(&app_key(&field.app));
        if self.rewriting && left && !own_window {
            // the focus is in another field or application: the window's keys are theirs again and the Rewrite closes
            self.rewriting = false;
            self.rewrite_field = None;
            fx.push(Effect::CancelRewrite);
        }
        fx.extend(self.confirm_inserts(&field));
        fx.extend(self.field_read(field, now));
        if empty {
            self.drop_suggestion(&mut fx, HideReason::EmptyField);
            // The runtime may still have a fading hint after the logic already dropped it on a previous key.
            if !fx.contains(&Effect::Hide(HideReason::EmptyField)) {
                fx.push(Effect::Hide(HideReason::EmptyField));
            }
        }
        self.sync_offer(now, &mut fx);
        self.sync_labs(now, &mut fx);
        fx
    }

    fn field_read(&mut self, field: Field, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        // The new text stands right after a caret that has not moved, and the text before it is the same: the field told
        // its text before the caret's move (Qt, Telegram: the typed space comes as `after` = " " for one reading, then
        // in `before`). Taken as it is, it dropped the hint and asked the model for the text with the space after the
        // caret, whose other answer showed for a moment until the next reading brought the hint back.
        // Held once: the next reading (a recheck comes within `RECHECK_MS`) shows the caret's move or, the same again,
        // is taken as it is.
        let fkey = field.key();
        let told_early = self.key_typed && self.cur.as_ref().is_some_and(|cur| {
            cur.field.key() == fkey
                && !field.composing
                && field.readable
                && !field.read_only
                && field.before == cur.base
                && !field.has_selection
                && !cur.field.has_selection
                && field.after.len() > cur.field.after.len()
                && field.after.ends_with(cur.field.after.as_str())
        });
        if told_early && self.held.as_ref().is_none_or(|(k, b, a)| *k != fkey || *b != field.before || *a != field.after) {
            self.held = Some((fkey, field.before, field.after));
            self.held_count += 1;
            // one hold per key: another early reading before the next key is taken as it is
            self.key_typed = false;
            return fx;
        }
        if self.cur.as_ref().is_none_or(|cur| cur.field.key() != fkey || field.before != cur.base) {
            // the key's text is in before the caret (or another field): the key is told
            self.key_typed = false;
        }
        self.held = None;
        let Some(cur) = self.cur.as_mut().filter(|c| c.field.key() == field.key()) else {
            self.enter(field, now, &mut fx);
            return fx;
        };
        if field.composing || !field.readable || field.read_only {
            // Keep suggestion state; do not show or accept it while the field is not eligible for text input.
            cur.field = field;
            if let Some(s) = self.shown.as_mut().filter(|s| s.visible) {
                s.visible = false;
                fx.push(Effect::Hide(HideReason::NotEditable));
            }
            self.update_silence(now);
            return fx;
        }
        let after_changed = field.after != cur.field.after;
        // the same text with the caret elsewhere: a click or an arrow, not typing
        let moved = (field.before.len() + field.after.len() == cur.field.before.len() + cur.field.after.len())
            && format!("{}{}", field.before, field.after) == format!("{}{}", cur.field.before, cur.field.after)
            && field.before != cur.field.before;
        let unchanged = field.before == cur.base && !after_changed && field.has_selection == cur.field.has_selection;
        // in a long document the reader's window slides on: the new text continues the old one without its start
        let aligned = prompt::align(&cur.base, &field.before);
        let appended = aligned.filter(|_| !after_changed && !field.has_selection).map(|(_, a)| a.to_string());
        match aligned {
            Some((drop, _)) => cur.origin += drop,
            None => {
                // text deleted at the end of a slid window shows earlier text again
                if let Some((back, _)) = prompt::align(&field.before, &cur.base) {
                    cur.origin = cur.origin.saturating_sub(back);
                }
            }
        }
        // typing here (the text before the caret grew, the text after it the same) allows a suggestion inside
        // the text; an edit at the caret keeps what was; any other change of the text before the caret is the caret
        // going elsewhere (a click, an arrow, the reader's window around a new place)
        let grew = appended.as_deref().is_some_and(|a| !a.is_empty());
        let edited_at_caret = field.before == cur.base || (cur.base.starts_with(field.before.as_str()) && !after_changed);
        cur.typed_here = grew || (cur.typed_here && edited_at_caret && !moved);
        let old_base = std::mem::replace(&mut cur.base, field.before.clone());
        cur.field = field;
        if after_changed {
            cur.stable = prompt::stable_part(&cur.ctx, &cur.field.after);
        }
        let key = cur.field.key();
        let asked_again = cur.asked_for.as_deref() != Some(cur.base.as_str());
        self.validated_at = now;
        self.refresh_check();
        if unchanged {
            self.update_silence(now);
            if self.silence.is_some() {
                return fx;
            }
            let unconfirmed = self.shown.as_ref().is_some_and(|s| s.claimed > s.consumed && now >= s.claimed_at + STALE_MS);
            if unconfirmed {
                // the field did not take the accepted words: start over from what it holds
                self.inserted.clear();
                self.drop_suggestion(&mut fx, HideReason::Unconfirmed);
                self.request_new(now, &mut fx);
            } else if let Some(s) = self.shown.as_mut().filter(|s| !s.visible && !s.rest().trim().is_empty()) {
                s.visible = true;
                fx.push(Effect::Show { text: s.rest().to_string() });
            } else if self.shown.is_none() && self.request.is_none() && asked_again {
                self.request_new(now, &mut fx);
            }
            return fx;
        }
        // the text changed: typing goes on, which also ends an Esc pause in this field
        if self.paused.as_ref().is_some_and(|(k, _)| *k == key) {
            self.paused = None;
        }
        // an emptied field (a message sent) forgets the dropped suggestion: it was made for a text that is gone, and
        // the same words typed again (another chat) ask the model
        if self.cur.as_ref().is_some_and(|c| c.field.before.trim().is_empty() && c.field.after.trim().is_empty()) {
            self.dropped = None;
        }
        self.update_silence(now);
        if self.silence.is_none()
            && let (Some(app), Some(s)) = (appended.as_deref(), self.shown.as_mut())
            && s.advance(app)
        {
            // a request sent again with a new stable start (`on_screen`) was made for the text before these letters
            let outdated = self.request.filter(|&t| t != s.lineage);
            if let Some(t) = outdated {
                self.request = None;
                fx.push(Effect::Cancel { ticket: t });
            }
            if s.used_up() && (s.done || s.closed_snapshot) {
                self.shown = None;
                fx.push(Effect::Hide(HideReason::UsedUp));
                self.request_new(now, &mut fx);
            } else if s.rest().trim().is_empty() {
                if s.visible {
                    s.visible = false;
                    fx.push(Effect::Hide(HideReason::NothingLeft));
                }
            } else {
                s.visible = true;
                fx.push(Effect::Show { text: s.rest().to_string() });
            }
            if outdated.is_some() && self.request.is_none() {
                self.request_new(now, &mut fx);
            }
            return fx;
        }
        // the letters just typed erased (a space and Backspace): the text is again where the suggestion was made, or
        // where part of it was typed, and it is shown again at once instead of asking the model
        // kept whatever the silence of the new text (a letter that makes a typo silences it), shown only without one
        let plain_text = !moved && !after_changed && !self.cur.as_ref().is_some_and(|c| c.field.has_selection);
        let plain = self.silence.is_none() && plain_text;
        let before = self.cur.as_ref().map(|c| c.base.clone()).unwrap_or_default();
        if plain && let Some(s) = self.shown.as_mut() {
            let origin = s.origin(&old_base).map(str::to_string);
            if origin.is_some_and(|o| s.rewind(&o, &before)) {
                s.visible = true;
                fx.push(Effect::Show { text: s.rest().to_string() });
                return fx;
            }
        }
        let back = self.dropped.as_ref().filter(|_| plain).and_then(|(origin, s)| {
            let mut s = s.clone();
            s.rewind(origin, &before).then_some(s)
        });
        if let Some(mut s) = back {
            self.dropped = None;
            if let Some(t) = self.request.take() {
                fx.push(Effect::Cancel { ticket: t });
            }
            s.visible = true;
            fx.push(Effect::Show { text: s.rest().to_string() });
            self.shown = Some(s);
            return fx;
        }
        // a finished suggestion the typed text dropped is kept to come back if the text does
        let keep = self
            .shown
            .as_ref()
            .filter(|s| plain_text && (s.done || s.closed_snapshot))
            .and_then(|s| s.origin(&old_base).map(|o| (o.to_string(), s.clone())));
        let earlier = self.dropped.take();
        self.drop_suggestion(&mut fx, if moved { HideReason::CaretMoved } else { HideReason::TextChanged });
        self.dropped = keep.or(earlier.filter(|_| plain_text));
        self.request_new(now, &mut fx);
        fx
    }

    fn update_silence(&mut self, now: u64) {
        self.silence = self.cur.as_ref().and_then(|c| self.silence_for(&c.field, c.forced, now));
    }

    /// A reply of the engine (tickets as handed out in [`Effect::Request`], [`Effect::RequestAlts`] and
    /// [`Effect::RequestSynonyms`]).
    pub fn on_reply(&mut self, reply: Reply, now: u64) -> Vec<Effect> {
        let mut fx = match self.score_reply(&reply, now).or_else(|| self.lab_reply(&reply)) {
            Some(fx) => fx,
            None => self.suggestion_reply(reply, now),
        };
        self.sync_labs(now, &mut fx);
        fx
    }

    fn suggestion_reply(&mut self, reply: Reply, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        let (ticket, text, done) = match reply {
            Reply::Word { ticket, text } => (ticket, text, false),
            Reply::Done { ticket, text } => (ticket, text, true),
            Reply::Ended { ticket } => {
                if self.request == Some(ticket) {
                    self.request = None;
                }
                return fx;
            }
            Reply::Alts { .. } | Reply::Scores { .. } => return fx,
        };
        if self.request != Some(ticket) {
            return fx; // an older request: another field or older text
        }
        if done {
            self.request = None;
        }
        let unavailable = self.cur.as_ref().is_none_or(|c| c.field.composing || !c.field.readable || c.field.read_only);
        let asked_for = self.cur.as_ref().and_then(|c| c.asked_for.as_deref());
        let after = self.cur.as_ref().map_or("", |c| c.field.after.as_str());
        // Only the instructions actually sent in this field's prompt, with its caps and delimiter cleaning.
        // Writing examples, clipboard and screen context remain usable as content.
        let instructions = self.cur.as_ref().and_then(|c| c.stable.split_once(prompt::INSTRUCTIONS_END)).map_or("", |(own, _)| own);
        // Read the full reply before the display limit: the third copied word may fall outside Short while the
        // first two would still be shown. An echo entirely beyond the visible slice does not invalidate that slice.
        let echo_start = [
            prompt::instruction_echo_start(instructions, &text),
            done.then(|| prompt::instruction_tail_start(instructions, &text)).flatten(),
        ].into_iter().flatten().min();
        let limited = prompt::limit_chars(prompt::limit_words(&text, self.length().max_words()));
        let checked = prompt::validate_completion(limited).ok();
        let instruction_echo = echo_start.filter(|at| checked.is_some_and(|t| *at < t.len()));
        // a copy of four words of the text around the caret is dropped at once, even before the answer is complete:
        // its later words only add to the copy
        let copy_at = checked.and_then(|t| {
            let typed = asked_for.and_then(|typed| prompt::copy_start(typed, t));
            [typed, prompt::copy_start(after, t), instruction_echo].into_iter().flatten().min().map(|at| (t, at))
        });
        if let Some((t, at)) = copy_at {
            // the model's own words before the copy stay on screen and the answer ends there: dropping
            // the words already shown made them flash for the few tokens up to the copy's fourth word
            let own = prompt::drop_final_period(t[..at].trim_end());
            let keep = self.shown.as_ref().is_some_and(|s| {
                s.lineage == ticket
                    && s.visible
                    && own.starts_with(&s.full[..s.claimed])
                    && !own[s.claimed..].trim().is_empty()
                    && !asked_for.is_some_and(|typed| prompt::repeats_typed_end(typed, own))
            });
            if keep && let Some(s) = self.shown.as_mut() {
                let changed = s.full != own;
                s.full = own.to_string();
                s.done = true;
                if changed {
                    fx.push(Effect::Show { text: s.rest().to_string() });
                }
                if self.request == Some(ticket) {
                    self.request = None;
                    fx.push(Effect::Cancel { ticket });
                }
            } else if self.shown.as_ref().is_some_and(|s| s.lineage == ticket) {
                self.drop_suggestion(&mut fx, HideReason::Copy);
            }
            if instruction_echo.is_some() && self.request == Some(ticket) {
                self.request = None;
                fx.push(Effect::Cancel { ticket });
            }
            return fx;
        }
        // an answer still being written that may become such a copy with its next words waits for them instead of
        // showing for a moment: after a click into the middle of the text the model tends to repeat
        // what follows the caret
        // Validation trims trailing whitespace and the length cap cuts before a delimiter. Preserve that one
        // boundary for the streaming guard: a finished different word is no longer a possible prefix.
        let boundary = text[limited.len()..].chars().next().filter(|c| !crate::text::is_word_char(*c)).map_or(0, char::len_utf8);
        let streaming = &text[..limited.len() + boundary];
        if !done && checked.is_some() && (asked_for.is_some_and(|typed| prompt::may_become_copy(typed, streaming, false)) || prompt::may_become_copy(after, streaming, true) || prompt::may_become_copy(instructions, streaming, false)) {
            return fx;
        }
        // the period that ends the suggestion is not offered; the checks above see the model's answer
        let valid = checked
            .filter(|t| !asked_for.is_some_and(|typed| prompt::repeats_typed_end(typed, t)))
            .map(prompt::drop_final_period)
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string);
        match (valid, self.shown.as_mut()) {
            (Some(t), Some(s)) if s.lineage == ticket => {
                if !t.starts_with(&s.full[..s.claimed]) {
                    self.drop_suggestion(&mut fx, HideReason::Diverged);
                    return fx;
                }
                s.full = t;
                s.done = done;
                if s.used_up() && done {
                    // everything shown was typed while the model was still writing, and nothing more came
                    self.drop_suggestion(&mut fx, HideReason::UsedUp);
                    self.request_new(now, &mut fx);
                } else if !unavailable && !s.rest().trim().is_empty() {
                    s.visible = true;
                    fx.push(Effect::Show { text: s.rest().to_string() });
                }
            }
            (Some(t), _) => {
                let s = Shown { lineage: ticket, full: t, consumed: 0, claimed: 0, pending_space: false, done, closed_snapshot: false, visible: !unavailable, claimed_at: 0 };
                if s.visible {
                    fx.push(Effect::Show { text: s.rest().to_string() });
                }
                self.shown = Some(s);
            }
            (None, _) if done => {
                if self.shown.take().is_some_and(|s| s.visible) {
                    fx.push(Effect::Hide(HideReason::Rejected));
                }
            }
            (None, _) => {}
        }
        fx
    }

    /// A key the hook swallowed.
    pub fn on_command(&mut self, cmd: Command, now: u64) -> Vec<Effect> {
        let mut fx = self.command(cmd, now);
        self.sync_labs(now, &mut fx);
        fx
    }

    fn command(&mut self, cmd: Command, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        let b = self.settings.bindings;
        match cmd {
            Command::AcceptWord { lineage, from, to, space } => self.accept(lineage, from, to, space, b.accept_word, false, now, &mut fx),
            Command::AcceptAll { lineage, from, to } => self.accept(lineage, from, to, false, b.accept_all, false, now, &mut fx),
            Command::Dismiss { .. } => {
                if self.visible().is_none() {
                    fx.extend(b.dismiss.map(Effect::SendKey));
                    return fx;
                }
                self.drop_suggestion(&mut fx, HideReason::Dismissed);
                self.drop_lab(&mut fx);
                if let Some(cur) = self.cur.as_ref() {
                    match self.settings.esc_mode {
                        EscMode::Pause => self.paused = Some((cur.field.key(), now + ESC_PAUSE_MS)),
                        EscMode::OffInApp => self.off_in_app = Some(app_key(&cur.field.app)),
                        EscMode::Ignore => {}
                    }
                    self.silence = self.silence_for(&cur.field, cur.forced, now);
                }
            }
            Command::ApplySwap { lineage, key } => match self.offer.take() {
                Some(o) if o.lineage == lineage => {
                    // the old text is still in the field until the replacement lands: do not offer it again
                    self.dismiss_found();
                    fx.push(o.hide());
                    fx.push(Effect::Replace { delete: o.delete, after: o.after, text: o.text });
                }
                other => {
                    self.offer = other;
                    fx.push(Effect::SendKey(key));
                }
            },
            Command::DismissSwap { lineage } => {
                if self.offer.as_ref().is_none_or(|o| o.lineage != lineage) {
                    fx.extend(b.dismiss.map(Effect::SendKey));
                    return fx;
                }
                // only this word in this place: no Esc pause, no «off in this app»
                self.dismiss_found();
                self.update_silence(now);
            }
            Command::PlainTab => fx.push(Effect::SendKey(Chord::new(SCAN_TAB, NO_MODS))),
            Command::Force => {
                // the force key shows a suggestion even when a typo is suspected or the picker is open
                self.dismiss_found();
                self.drop_suggestion(&mut fx, HideReason::Command);
                if let Some(cur) = self.cur.as_mut() {
                    cur.forced = true;
                    self.paused = None;
                }
                self.request_new(now, &mut fx);
            }
            Command::ToggleApp => {
                if let Some(app) = self.cur.as_ref().map(|c| app_key(&c.field.app)) {
                    if self.toggled(&app, now) {
                        self.toggled_off.retain(|(a, _)| *a != app);
                    } else {
                        self.toggled_off.retain(|(a, _)| *a != app);
                        self.toggled_off.push((app, now + APP_TOGGLE_MS));
                        self.drop_suggestion(&mut fx, HideReason::Command);
                    }
                    self.request_new(now, &mut fx);
                }
            }
            Command::ToggleGlobal => {
                self.global_off = !self.global_off;
                self.drop_suggestion(&mut fx, HideReason::Command);
                self.request_new(now, &mut fx);
            }
            Command::RecheckRewrite { key } => fx.push(Effect::SendKey(key)),
            Command::Rewrite => self.begin_rewrite(now, &mut fx),
            Command::RewriteAccept { key } | Command::RewriteCancel { key } | Command::RewriteKey { key, .. }
                if !self.rewriting => {
                // the window closed after the hook decided: the key was the application's
                fx.push(Effect::SendKey(key));
            }
            Command::RewriteAccept { .. } => fx.push(Effect::AcceptRewrite),
            // the window decides: back from the options of Style or Translate, else it closes the
            // session itself as its button «Close» does
            Command::RewriteCancel { .. } => fx.push(Effect::RewriteKey(RewriteWindowKey::Escape)),
            Command::RewriteKey { what, .. } => fx.push(Effect::RewriteKey(match what {
                RewriteKey::Next => RewriteWindowKey::Next,
                RewriteKey::Previous => RewriteWindowKey::Previous,
                RewriteKey::Digit(n) => RewriteWindowKey::Digit(n),
            })),
            Command::Pick { lineage, index } => {
                self.pick(lineage, index, Some(digit_key(index + 1)), now, &mut fx);
            }
            Command::CloseList { lineage } => {
                if self.lab.as_ref().is_some_and(|l| l.ticket == lineage && l.items.is_some()) {
                    self.drop_lab(&mut fx);
                } else {
                    fx.extend(b.dismiss.map(Effect::SendKey));
                }
            }
            Command::ShowAlternatives => {
                let ok = self.cur.as_ref().is_some_and(|c| self.strip_allowed(&c.field, now));
                if ok {
                    self.drop_lab(&mut fx);
                    self.start_strip(&mut fx);
                } else {
                    fx.extend(self.settings.labs.alternatives.key.map(Effect::SendKey));
                }
            }
            Command::ShowSynonyms => {
                let ok = self.cur.as_ref().is_some_and(|c| self.syn_allowed(&c.field, now));
                if ok {
                    self.drop_lab(&mut fx);
                    self.start_synonyms(&mut fx);
                } else {
                    fx.extend(self.settings.labs.synonyms.key.map(Effect::SendKey));
                }
            }
            // the runtime waits for the suggestion itself; a wait that reaches the logic has nothing to
            // take: the key is the application's
            Command::AwaitHint { key } => fx.push(Effect::SendKey(key)),
            Command::DoubleSpace { key } => {
                // the first Space is in the field (the runtime hands over the command only after reading it): it gives
                // way to «. »; otherwise this Space is an ordinary one. The suggestion of the text without the period
                // goes, as when a typed letter differs from it (`Tab` must not take it before the next reading), and
                // the next reading asks for a new one.
                let due = self.cur.as_ref().is_some_and(|c| self.double_space_allowed(&c.field, now) && period_due(&c.field.before));
                if due {
                    self.drop_suggestion(&mut fx, HideReason::TextChanged);
                    fx.push(Effect::Replace { delete: 1, after: 0, text: ". ".to_string() });
                } else {
                    fx.push(Effect::SendKey(key));
                }
            }
        }
        self.sync_offer(now, &mut fx);
        fx
    }

    /// Starts Rewrite in the focused field: `Ctrl+D`, or place 0 of the strip.
    fn begin_rewrite(&mut self, now: u64, fx: &mut Vec<Effect>) {
        // one Rewrite slot in the engine: synonyms would cancel it, and no list stays over the Rewrite window;
        // nor does the hint: `Tab` is the window's while it is open
        self.drop_lab(fx);
        self.drop_suggestion(fx, HideReason::Command);
        self.rewriting = true;
        self.rewrite_window_focused = false;
        self.rewrite_field = self.cur.as_ref().map(|c| c.field.key());
        self.alts_pause = Some(self.changed_at);
        self.syn_pause = Some(self.changed_at);
        self.silence = self.cur.as_ref().and_then(|c| self.silence_for(&c.field, c.forced, now));
        fx.push(Effect::StartRewrite);
    }

    /// `click`: chosen by a click on the strip, not by a key the hook holds, so the text goes in as a replacement of
    /// nothing ([`Effect::Replace`]), which needs no held key.
    #[allow(clippy::too_many_arguments)]
    fn accept(&mut self, lineage: u64, from: usize, to: usize, space: bool, key: Option<Chord>, click: bool, now: u64, fx: &mut Vec<Effect>) {
        let ok = self.shown.as_ref().is_some_and(|s| {
            s.visible && s.lineage == lineage && from == s.claimed && to > from && to <= s.full.len() && s.full.is_char_boundary(to)
        });
        if !ok {
            // the suggestion changed after the key was swallowed: the key does what it normally does
            fx.extend(key.map(Effect::SendKey));
            return;
        }
        self.drop_lab(fx);
        self.insert_key = key;
        let s = self.shown.as_mut().expect("checked above");
        let mut text = s.full[from..to].to_string();
        if space {
            text.push(' ');
            s.pending_space = true;
        }
        s.claimed = to;
        s.claimed_at = now;
        let after = if s.rest().trim().is_empty() {
            s.visible = false;
            Effect::Hide(HideReason::Accepted)
        } else {
            Effect::Show { text: s.rest().to_string() }
        };
        self.insert(text, click, fx);
        fx.push(after);
    }

    /// Timers: the end of an Esc pause and of a temporary toggle bring suggestions back by themselves; a pause in
    /// typing or a selection that stayed put shows a Labs list.
    pub fn tick(&mut self, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        let mut resume = false;
        if self.paused.as_ref().is_some_and(|(_, until)| now >= *until) {
            let (key, _) = self.paused.take().expect("checked above");
            resume |= self.cur.as_ref().is_some_and(|c| c.field.key() == key);
        }
        let app = self.cur.as_ref().map(|c| app_key(&c.field.app));
        let before = self.toggled_off.len();
        let ended_here = self.toggled_off.iter().any(|(a, until)| Some(a) == app.as_ref() && now >= *until);
        self.toggled_off.retain(|(_, until)| now < *until);
        resume |= ended_here && before != self.toggled_off.len();
        if resume && self.shown.is_none() && self.request.is_none() {
            self.request_new(now, &mut fx);
        }
        self.sync_offer(now, &mut fx);
        self.sync_labs(now, &mut fx);
        fx
    }

    /// The clock reading at which the caller should call [`Suggester::tick`] next: the end of an Esc pause or a
    /// temporary toggle, or the end of the pause after which a Labs list is asked for. `None` = no timer needed.
    pub fn next_tick(&self) -> Option<u64> {
        let mut at: Vec<u64> = self.paused.iter().map(|(_, until)| *until).collect();
        at.extend(self.toggled_off.iter().map(|(_, until)| *until));
        if self.lab.is_none()
            && let Some(f) = self.cur.as_ref().map(|c| &c.field)
        {
            let (a, s) = (self.settings.labs.alternatives, self.settings.labs.synonyms);
            if a.mode == ShowMode::Pause && self.alts_pause != Some(self.changed_at) && (self.visible().is_some() || self.fix_offered()) && self.strip_allowed(f, self.validated_at) {
                at.push(self.changed_at + a.delay_ms);
            }
            if s.mode == ShowMode::Pause && self.syn_pause != Some(self.changed_at) && self.syn_allowed(f, self.validated_at) {
                at.push(self.changed_at + s.delay_ms);
            }
        }
        at.into_iter().min()
    }

    /// A Word Alternatives or Synonyms list is on screen.
    pub fn list_visible(&self) -> bool {
        self.lab.as_ref().is_some_and(|l| l.items.is_some())
    }

    fn note_change(&mut self, f: &Field, now: u64) {
        let same = self.cur.as_ref().is_some_and(|c| {
            let o = &c.field;
            o.key() == f.key()
                && o.before == f.before
                && o.after == f.after
                && o.has_selection == f.has_selection
                && o.selected == f.selected
                && o.composing == f.composing
                && o.readable == f.readable
                && o.read_only == f.read_only
        });
        if !same {
            self.changed_at = now;
        }
    }

    /// Labs lists are never offered here: unreadable, private, excluded or switched-off fields, composition.
    fn labs_off(&self, f: &Field, now: u64) -> bool {
        matches!(
            self.silence_for(f, true, now),
            Some(
                Silence::NoAccess
                    | Silence::Password
                    | Silence::Excluded
                    | Silence::Unsupported
                    | Silence::CodeEditorOff
                    | Silence::GlobalOff
                    | Silence::AppOff
                    | Silence::Composing
            )
        )
    }

    /// A quick second `Space` may end the sentence with a period in field `f`: the setting is on, no
    /// Rewrite is running, the text and caret are readable and the field editable, not a password, no composition or
    /// selection, and WritePilot is not off there. Not in terminals and in the code of code editors: two spaces are
    /// text there.
    fn double_space_allowed(&self, f: &Field, now: u64) -> bool {
        let app = app_key(&f.app);
        let class = classify(&f.app);
        let rule = self.settings.rule(&f.app, f.domain.as_deref());
        self.settings.double_space_period
            && !self.rewriting
            && f.readable
            && !f.read_only
            && !f.password
            && !f.composing
            && !f.has_selection
            && !f.access.elevated
            && !rule.excluded
            && !matches!(class, AppClass::PasswordManager | AppClass::RemoteDesktop | AppClass::Terminal)
            && !(class == AppClass::CodeEditor && f.editor_area != EditorArea::Chat)
            && !self.global_off
            && self.off_in_app.as_deref() != Some(app.as_str())
            && !self.toggled(&app, now)
    }

    /// The suggestion strip may be shown in field `f`: Word Alternatives on, no Rewrite running, and
    /// suggestions are not forbidden there (the force key would get one) or held back only by a typo whose fix is shown.
    fn strip_allowed(&self, f: &Field, now: u64) -> bool {
        self.settings.labs.alternatives.enabled
            && !self.rewriting
            && match self.silence_for(f, true, now) {
                None => true,
                Some(Silence::Typo) => self.fix_offered(),
                Some(_) => false,
            }
    }

    /// The fix of a typo is shown in place of the suggestion.
    fn fix_offered(&self) -> bool {
        self.offer.as_ref().is_some_and(|o| matches!(o.show, Effect::ShowFix { .. }))
    }

    /// Synonyms may be asked for: on, no Rewrite running, a fitting selection that can be replaced, and Labs not off
    /// in the field.
    fn syn_allowed(&self, f: &Field, now: u64) -> bool {
        self.settings.labs.synonyms.enabled
            && !self.rewriting
            && f.has_selection
            && f.access.replace
            && labs::selection_fits(&f.selected)
            && !self.labs_off(f, now)
    }

    /// The Rewrite window closed (the variant replaced the text, or the user went back to the original): Labs lists
    /// may be asked for again, from the next change of the field on.
    pub fn rewrite_finished(&mut self, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.rewriting = false;
        self.rewrite_field = None;
        self.rewrite_window_focused = false;
        self.silence = self.cur.as_ref().and_then(|c| self.silence_for(&c.field, c.forced, now));
        self.sync_labs(now, &mut fx);
        fx
    }

    /// The Rewrite window's instruction field took the focus (`true`) or gave it back to the application: while it
    /// has it, the window's keys are not swallowed by the hook.
    pub fn set_rewrite_window_focus(&mut self, focused: bool) {
        self.rewrite_window_focused = focused;
    }

    /// The Rewrite window's instruction field has the focus: its keys are the window's own, not the hook's.
    pub fn rewrite_window_focused(&self) -> bool {
        self.rewrite_window_focused
    }

    /// Types `text` at the caret and remembers what the field should hold once it lands; after a click on the strip
    /// as a replacement of nothing (see [`Suggester::accept`]).
    fn insert(&mut self, text: String, click: bool, fx: &mut Vec<Effect>) {
        let Some(base) = self.inserted.last().map(|(e, _)| e.clone()).or_else(|| self.cur.as_ref().map(|c| c.base.clone())) else {
            return;
        };
        self.inserted.push((format!("{base}{text}"), text.clone()));
        fx.push(if click { Effect::Replace { delete: 0, after: 0, text } } else { Effect::Insert { text } });
    }

    /// [`Effect::Completed`] for inserted text the field now holds; text the field holds something else instead of is
    /// forgotten uncounted.
    fn confirm_inserts(&mut self, f: &Field) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.cur.as_ref().is_none_or(|c| c.field.key() != f.key()) {
            self.inserted.clear();
        }
        if f.composing || !f.readable {
            return fx;
        }
        // compared by the end of the text before the caret: in a long document the reader's window slides on with
        // the inserted text, so the field no longer starts as the expected text did
        for (expected, text) in std::mem::take(&mut self.inserted) {
            if f.before.starts_with(&expected) {
                fx.push(Effect::Completed { text });
            } else if expected.starts_with(&f.before) {
                self.inserted.push((expected, text)); // not landed yet
            } else if prompt::align(&expected, &f.before).is_some() {
                fx.push(Effect::Completed { text });
            } else if prompt::align(&f.before, &expected).is_some() {
                self.inserted.push((expected, text)); // not landed yet, and the window slid
            }
        }
        fx
    }

    fn drop_lab(&mut self, fx: &mut Vec<Effect>) {
        if let Some(l) = self.lab.take() {
            fx.push(match l.items {
                Some(_) => Effect::HideList,
                None => Effect::Cancel { ticket: l.ticket },
            });
        }
    }

    fn new_lab(&mut self, kind: ListKind, with: Option<u64>) -> Option<u64> {
        let f = &self.cur.as_ref()?.field;
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        let (key, before, after, selected) = (f.key(), f.before.clone(), f.after.clone(), f.selected.clone());
        self.lab = Some(Lab { kind, ticket, key, before, after, selected, with, items: None });
        Some(ticket)
    }

    /// Shows the suggestion strip: with a typo fix shown at once, from the fix; otherwise after the
    /// engine's alternatives of the word at the caret (place 3) came.
    fn start_strip(&mut self, fx: &mut Vec<Effect>) {
        if self.fix_offered() {
            if self.new_lab(ListKind::Strip, None).is_some() {
                self.alts_pause = Some(self.changed_at);
                self.show_strip(&[], fx);
            }
            return;
        }
        let Some(cur) = self.cur.as_ref() else { return };
        let (head, _) = labs::alternatives_split(prompt::before_window_at(&cur.base, cur.origin));
        let (stable, typed) = (cur.stable.clone(), head.to_string());
        let with = self.shown.as_ref().filter(|s| s.visible).map(|s| s.lineage);
        if let Some(ticket) = self.new_lab(ListKind::Strip, with) {
            fx.push(Effect::RequestAlts { ticket, stable, typed, count: labs::MAX_ITEMS as u32 });
            self.alts_pause = Some(self.changed_at);
        }
    }

    /// The filled places of the strip for the field as the list `l` was asked for, in place order: the number, what
    /// it shows, what choosing it does. `words` are the engine's alternatives (none with a typo).
    fn strip_places(&self, l: &Lab, words: &[Alternative]) -> Vec<(u8, String, Place)> {
        let mut places = Vec::new();
        let Some(f) = self.cur.as_ref().map(|c| &c.field) else { return places };
        if self.rewrite_field(f) && caret_line_has_text(f) {
            places.push((0, String::new(), Place::Rewrite));
        }
        let typo = match self.found(f) {
            Some(Found::Typo(t)) if self.fix_offered() => Some(t.clone()),
            _ => None,
        };
        // the word the emoji is for: the word that place 2 finishes or fixes, else the word at the caret or before it
        let mut meaning = String::new();
        // an emoji typed at a caret inside a word would split it: place 4 stays empty there
        let mut emoji_allowed = true;
        if let Some(t) = typo {
            emoji_allowed = t.delete_after == 0;
            places.push((1, format!("«{}»", bare_word(&t.typed)), Place::Keep));
            if let Some(fix) = t.fix {
                meaning = bare_word(&fix).to_string();
                places.push((2, meaning.clone(), Place::Fix { delete: t.delete_chars, after: t.delete_after, text: fix }));
            }
            if let Some(second) = t.second {
                places.push((3, bare_word(&second).to_string(), Place::Fix { delete: t.delete_chars, after: t.delete_after, text: second }));
            }
        } else {
            let (_, typed) = labs::alternatives_split(&l.before);
            let mut suggested = String::new();
            if let Some(s) = self.shown.as_ref().filter(|s| s.visible && l.with == Some(s.lineage)) {
                suggested = labs::first_word(typed, s.rest());
                if let Some(&(to, space)) = word_ends(&s.full, s.claimed, self.settings.trailing_space).first() {
                    let chunk = &s.full[s.claimed..to];
                    let shown = if chunk.starts_with(char::is_whitespace) { chunk.trim().to_string() } else { format!("{typed}{}", chunk.trim_end()) };
                    if !shown.is_empty() {
                        if !typed.is_empty() && shown.to_lowercase().starts_with(&typed.to_lowercase()) {
                            meaning = bare_word(&shown).to_string();
                        }
                        places.push((2, shown, Place::Word { lineage: s.lineage, from: s.claimed, to, space }));
                    }
                }
            }
            let taken = places.iter().find(|p| p.0 == 2).map(|p| p.1.to_lowercase());
            let other = labs::word_alternatives(words, typed, &suggested).into_iter().find(|w| Some(w.to_lowercase()) != taken);
            if let Some(w) = other {
                let space = if self.settings.trailing_space { " " } else { "" };
                let text = format!("{}{space}", labs::completion_of(&l.before, &w));
                places.push((3, w, Place::Type(text)));
            }
            if meaning.is_empty() {
                meaning = if typed.is_empty() { last_letters(bare_word(&l.before)) } else { typed }.to_string();
            }
        }
        if let Some(e) = emoji_meaning::emoji_for(last_letters(&meaning), &self.settings.emoji).filter(|_| emoji_allowed) {
            let gap = if l.before.is_empty() || l.before.ends_with(char::is_whitespace) { "" } else { " " };
            places.push((4, e.to_string(), Place::Type(format!("{gap}{e}"))));
        }
        places
    }

    /// Puts the strip of the waiting list on screen, or drops the list when none of places 1–4 is filled: place 0
    /// alone does not show the strip.
    fn show_strip(&mut self, words: &[Alternative], fx: &mut Vec<Effect>) {
        let Some(l) = self.lab.as_ref() else { return };
        let places = self.strip_places(l, words);
        if !places.iter().any(|p| p.0 > 0) {
            self.lab = None;
            return;
        }
        // shown places numbered 1, 2, 3… without gaps
        let items = places
            .iter()
            .enumerate()
            .map(|(i, (n, text, _))| ListItem { text: text.clone(), label: (i + 1).to_string(), mark: *n == 0, emoji: *n == 4 })
            .collect();
        let selected = places.iter().position(|p| p.0 == 2);
        let list = List { kind: ListKind::Strip, items, numbered: self.settings.labs.digits, selected, anchor: Anchor::Caret, ticket: l.ticket };
        fx.push(Effect::ShowList(list));
        if let Some(l) = self.lab.as_mut() {
            l.items = Some(places.into_iter().map(|(n, _, p)| Choice::Place(n, p)).collect());
            self.last_strip = Some(l.ticket);
        }
    }

    fn start_synonyms(&mut self, fx: &mut Vec<Effect>) {
        let Some(f) = self.cur.as_ref().map(|c| &c.field) else { return };
        let request = labs::synonyms_request(&f.selected, &f.before, &f.after);
        if let Some(ticket) = self.new_lab(ListKind::Synonyms, None) {
            fx.push(Effect::RequestSynonyms { ticket, request });
            self.syn_pause = Some(self.changed_at);
        }
    }

    /// The list still belongs to what the field holds and may still be shown there.
    fn lab_current(&self, l: &Lab, now: u64) -> bool {
        let Some(f) = self.cur.as_ref().map(|c| &c.field) else { return false };
        if f.key() != l.key || f.before != l.before || f.after != l.after || f.selected != l.selected {
            return false;
        }
        match l.kind {
            ListKind::Synonyms => self.syn_allowed(f, now),
            _ => {
                // a strip of a typo (its place 1) goes with the fix: applied or dismissed, the fix is no longer offered
                let of_typo = l.items.iter().flatten().any(|c| matches!(c, Choice::Place(1, _)));
                self.strip_allowed(f, now)
                    && (!of_typo || self.fix_offered())
                    && l.with.is_none_or(|w| self.shown.as_ref().is_some_and(|s| s.visible && s.lineage == w))
            }
        }
    }

    /// Hides a stale list (cancelling its request) and asks for a list when a pause has run out.
    fn sync_labs(&mut self, now: u64, fx: &mut Vec<Effect>) {
        if self.lab.as_ref().is_some_and(|l| !self.lab_current(l, now)) {
            self.drop_lab(fx);
        }
        if self.lab.is_some() {
            return;
        }
        let Some(f) = self.cur.as_ref().map(|c| &c.field) else { return };
        let (a, s) = (self.settings.labs.alternatives, self.settings.labs.synonyms);
        if a.mode == ShowMode::Pause
            && self.alts_pause != Some(self.changed_at)
            && now >= self.changed_at + a.delay_ms
            && (self.visible().is_some() || self.fix_offered())
            && self.strip_allowed(f, now)
        {
            self.start_strip(fx);
        } else if s.mode == ShowMode::Pause
            && self.syn_pause != Some(self.changed_at)
            && now >= self.changed_at + s.delay_ms
            && self.syn_allowed(f, now)
        {
            self.start_synonyms(fx);
        }
    }

    /// A reply to a Labs request; `None` for a reply that is not one.
    fn lab_reply(&mut self, reply: &Reply) -> Option<Vec<Effect>> {
        let mut fx = Vec::new();
        let (ticket, kind) = match reply {
            Reply::Alts { ticket, .. } => (*ticket, ListKind::Strip),
            Reply::Done { ticket, .. } => (*ticket, ListKind::Synonyms),
            Reply::Ended { ticket } => {
                if self.lab.as_ref().is_some_and(|l| l.ticket == *ticket && l.items.is_none()) {
                    self.lab = None;
                    return Some(fx);
                }
                return None;
            }
            Reply::Word { .. } | Reply::Scores { .. } => return None,
        };
        let Some(l) = self.lab.as_ref().filter(|l| l.ticket == ticket) else {
            // alternatives of a list that is gone; a Done for another ticket is the suggestion's
            return matches!(reply, Reply::Alts { .. }).then_some(fx);
        };
        if l.items.is_some() {
            return Some(fx); // the empty Done that follows the alternatives
        }
        if l.kind != kind {
            // a request for alternatives finished without them: nothing more comes for it
            self.lab = None;
            return Some(fx);
        }
        let words = match reply {
            Reply::Alts { words, .. } => {
                self.show_strip(words, &mut fx);
                return Some(fx);
            }
            Reply::Done { text, .. } => labs::parse_synonyms(text, &l.selected),
            _ => Vec::new(),
        };
        if words.is_empty() {
            self.lab = None;
            return Some(fx);
        }
        let list_items = words.iter().enumerate().map(|(i, text)| ListItem { text: text.clone(), label: (i + 1).to_string(), mark: false, emoji: false }).collect();
        fx.push(Effect::ShowList(List { kind, items: list_items, numbered: self.settings.labs.digits, selected: None, anchor: Anchor::Selection, ticket }));
        if let Some(l) = self.lab.as_mut() {
            l.items = Some(words.into_iter().map(Choice::Selection).collect());
        }
        Some(fx)
    }

    /// Item `index` of list `lineage` (the strip's `index`-th shown place, from 0) was chosen: by the digit `key`, or by a click
    /// without one.
    fn pick(&mut self, lineage: u64, index: usize, key: Option<Chord>, now: u64, fx: &mut Vec<Effect>) {
        let chosen = self.lab.as_ref().filter(|l| l.ticket == lineage).and_then(|l| {
            let items = l.items.as_ref()?;
            items.get(index).cloned()
        });
        let Some(choice) = chosen else {
            // the list changed after the key was swallowed: the digit types itself
            fx.extend(key.map(Effect::SendKey));
            return;
        };
        self.lab = None;
        fx.push(Effect::HideList);
        let click = key.is_none();
        match choice {
            Choice::Selection(text) => fx.push(Effect::ReplaceSelection { text }),
            Choice::Place(_, Place::Rewrite) => self.begin_rewrite(now, fx),
            Choice::Place(_, Place::Keep) => {
                // as `Esc` on the fix: only this word in this place
                self.dismiss_found();
                self.update_silence(now);
            }
            Choice::Place(_, Place::Word { lineage, from, to, space }) => self.accept(lineage, from, to, space, key, click, now, fx),
            Choice::Place(_, Place::Fix { delete, after, text }) => {
                // as `Tab` on the fix: the old word stays in the field until the replacement lands
                self.dismiss_found();
                if let Some(o) = self.offer.take() {
                    fx.push(o.hide());
                }
                fx.push(Effect::Replace { delete, after, text });
            }
            Choice::Place(_, Place::Type(text)) => {
                // the suggestion was for the word the user did not take
                self.drop_suggestion(fx, HideReason::Command);
                self.insert_key = key;
                self.insert(text, click, fx);
            }
        }
    }

    /// A click on item `row` of the list shown as `ticket` ([`List::ticket`]): only the strip takes
    /// clicks, and only while the readings confirm it, as the digits; a stale or undrawn strip, or a strip that
    /// another took the place of since (the same places, other words), gives nothing.
    pub fn on_list_click(&mut self, ticket: u64, row: usize, now: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        let fresh = now < self.validated_at + STALE_MS && !self.list_undrawn;
        let place = self.lab.as_ref().filter(|l| fresh && l.kind == ListKind::Strip && l.ticket == ticket).and_then(|l| match l.items.as_ref()?.get(row)? {
            Choice::Place(..) => Some((l.ticket, row)),
            Choice::Selection(_) => None,
        });
        if let Some((lineage, index)) = place {
            self.pick(lineage, index, None, now, &mut fx);
            self.sync_offer(now, &mut fx);
            self.sync_labs(now, &mut fx);
        }
        fx
    }

    /// The focused field allows Rewrite: readable, editable, not a password or elevated, not in a terminal
    /// (`Ctrl+D` ends the input there, in an agent's prompt too), an
    /// app where it is not off, and the selection can be read, restored and replaced.
    fn rewrite_field(&self, f: &Field) -> bool {
        let class = classify(&f.app);
        let settled = f.readable && !f.composing && !f.password && !f.access.elevated;
        let a = f.access;
        settled && self.rewrite_allowed_app(f) && class != AppClass::Terminal && a.selection && a.restore_selection && a.replace
    }

    /// Rewrite may work in the field's application: not excluded from Rewrite, not a password manager or a remote
    /// desktop, not a code editor left off.
    fn rewrite_allowed_app(&self, f: &Field) -> bool {
        let class = classify(&f.app);
        let rewrite_rule = self.settings.rules.resolve_with_defaults(&f.app, f.domain.as_deref(), true, self.settings.tab_enabled);
        !rewrite_rule.excluded
            && !matches!(class, AppClass::PasswordManager | AppClass::RemoteDesktop)
            && !(class == AppClass::CodeEditor && !rewrite_rule.editor_enabled)
    }

    /// The snapshot the keyboard hook decides by.
    pub fn keys(&self) -> KeySnapshot {
        self.keys_with_hint(!self.suggestion_undrawn)
    }

    /// Candidate for the hook's FIFO check after confirmed insertion. The
    /// caller must keep it separate from snapshots for ordinary key decisions.
    pub fn keys_for_confirmed_remainder(&self) -> KeySnapshot {
        self.keys_with_hint(true)
    }

    fn keys_with_hint(&self, hint_drawn: bool) -> KeySnapshot {
        let mut k = KeySnapshot { bindings: self.settings.bindings, valid_until: self.validated_at + STALE_MS, ..KeySnapshot::default() };
        k.toggle_global = true;
        k.rewrite_open = self.rewrite_open();
        let Some(cur) = self.cur.as_ref() else { return k };
        let f = &cur.field;
        k.double_space = self.double_space_allowed(f, self.validated_at);
        let class = classify(&f.app);
        let rule = self.settings.rule(&f.app, f.domain.as_deref());
        k.toggle_app = class != AppClass::PasswordManager && !f.password;
        let settled = f.readable && !f.composing && !f.password && !f.access.elevated;
        let allowed_app = !rule.excluded
            && !matches!(class, AppClass::PasswordManager | AppClass::RemoteDesktop)
            && !(class == AppClass::CodeEditor && !rule.editor_enabled);
        k.force = settled && allowed_app && !self.global_off;
        // only with something to rewrite, else the key goes to the application (A20)
        let something = f.has_selection || caret_line_has_text(f);
        k.rewrite_field = self.rewrite_field(f);
        k.rewrite = k.rewrite_field && something;
        let a = f.access;
        let rewrite_allowed_app = self.rewrite_allowed_app(f);
        k.rewrite_block = rewrite_block([
            // a non-editable element is not read at all: it says «not replaceable», as before
            (f.read_only, RewritePass::NotReplaceable),
            (!f.readable, RewritePass::Unreadable),
            (f.composing, RewritePass::Composing),
            (f.password, RewritePass::Password),
            (a.elevated, RewritePass::Elevated),
            (!rewrite_allowed_app, RewritePass::AppExcluded),
            (class == AppClass::Terminal, RewritePass::Terminal),
            (!a.selection, RewritePass::SelectionUnknown),
            (!a.restore_selection, RewritePass::SelectionNotRestorable),
            (!a.replace, RewritePass::NotReplaceable),
            (!something, RewritePass::NothingToRewrite),
        ]);
        let esc = self.settings.esc_mode != EscMode::Ignore;
        let digits = self.settings.labs.digits;
        k.pick = self.lab.as_ref().filter(|_| settled && !self.list_undrawn).and_then(|l| {
            let items = l.items.as_ref()?;
            let places = items.iter().fold(0u8, |m, c| if let Choice::Place(n, _) = c { m | 1 << n } else { m });
            let count = if places == 0 { items.len() as u8 } else { 0 };
            Some(Pick { lineage: l.ticket, count, esc, digits, places })
        });
        k.alternatives_key = self.settings.labs.alternatives.key.filter(|_| self.strip_allowed(f, self.validated_at));
        k.synonyms_key = self.settings.labs.synonyms.key.filter(|_| self.syn_allowed(f, self.validated_at));
        k.swap = self
            .offer
            .as_ref()
            .filter(|o| settled && !self.fix_undrawn && !(self.list_undrawn && matches!(o.show, Effect::ShowList(_))))
            .map(|o| SwapOffer {
            lineage: o.lineage,
            tab: !rule.tab_disabled,
            esc: self.settings.esc_mode != EscMode::Ignore,
        });
        if settled
            && self.silence.is_none()
            && hint_drawn
            && let Some(s) = self.shown.as_ref().filter(|s| s.visible && !s.rest().trim().is_empty())
        {
                let words = if !rule.tab_disabled {
                    word_ends(&s.full, s.claimed, self.settings.trailing_space)
                } else {
                    Vec::new()
                };
                k.offered = Some(Offered {
                    lineage: s.lineage,
                    start: s.claimed,
                    words,
                    end: s.full.len(),
                    esc: self.settings.esc_mode != EscMode::Ignore,
                });
        }
        // `Tab` right after typing waits for a suggestion only where one can come.
        k.await_hint = settled && allowed_app && !self.global_off && !rule.tab_disabled && self.silence.is_none()
            && k.swap.is_none() && k.pick.is_none() && !k.rewrite_open;
        k.hint_pending = k.await_hint && self.request.is_some()
            && k.offered.as_ref().is_none_or(|o| !o.words.iter().any(|(to, _)| *to > o.start));
        k
    }
}

/// The text before the caret ends with one space right after the end of a word: a letter or digit, or a
/// closing quote or bracket after one. Not after other punctuation (the sentence already has its mark), not after two
/// spaces, not at the start of the field or a line.
pub fn period_due(before: &str) -> bool {
    let mut rev = before.chars().rev();
    if rev.next() != Some(' ') {
        return false;
    }
    match rev.next() {
        Some(c) if c.is_alphanumeric() => true,
        Some('"' | '\'' | '”' | '’' | '»' | ')' | ']' | '}') => rev.find(|c| !matches!(c, '"' | '\'' | '”' | '’' | '»' | ')' | ']' | '}')).is_some_and(char::is_alphanumeric),
        _ => false,
    }
}

/// Whether the line around the caret holds text: without a selection Rewrite takes the sentence or the line at the
/// caret, and an empty one gives nothing to rewrite.
/// The first condition that keeps Rewrite off, in the order `keys_with_hint` checks them.
fn rewrite_block<const N: usize>(checks: [(bool, RewritePass); N]) -> Option<RewritePass> {
    checks.into_iter().find_map(|(blocks, reason)| blocks.then_some(reason))
}

fn caret_line_has_text(f: &Field) -> bool {
    let before = f.before.rsplit(['\n', '\r']).next().unwrap_or("");
    let after = f.after.split(['\n', '\r']).next().unwrap_or("");
    !before.trim().is_empty() || !after.trim().is_empty()
}

/// A terminal field whose text shows an AI agent's prompt at the caret ([`crate::agent::detect`]) becomes
/// that prompt: [`Field::agent_prompt`] set, `before` and `after` the text of the prompt instead of the whole buffer.
/// A field the system layer already recognized is left as it is.
/// The area of a code editor the field belongs to, from the element's class, name and AutomationId the system layer
/// read (`apps::editor_area`), unless the reader already knew it.
fn editor_field(mut field: Field) -> Field {
    if field.editor_area == EditorArea::Unknown {
        field.editor_area = crate::apps::editor_area(&field.app, &field.element_name, &field.class_name, &field.automation_id);
    }
    field
}

fn agent_field(mut field: Field) -> Field {
    if field.agent_prompt || !field.readable || field.password || classify(&field.app) != AppClass::Terminal {
        return field;
    }
    let caret = field.before.chars().count();
    let text = format!("{}{}", field.before, field.after);
    // Windows Terminal gives its rows with line breaks; the classic console pads them and joins full ones
    use crate::agent::{Screen, detect};
    let found = detect(&Screen::from_text(&text, caret)).or_else(|| detect(&Screen::from_console_text(&text, caret, None)));
    if let Some(p) = found {
        field.agent_prompt = true;
        field.before = p.before;
        field.after = p.after;
    }
    field
}

#[cfg(test)]
mod tests {

    #[test]
    fn editor_area_comes_from_the_element_the_reader_saw() {
        let mut chat = Field::text("Code.exe", 1, "fix the", "");
        chat.class_name = "native-edit-context".into();
        chat.element_name = "Chat Input, ask Copilot".into();
        assert_eq!(super::editor_field(chat.clone()).editor_area, EditorArea::Chat);
        let mut code = chat.clone();
        code.element_name = "The editor is not accessible at this time".into();
        assert_ne!(super::editor_field(code).editor_area, EditorArea::Chat);
        let mut known = chat;
        known.editor_area = EditorArea::Main;
        assert_eq!(super::editor_field(known).editor_area, EditorArea::Main, "a known area is kept");
        let mut notepad = Field::text("notepad.exe", 2, "a", "");
        notepad.class_name = "native-edit-context".into();
        notepad.element_name = "Chat Input".into();
        assert_eq!(super::editor_field(notepad).editor_area, EditorArea::Unknown, "only code editors have areas");
    }
    use super::*;
    use crate::keys::{CTRL, CTRL_ALT, Decision, KeyEvent, KeyGate, Mods, SCAN_ABOVE_TAB, SCAN_D, SCAN_ESC};
    use crate::rules::RuleKey;
    use crate::labs::LabFeature;

    const NOTEPAD: &str = "notepad.exe";
    const LETTER: u16 = 0x1E;

    fn key(scan: u16, mods: Mods) -> KeyEvent {
        KeyEvent { scan, down: true, mods, numpad: None, own: false }
    }
    fn tab() -> KeyEvent {
        key(SCAN_TAB, NO_MODS)
    }
    /// `Tab` with nothing to take while the reply is still coming waits for it; nothing is taken.
    fn awaits_hint() -> Decision {
        Decision::Swallow(Some(Command::AwaitHint { key: Chord::new(SCAN_TAB, NO_MODS) }))
    }
    /// Nothing of a suggestion is taken: the key goes to the application, or waits while the reply is
    /// still being asked for — the wait itself never inserts.
    fn assert_not_taken(d: Decision) {
        assert!(d == Decision::Pass || d == awaits_hint(), "{d:?}");
    }

    /// The suggestion machine, the hook gate and a pretend field, driven like the real layers would.
    struct H {
        s: Suggester,
        gate: KeyGate,
        now: u64,
        f: Field,
        log: Vec<Effect>,
        inserts: Vec<String>,
    }

    impl H {
        fn with(settings: Settings, f: Field) -> H {
            let mut h = H { s: Suggester::new(settings), gate: KeyGate::default(), now: 1000, f, log: Vec::new(), inserts: Vec::new() };
            h.read();
            h
        }
        fn new(before: &str) -> H {
            H::with(Settings::default(), Field::text(NOTEPAD, 1, before, ""))
        }
        fn apply(&mut self, fx: Vec<Effect>) {
            for e in fx {
                if let Effect::Insert { text } = &e {
                    self.inserts.push(text.clone());
                }
                self.log.push(e);
            }
            self.gate.publish(self.s.keys());
        }
        /// The system layer re-reads the field.
        fn read(&mut self) {
            let fx = self.s.on_field(self.f.clone(), self.now);
            self.apply(fx);
        }
        /// Letters typed by the user: each passes the hook, lands in the field, and the field is read.
        fn type_text(&mut self, text: &str) {
            for c in text.chars() {
                self.now += 40;
                assert_eq!(self.gate.decide(key(LETTER, NO_MODS), self.now), Decision::Pass);
                self.f.before.push(c);
                self.read();
            }
        }
        fn requests(&self) -> Vec<(u64, SuggestPrompt)> {
            self.log
                .iter()
                .filter_map(|e| match e {
                    Effect::Request { ticket, prompt, .. } => Some((*ticket, prompt.clone())),
                    _ => None,
                })
                .collect()
        }
        fn ticket(&self) -> u64 {
            self.requests().last().expect("a request was made").0
        }
        fn reply(&mut self, text: &str) {
            let t = self.ticket();
            self.reply_to(t, text);
        }
        fn reply_to(&mut self, ticket: u64, text: &str) {
            let fx = self.s.on_reply(Reply::Done { ticket, text: text.to_string() }, self.now);
            self.apply(fx);
        }
        /// A key press and release through the hook; swallowed keys go to the machine.
        fn press(&mut self, ev: KeyEvent) -> Decision {
            self.now += 30;
            let d = self.gate.decide(ev, self.now);
            if let Decision::Swallow(Some(cmd)) = d.clone() {
                let fx = self.s.on_command(cmd, self.now);
                self.apply(fx);
            }
            self.gate.decide(KeyEvent { down: false, ..ev }, self.now);
            d
        }
        /// The field takes the text WritePilot typed.
        fn land(&mut self) {
            for t in std::mem::take(&mut self.inserts) {
                self.f.before.push_str(&t);
            }
            self.now += 20;
            self.read();
        }
        fn shown(&self) -> Option<&str> {
            self.s.visible()
        }
        fn count(&self, pred: impl Fn(&Effect) -> bool) -> usize {
            self.log.iter().filter(|e| pred(e)).count()
        }
    }

    fn requested(h: &H) -> usize {
        h.requests().len()
    }

    // Removing closed snapshot semantics would hang after consuming a cancelled partial stream.
    #[test]
    fn window_memory_restores_exact_remainder_without_request_or_old_replies() {
        let mut h = H::new("Thanks for the quick");
        let old = h.ticket();
        h.reply(" reply, I will check");
        h.press(key(SCAN_TAB, NO_MODS));
        h.land();
        let snapshot = h.s.suspend_suggestion().expect("visible remainder");
        assert_eq!(h.shown(), Some(" I will check"));
        h.s.on_focus_lost();
        let fx = h.s.resume_suggestion(h.f.clone(), snapshot, h.now).expect("unchanged source");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Request { .. })));
        h.apply(fx);
        assert_eq!(h.shown(), Some(" I will check"));
        let late = h.s.on_reply(Reply::Word { ticket: old, text: " a late word".into() }, h.now);
        h.apply(late);
        h.reply_to(old, " something different");
        assert_eq!(h.shown(), Some(" I will check"));
        h.press(key(SCAN_TAB, NO_MODS));
        h.land();
        assert_eq!(h.shown(), Some(" will check"));
    }
    #[test]
    fn window_memory_partial_stream_consumption_requests_again_without_hanging() {
        let mut h = H::new("Thanks for the quick");
        let fx = h.s.on_reply(Reply::Word { ticket: h.ticket(), text: " reply with detai".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" reply with detai"));
        let snapshot = h.s.suspend_suggestion().unwrap();
        h.s.on_focus_lost();
        let fx = h.s.resume_suggestion(h.f.clone(), snapshot, h.now).unwrap();
        h.apply(fx);
        let old_count = requested(&h);
        for _ in 0..3 { h.press(key(SCAN_TAB, NO_MODS)); h.land(); }
        assert_eq!(requested(&h), old_count + 1);
        assert_eq!(h.shown(), None);
    }
    #[test]
    fn window_memory_rejects_changed_text_caret_selection_and_access() {
        for change in 0..7 {
            let mut h = H::new("Thanks for the quick");
            h.reply(" reply, I will check");
            let snapshot = h.s.suspend_suggestion().unwrap();
            h.s.on_focus_lost();
            match change {
                0 => h.f.before.push('x'),
                1 => { h.f.before = "Thanks for the".into(); h.f.after = " quick".into(); },
                2 => h.f.has_selection = true,
                3 => h.f.read_only = true,
                4 => h.f.password = true,
                5 => h.f.element += 1,
                _ => h.f.readable = false,
            }
            assert!(h.s.resume_suggestion(h.f.clone(), snapshot, h.now).is_none(), "case {change}");
            assert_eq!(h.shown(), None);
        }
    }

    #[test]
    fn defaults_off_requires_an_explicit_allow_without_disabling_rewrite() {
        let mut f = Field::text(NOTEPAD, 1, "Thanks for the quick reply", "");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        let mut h = H::with(Settings { enabled_by_default: false, ..Default::default() }, f);
        assert_eq!(requested(&h), 0, "hints are off in an inherited app");
        assert!(!h.s.keys().force, "Force also respects the completion whitelist");
        assert!(h.s.keys().rewrite, "automatic default must not turn off Rewrite set by the user");
        let mut settings = h.s.settings().clone();
        settings.rules.set(crate::rules::RuleKey::App("notepad".into()), AppRule { completions: Some(true), ..Default::default() });
        let fx = h.s.set_settings(settings, h.now);
        h.apply(fx);
        assert_eq!(requested(&h), 1);
        assert!(h.s.keys().force, "explicit allowance enables manual completions too");
    }
    #[test]
    fn tab_override_can_enable_acceptance_when_global_tab_default_is_off() {
        let mut settings = Settings { tab_enabled: false, ..Default::default() };
        settings.rules.set(crate::rules::RuleKey::App("notepad".into()), AppRule { tab: Some(true), ..Default::default() });
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Thanks for the quick", ""));
        h.reply(" reply tomorrow");
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        h.land();
        assert_eq!(h.f.before, "Thanks for the quick reply");
    }

    // --- request, show, shorten by accepted text, change on divergence ---

    #[test]
    fn suggestion_is_requested_for_the_field_text_and_shown() {
        let mut h = H::new("Thanks for the quick");
        assert_eq!(requested(&h), 1);
        assert_eq!(h.requests()[0].1.text(), "Thanks for the quick");
        h.reply(" reply, I will check");
        assert_eq!(h.shown(), Some(" reply, I will check"));
        assert!(h.log.contains(&Effect::Show { text: " reply, I will check".into() }));
    }

    #[test]
    fn a_space_typed_and_erased_brings_the_hint_back_at_once_without_asking_again() {
        // a space typed and erased made the suggested text twitch for a moment
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        h.type_text(" ");
        assert_eq!(h.shown(), Some("reply, I will check"));
        let (asked, at) = (requested(&h), h.log.len());
        h.now += 40;
        h.f.before.pop();
        h.read();
        assert_eq!(h.shown(), Some(" reply, I will check"));
        assert_eq!(h.log[at..], [Effect::Show { text: " reply, I will check".into() }]);
        assert_eq!(requested(&h), asked);
        // and once more forward: the space is the suggestion's own again
        h.type_text(" r");
        assert_eq!(h.shown(), Some("eply, I will check"));
    }

    #[test]
    fn a_space_told_before_the_caret_moves_keeps_the_hint_without_asking_again() {
        // Telegram: on a space another text was offered for 0.1 s;
        // Qt tells the typed space after the unmoved caret for one reading, then before it
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        let (asked, at) = (requested(&h), h.log.len());
        h.now += 10;
        h.s.on_key_typed();
        h.f.after.push(' ');
        h.read();
        assert_eq!(h.log.len(), at, "the early reading changes nothing: {:?}", &h.log[at..]);
        h.now += 10;
        h.f.after.clear();
        h.f.before.push(' ');
        h.read();
        assert_eq!(h.log[at..], [Effect::Show { text: "reply, I will check".into() }]);
        assert_eq!(requested(&h), asked, "no answer for the text with the space after the caret");
        assert_eq!(h.s.held_readings(), 1);
    }

    #[test]
    fn text_after_the_caret_read_twice_is_taken_as_it_is() {
        // held once only; text that really stands after the caret (an undo, a program) is taken on the
        // next reading
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        let at = h.log.len();
        h.s.on_key_typed();
        h.f.after.push_str("\nnote");
        h.now += 10;
        h.read();
        assert_eq!(h.log.len(), at);
        h.now += 150;
        h.read();
        assert_eq!(h.log[at], Effect::Hide(HideReason::TextChanged), "the same reading again is the field's text");
        assert_eq!(h.s.held_readings(), 1);
    }

    #[test]
    fn text_after_the_caret_without_a_key_is_taken_at_once() {
        // an accessibility event with text after the caret and no key before it has no reading after a
        // key to follow it; held, the change waited for the next event
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        let at = h.log.len();
        h.f.after.push_str(" note");
        h.now += 10;
        h.read();
        assert_eq!(h.log.get(at), Some(&Effect::Hide(HideReason::TextChanged)), "the field's text is taken: {:?}", &h.log[at..]);
        assert_eq!(h.s.held_readings(), 0);
    }

    #[test]
    fn one_key_holds_one_reading() {
        // a second, different early reading before the next key is taken as it is (no reading after the
        // key is left to follow it)
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        let at = h.log.len();
        h.s.on_key_typed();
        h.f.after.push(' ');
        h.now += 10;
        h.read();
        assert_eq!(h.log.len(), at);
        h.f.after.push('x');
        h.now += 10;
        h.read();
        assert_eq!(h.log.get(at), Some(&Effect::Hide(HideReason::TextChanged)), "{:?}", &h.log[at..]);
        assert_eq!(h.s.held_readings(), 1);
    }

    #[test]
    fn a_letter_off_the_hint_erased_brings_the_dropped_hint_back_at_once() {
        // the space was not the suggestion's, it dropped it; erased, the text is where the suggestion
        // was made and it comes back without waiting for the model
        let mut h = H::new("In the morning the cat");
        h.reply("s are great");
        h.type_text(" ");
        assert_eq!(h.shown(), None);
        assert!(h.log.contains(&Effect::Hide(HideReason::TextChanged)), "{:?}", h.log);
        let pending = h.ticket();
        let (asked, at) = (requested(&h), h.log.len());
        h.now += 40;
        h.f.before.pop();
        h.read();
        assert_eq!(h.shown(), Some("s are great"));
        assert_eq!(h.log[at..], [Effect::Cancel { ticket: pending }, Effect::Show { text: "s are great".into() }]);
        assert_eq!(requested(&h), asked);
        // the late answer to the cancelled request changes nothing
        h.reply_to(pending, " is asleep");
        assert_eq!(h.shown(), Some("s are great"));
        // a click elsewhere forgets it: erasing after that asks the model
        h.type_text("x");
        h.f = Field::text(NOTEPAD, 1, "In the morning the ca", "tx");
        h.read();
        h.f = Field::text(NOTEPAD, 1, "In the morning the c", "tx");
        h.read();
        assert_eq!(h.shown(), None);
    }

    /// A suggestion made before the field was emptied (a message sent) does not come back when the
    /// same text is typed again (another chat of the same window).
    #[test]
    fn a_hint_dropped_before_the_field_was_emptied_does_not_come_back() {
        let mut h = H::new("In the morning the cat");
        h.reply("s are great");
        h.type_text(" ");
        assert_eq!(h.shown(), None);
        h.now += 40;
        h.f = Field::text(NOTEPAD, 1, "", "");
        h.read();
        h.now += 40;
        h.f = Field::text(NOTEPAD, 1, "In the morning the cat", "");
        h.read();
        assert_eq!(h.shown(), None, "{:?}", h.log);
    }

    #[test]
    fn a_caret_moved_within_the_same_text_is_told_from_typing() {
        // a typed letter lets the window replace the hint in place, a click hides it at once
        let settings = Settings { complete_inside: true, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Thanks for the quick", ""));
        h.reply(" reply");
        h.f = Field::text(NOTEPAD, 1, "Thanks for the", " quick");
        h.read();
        assert!(h.log.contains(&Effect::Hide(HideReason::CaretMoved)), "{:?}", h.log);
        // inside the text a suggestion comes after typing at the new place
        h.type_text(" v");
        h.reply("ery");
        h.f = Field::text(NOTEPAD, 1, "Thanks for the vx", " quick");
        h.read();
        assert!(h.log.contains(&Effect::Hide(HideReason::TextChanged)), "{:?}", h.log);
    }

    #[test]
    fn a_suggestion_that_copies_the_text_is_not_shown() {
        // the model began the text again after its end
        let sample = "Мы по-прежнему поливаем его каждое утро? Фото с балкона, первый снимок — куст молодой, просто начал выпускать листья, на втором я пересадил куст. Третий снимок из нашего сада. ";
        let mut h = H::new(sample);
        assert_eq!(requested(&h), 1);
        let t = h.ticket();
        // the words come one by one: the first three («по-прежнему» is two) stand in the text with more after them,
        // so they wait instead of showing for a moment; the fourth makes the copy
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: "Мы по-прежнему".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), None);
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: "Мы по-прежнему поливаем".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), None);
        h.reply("Мы по-прежнему поливаем его каждое");
        assert_eq!(h.shown(), None);
        assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { .. } | Effect::Hide(_))), "{:?}", h.log);
        // words that leave the text behind are shown as they come
        let mut h = H::new(sample);
        let t = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: "Мы по-прежнему не".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some("Мы по-прежнему не"));
        // a continuation without a copy is shown
        let mut h = H::new(sample);
        h.reply("Там видно, что он не реагирует");
        assert_eq!(h.shown(), Some("Там видно, что он не реагирует"));
    }

    #[test]
    fn a_copy_never_flashes_on_screen() {
        // a real log: hints hidden as `Copy` 28–62 ms after they appeared
        let typed = "привет, что делаешь сегодня и как ";
        let mut h = H::new(typed);
        let t = h.ticket();
        // the model starts the text again: its first word waits, so nothing is shown before the copy is complete
        for part in [" Привет", " Привет, что", " Привет, что делаешь"] {
            let fx = h.s.on_reply(Reply::Word { ticket: t, text: part.into() }, h.now);
            h.apply(fx);
            assert_eq!(h.shown(), None, "{part}");
        }
        h.reply(" Привет, что делаешь сегодня");
        assert_eq!(h.shown(), None);
        assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { .. } | Effect::Hide(_))), "{:?}", h.log);
        // the model's own words before a copy stay as they were shown, and the answer ends there
        let mut h = H::new(typed);
        let t = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: " день, а".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" день, а"));
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: " день, а что делаешь сегодня и".into() }, h.now);
        assert!(fx.contains(&Effect::Cancel { ticket: t }), "{fx:?}");
        h.apply(fx);
        assert_eq!(h.shown(), Some(" день, а"));
        assert!(!h.log.iter().any(|e| matches!(e, Effect::Hide(_))), "{:?}", h.log);
        // a first word that is not in the text shows at once
        let mut h = H::new(typed);
        let t = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: " проходит".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" проходит"));
    }

    #[test]
    fn partial_copy_streams_from_actual_word_events_never_request_show() {
        // Word events saved from a real Qwen run: a completed word boundary
        // can carry the next token's unfinished word, unlike the old whole-word tests.
        for space in [false, true] {
            let source = format!("Я проверил сборку на ноутбуке. Подсказки появляются быстро, но иногда не по смыслу. Завтра посмотрю ещё раз.{}", if space { " " } else { "" });
            let lead = if space { "" } else { " " };
            let mut h = H::new(&source);
            let ticket = h.ticket();
            for part in ["Я провер", "Я проверил сбор", "Я проверил сборку на", "Я проверил сборку на но", "Я проверил сборку на ноутбуке."] {
                let fx = h.s.on_reply(Reply::Word { ticket, text: format!("{lead}{part}") }, h.now);
                h.apply(fx);
                assert_eq!(h.shown(), None, "{space}: {part}");
                assert_eq!(h.press(tab()), awaits_hint());
            }
            h.reply_to(ticket, &format!("{lead}Я проверил сборку на ноутбуке."));
            assert_eq!(h.shown(), None);
            assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { .. } | Effect::Hide(_) | Effect::Insert { .. })), "{:?}", h.log);
        }
    }

    #[test]
    fn partial_copy_instruction_stream_waits_but_divergence_and_done_can_show() {
        let settings = Settings { instructions: "I write mostly in Russian and live in the United States.".into(), ..Settings::default() };
        let field = Field::text(NOTEPAD, 1, "We finished the report yesterday.", "");
        let mut h = H::with(settings, field);
        let ticket = h.ticket();
        for part in [" I wr", " I write mos", " I write mostly"] {
            let fx = h.s.on_reply(Reply::Word { ticket, text: part.into() }, h.now);
            h.apply(fx);
            assert_eq!(h.shown(), None, "{part}");
            assert_not_taken(h.press(tab()));
        }
        h.reply_to(ticket, " I write mostly");
        assert_eq!(h.shown(), None);
        assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { .. } | Effect::Insert { .. })));

        let mut h = H::new("Я проверил сборку на ноутбуке. Подсказки появляются быстро.");
        let ticket = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket, text: " Я провер".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), None);
        let fx = h.s.on_reply(Reply::Word { ticket, text: " Я проверяю новые".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" Я проверяю новые"), "divergence is offered immediately");

        let mut h = H::new("Я проверил сборку на ноутбуке. Подсказки появляются быстро.");
        h.reply(" Я провер");
        assert_eq!(h.shown(), Some(" Я провер"), "Done retains existing short-answer policy");
        let mut h = H::new("Hi Anna, I read the report and sent the notes to the team, see you at the");
        let ticket = h.ticket();
        for part in [" meeting with th", " meeting with the", " meeting with their"] {
            let fx = h.s.on_reply(Reply::Word { ticket, text: part.into() }, h.now);
            h.apply(fx);
            assert_eq!(h.shown(), Some(part), "M1 common-word control");
        }
    }

    #[test]
    fn partial_copy_of_short_instruction_last_word_never_requests_show() {
        for (instructions, fragments) in [
            ("Write clearly", ["Wri", "Write clea", "Write clearly"]),
            ("Write clearly today", ["Write clea", "Write clearly tod", "Write clearly today"]),
        ] {
            let settings = Settings { instructions: instructions.into(), ..Settings::default() };
            let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We finished the report yesterday.", ""));
            let ticket = h.ticket();
            for part in fragments {
                let fx = h.s.on_reply(Reply::Word { ticket, text: part.into() }, h.now);
                h.apply(fx);
                assert_eq!(h.shown(), None, "{instructions}: {part}");
                assert_not_taken(h.press(tab()));
            }
            h.reply_to(ticket, instructions);
            assert_eq!(h.shown(), None);
            assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { .. } | Effect::Insert { .. })));
        }
    }

    #[test]
    fn partial_copy_wait_ends_when_a_delimiter_completes_a_different_word() {
        for (part, shown) in [(" Я провер ", " Я провер"), (" Я провер,", " Я провер,")] {
            let mut h = H::new("Я проверил сборку на ноутбуке. Подсказки появляются быстро.");
            let ticket = h.ticket();
            let fx = h.s.on_reply(Reply::Word { ticket, text: " Я провер".into() }, h.now);
            h.apply(fx);
            assert_eq!(h.shown(), None);
            let fx = h.s.on_reply(Reply::Word { ticket, text: part.into() }, h.now);
            h.apply(fx);
            assert_eq!(h.shown(), Some(shown), "explicit boundary: {part:?}");
        }
        let settings = Settings { length: CompletionLength::Short, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Я проверил сборку на ноутбуке.", ""));
        let ticket = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket, text: " Я проверил сбор ".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" Я проверил сбор"), "the length cap must preserve the completed-word boundary");
    }

    #[test]
    fn about_you_echo_is_never_shown_or_accepted_even_with_the_short_word_limit() {
        for length in [CompletionLength::Short, CompletionLength::Medium, CompletionLength::Long] {
            for (instructions, parts) in [
                ("Я пишу преимущественно на русском языке. Предпочитаю краткость.", [" Я", " Я пишу", " Я пишу преимущественно"]),
                ("I write concise technical notes. Use simple words.", [" I", " I write", " I write concise"]),
            ] {
                let settings = Settings { instructions: instructions.into(), length, ..Settings::default() };
                let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Сегодня мы обсуждаем импровизацию.", ""));
                let ticket = h.ticket();
                for part in parts {
                    let fx = h.s.on_reply(Reply::Word { ticket, text: part.into() }, h.now);
                    h.apply(fx);
                    assert_eq!(h.shown(), None, "{length:?}: {part}");
                    assert_not_taken(h.press(tab()));
                }
                h.reply_to(ticket, parts[2]);
                assert_eq!(h.shown(), None);
                assert!(h.log.contains(&Effect::Cancel { ticket }));
                assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { .. } | Effect::Insert { .. })));
                // A finished short answer can arrive without any Word events.
                let fx = h.s.on_command(Command::Force, h.now);
                h.apply(fx);
                h.reply(parts[2]);
                assert_eq!(h.shown(), None);
            }
        }
    }

    #[test]
    fn an_app_instruction_echo_is_cut_after_the_visible_original_continuation() {
        let mut settings = Settings { length: CompletionLength::Long, ..Settings::default() };
        settings.rules.set(RuleKey::App("notepad".into()), AppRule { instructions: "Use plain short sentences in replies.".into(), ..AppRule::default() });
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
        let ticket = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket, text: " tomorrow".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" tomorrow"));
        let fx = h.s.on_reply(Reply::Word { ticket, text: " tomorrow. Use plain short sentences".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" tomorrow"));
        assert!(h.log.contains(&Effect::Cancel { ticket }));
        h.reply_to(ticket, " tomorrow. Use plain short sentences in replies");
        assert_eq!(h.shown(), Some(" tomorrow"));
    }

    #[test]
    fn instruction_echo_is_found_before_the_short_completion_limit_cuts_its_evidence() {
        for streamed in [false, true] {
            let settings = Settings {
                instructions: "Use plain short sentences.".into(),
                length: CompletionLength::Short,
                ..Settings::default()
            };
            let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
            if streamed {
                let fx = h.s.on_reply(Reply::Word { ticket: h.ticket(), text: " tomorrow".into() }, h.now);
                h.apply(fx);
                assert_eq!(h.shown(), Some(" tomorrow"));
            }
            h.reply(" tomorrow. Use plain short sentences");
            assert_eq!(h.shown(), streamed.then_some(" tomorrow"), "the word limit must not hide the echo evidence");
            assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { text } if text.contains("Use"))));
        }
    }

    #[test]
    fn complete_two_word_instruction_echo_is_not_shown() {
        for app_instruction in [false, true] {
            let mut settings = Settings::default();
            if app_instruction {
                settings.instructions = "Match the author's tone.".into();
                settings.rules.set(RuleKey::App("notepad".into()), AppRule { instructions: "Be concise.".into(), ..AppRule::default() });
            } else {
                settings.instructions = "Be concise.".into();
            }
            for streamed in [false, true] {
                let mut h = H::with(settings.clone(), Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
                if streamed {
                    let ticket = h.ticket();
                    for part in [" Be", " Be concise"] {
                        let fx = h.s.on_reply(Reply::Word { ticket, text: part.into() }, h.now);
                        h.apply(fx);
                        assert_eq!(h.shown(), None, "{part}");
                    }
                }
                h.reply(" Be concise.");
                assert_eq!(h.shown(), None);
                assert_eq!(h.press(tab()), Decision::Pass);
                assert!(h.inserts.is_empty());
            }
        }
    }

    #[test]
    fn one_instruction_word_or_two_interior_words_are_not_banned() {
        for (instruction, answer, shown) in [
            ("Concise.", " concise", " concise"),
            ("Please be concise when appropriate.", " Be concise.", " Be concise"),
            ("Be concise.", " concise and clear", " concise and clear"),
        ] {
            let settings = Settings { instructions: instruction.into(), ..Settings::default() };
            let mut h = H::with(settings, Field::text(NOTEPAD, 1, "The final response should be", ""));
            h.reply(answer);
            assert_eq!(h.shown(), Some(shown), "{instruction}: {answer}");
        }
    }

    #[test]
    fn an_instruction_echo_beyond_the_visible_limit_does_not_slice_past_the_displayed_text() {
        let settings = Settings {
            instructions: "Use plain short sentences.".into(),
            length: CompletionLength::Short,
            ..Settings::default()
        };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
        h.reply(" tomorrow in town. Use plain short sentences");
        assert_eq!(h.shown(), Some(" tomorrow in town"));
    }

    #[test]
    fn instruction_echo_prefix_is_cut_when_the_engine_stops_at_its_word_limit() {
        let generated = " tomorrow, Use plain short sentences";
        let (words, sentence_end, cut) = crate::text::scan_words_max(generated, 3);
        assert_eq!(words, 3);
        assert!(!sentence_end);
        let from_engine = &generated[..cut];
        assert_eq!(from_engine, " tomorrow, Use plain", "the actual engine word cutter stops here");
        for (answer, own) in [(from_engine, " tomorrow,"), (" tomorrow. Use plain", " tomorrow")] {
            for streamed in [false, true] {
                let settings = Settings { instructions: "Use plain short sentences.".into(), length: CompletionLength::Short, ..Settings::default() };
                let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
                if streamed {
                    let ticket = h.ticket();
                    let fx = h.s.on_reply(Reply::Word { ticket, text: own.into() }, h.now);
                    h.apply(fx);
                    let fx = h.s.on_reply(Reply::Word { ticket, text: answer.into() }, h.now);
                    h.apply(fx);
                    assert_eq!(h.shown(), Some(own));
                }
                h.reply(answer);
                assert_eq!(h.shown(), streamed.then_some(own));
                assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { text } if text.contains("Use"))));
            }
        }
    }

    #[test]
    fn a_finished_instruction_prefix_is_held_even_without_an_original_prefix() {
        let settings = Settings { instructions: "Use plain short sentences.".into(), ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
        h.reply(" Use plain");
        assert_eq!(h.shown(), None);
        assert_eq!(h.press(tab()), Decision::Pass);
    }

    #[test]
    fn a_full_unsegmented_cjk_instruction_is_not_a_shared_single_word() {
        for instruction in ["请用中文简短回答。", "日本語で簡潔に答えてください。"] {
            let settings = Settings { instructions: instruction.into(), ..Settings::default() };
            let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
            h.reply(&format!(" {instruction}"));
            assert_eq!(h.shown(), None, "{instruction}");
            assert_eq!(h.press(tab()), Decision::Pass);
        }
        let settings = Settings { instructions: "请用中文简短回答。".into(), ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We can discuss improvisation", ""));
        h.reply(" 中文");
        assert_eq!(h.shown(), Some(" 中文"), "sharing a short CJK word is not copying the whole instruction");
    }

    #[test]
    fn sharing_instruction_words_does_not_block_a_different_continuation() {
        let settings = Settings { instructions: "I write concise technical notes.".into(), ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "When a thought occurs", ""));
        let ticket = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket, text: " I".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), None);
        let fx = h.s.on_reply(Reply::Word { ticket, text: " I usually".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" I usually"));
        h.reply(" I usually jot it down");
        assert_eq!(h.shown(), Some(" I usually jot it down"));
    }

    #[test]
    fn a_suggestion_that_repeats_the_end_of_the_text_is_not_shown() {
        let mut h = H::new("Figma обновила 03/12. ");
        assert_eq!(requested(&h), 1);
        h.reply("03/12.");
        assert_eq!(h.shown(), None);
        assert!(!h.log.iter().any(|e| matches!(e, Effect::Show { .. })));
        // a continuation inside a word is shown
        let mut h = H::new("Ну ты и шутник, ха-ха");
        h.reply("-ха");
        assert_eq!(h.shown(), Some("-ха"));
    }

    #[test]
    fn typing_the_suggestions_own_letters_shortens_it_without_asking_the_model() {
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        h.type_text(" rep");
        assert_eq!(h.shown(), Some("ly, I will check"));
        assert_eq!(requested(&h), 1, "no new request while the user types the suggestion");
        assert!(h.log.contains(&Effect::Show { text: "ly, I will check".into() }));
    }

    #[test]
    fn a_different_letter_replaces_the_suggestion_with_a_new_request() {
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        h.type_text(" a");
        assert_eq!(h.shown(), None);
        assert_eq!(requested(&h), 2, "' ' shortened the suggestion, 'a' diverged and asked again");
        assert_eq!(h.requests().last().unwrap().1.typed, "Thanks for the quick a");
        h.reply("nswer");
        assert_eq!(h.shown(), Some("nswer"));
    }

    #[test]
    fn exhausted_suggestion_asks_for_the_next_one() {
        let mut h = H::new("See you at the");
        h.reply(" office");
        h.type_text(" office");
        assert_eq!(h.shown(), None);
        assert_eq!(requested(&h), 2);
        assert_eq!(h.requests()[1].1.typed, "See you at the office");
    }

    #[test]
    fn autocorrect_that_changed_typed_text_resets_instead_of_shortening() {
        // the user typed "dont", the suggestion is " know"; the app turns "dont" + space into "don't "
        let mut h = H::new("I really dont");
        h.reply(" know what to say");
        h.now += 40;
        h.gate.decide(key(0x39, NO_MODS), h.now); // space
        h.f.before = "I really don't ".into();
        h.read();
        assert_eq!(h.shown(), None, "the field holds something other than the suggestion's letters");
        assert_eq!(h.requests().last().unwrap().1.typed, "I really don't ");
        assert_eq!(h.s.keys().offered, None);
    }

    #[test]
    fn shortening_goes_by_the_field_text_not_by_the_key() {
        // the key pressed was a letter of the suggestion, but the field took nothing yet: nothing shortens
        let mut h = H::new("Meet me near the");
        h.reply(" station");
        h.now += 40;
        h.gate.decide(key(LETTER, NO_MODS), h.now);
        h.read();
        assert_eq!(h.shown(), Some(" station"));
        assert_eq!(requested(&h), 1);
    }

    #[test]
    fn dead_key_composition_hides_releases_keys_and_shortens_by_the_committed_letter() {
        let mut h = H::new("Let us meet at the caf");
        h.reply("é au coin");
        assert!(h.s.keys().offered.is_some());
        // dead key ´ pressed: the field reports a composition
        h.now += 40;
        h.gate.decide(key(0x28, NO_MODS), h.now);
        h.f.composing = true;
        h.f.before.push('´');
        h.read();
        assert_eq!(h.shown(), None);
        assert_eq!(h.s.keys().offered, None, "no suggestion key is swallowed during a composition");
        assert_eq!(h.press(tab()), Decision::Pass, "Tab goes to the application while composing");
        assert_eq!(h.s.silence(), Some(Silence::Composing));
        // e completes é
        h.f.composing = false;
        h.f.before = "Let us meet at the café".into();
        h.read();
        assert_eq!(h.shown(), Some(" au coin"));
        assert_eq!(requested(&h), 1);
    }

    #[test]
    fn input_method_composition_never_lets_suggestion_keys_be_swallowed() {
        let mut h = H::new("Привет, как у тебя");
        h.reply(" дела?");
        for _ in 0..3 {
            h.now += 40;
            h.gate.decide(key(LETTER, NO_MODS), h.now);
            h.f.composing = true;
            h.f.before.push('n');
            h.read();
            assert_eq!(h.s.keys().offered, None);
            assert_eq!(h.press(tab()), Decision::Pass);
            assert_eq!(h.press(key(SCAN_ABOVE_TAB, NO_MODS)), Decision::Pass);
            assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Pass);
        }
        assert_eq!(h.count(|e| matches!(e, Effect::Insert { .. })), 0);
    }

    #[test]
    fn key_rule_itself_refuses_suggestion_keys_while_composing() {
        // The snapshot must not offer the suggestion while the field is composing, even if the suggestion is
        // still marked visible (the hide reaching the screen later than the composition, or a future path that
        // forgets to hide): the shortening rule is checked on the field, not on what is drawn.
        let mut h = H::new("Привет, как у тебя");
        h.reply(" дела?");
        assert!(h.s.keys().offered.is_some());
        h.s.cur.as_mut().unwrap().field.composing = true;
        assert!(h.s.shown.as_ref().unwrap().visible, "the suggestion is still marked visible");
        let k = h.s.keys();
        assert_eq!(k.offered, None, "Tab, the key above Tab and Esc are not swallowed while composing");
        assert!(!k.force && !k.rewrite);
        h.gate.publish(k);
        for scan in [SCAN_TAB, SCAN_ABOVE_TAB, SCAN_ESC] {
            assert_eq!(h.gate.decide(key(scan, NO_MODS), h.now), Decision::Pass);
        }
    }

    #[test]
    fn unknown_field_state_releases_the_keys() {
        let mut h = H::new("We will send the");
        h.reply(" contract today");
        h.f.readable = false;
        h.read();
        assert_eq!(h.s.keys().offered, None);
        assert_eq!(h.s.silence(), Some(Silence::NoAccess));
        assert_eq!(h.press(tab()), Decision::Pass);
    }

    #[test]
    fn readable_read_only_fields_never_show_suggestions() {
        let mut h = H::new("We will send the");
        h.reply(" contract today");
        h.f.read_only = true;
        h.read();
        assert_eq!(h.s.silence(), Some(Silence::NoAccess));
        assert_eq!(h.shown(), None);
        assert_eq!(h.s.keys().offered, None);
    }

    #[test]
    fn read_only_fields_keep_late_word_and_done_hidden_until_editable_again() {
        for done in [false, true] {
            for already_shown in [false, true] {
                let mut h = H::new("We will send the");
                let ticket = h.ticket();
                if already_shown {
                    let fx = h.s.on_reply(Reply::Word { ticket, text: " contract".into() }, h.now);
                    h.apply(fx);
                    assert_eq!(h.shown(), Some(" contract"));
                }
                h.f.read_only = true;
                h.read();
                let at = h.log.len();
                let reply = if done {
                    Reply::Done { ticket, text: " contract today".into() }
                } else {
                    Reply::Word { ticket, text: " contract today".into() }
                };
                let fx = h.s.on_reply(reply, h.now);
                h.apply(fx);
                assert_eq!(h.shown(), None, "done={done}, already_shown={already_shown}");
                assert!(!h.log[at..].iter().any(|e| matches!(e, Effect::Show { .. })));
                assert_eq!(h.s.keys().offered, None);
                assert_eq!(h.s.silence(), Some(Silence::NoAccess));

                // A temporary read-only state uses the same resume policy as composition: retain the answer,
                // but offer it only after a fresh reading confirms the unchanged field is editable again.
                let requests = requested(&h);
                h.f.read_only = false;
                h.now += crate::keys::RECHECK_MS;
                h.read();
                assert_eq!(h.shown(), Some(" contract today"));
                assert!(h.s.keys().offered.is_some());
                assert_eq!(requested(&h), requests);
            }
        }
    }

    // --- Tab takes a word, the key above Tab takes all ---

    #[test]
    fn tab_accepts_the_next_word_and_the_rest_stays() {
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        assert_eq!(h.inserts, vec![" reply,".to_string()]);
        assert_eq!(h.shown(), Some(" I will check"));
        h.land();
        assert_eq!(h.f.before, "Thanks for the quick reply,");
        assert_eq!(h.shown(), Some(" I will check"));
        assert_eq!(requested(&h), 1);
    }

    #[test]
    fn trailing_space_option_adds_a_space_after_the_word() {
        let settings = Settings { trailing_space: true, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Thanks for the quick", ""));
        h.reply(" reply now");
        h.press(tab());
        assert_eq!(h.inserts, vec![" reply ".to_string()]);
        h.land();
        assert_eq!(h.shown(), Some("now"));
        h.press(tab());
        assert_eq!(h.inserts, vec!["now ".to_string()], "after the last word a space is added");
        h.land();
        assert_eq!(h.f.before, "Thanks for the quick reply now ");
        assert_eq!(h.shown(), None);
        assert_eq!(requested(&h), 2, "used up: the next suggestion is requested");
        // without the option no space is added
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply");
        h.press(tab());
        assert_eq!(h.inserts, vec![" reply".to_string()]);
    }

    #[test]
    fn key_above_tab_accepts_the_whole_suggestion() {
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        assert!(matches!(h.press(key(SCAN_ABOVE_TAB, NO_MODS)), Decision::Swallow(Some(Command::AcceptAll { .. }))));
        assert_eq!(h.inserts, vec![" reply, I will check".to_string()]);
        h.land();
        assert_eq!(h.shown(), None);
        assert_eq!(h.requests().last().unwrap().1.typed, "Thanks for the quick reply, I will check");
    }

    #[test]
    fn double_tab_takes_two_words_then_the_end_then_tab_goes_to_the_application() {
        let mut h = H::new("Please find attached the");
        h.reply(" signed contract");
        // two fast Tabs before the field shows anything
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(_))));
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(_))));
        assert_eq!(h.inserts, vec![" signed".to_string(), " contract".to_string()]);
        assert_eq!(h.press(tab()), Decision::Pass, "the suggestion is used up: the third Tab is the application's");
        h.land();
        assert_eq!(h.f.before, "Please find attached the signed contract");
        assert_eq!(h.count(|e| matches!(e, Effect::SendKey(_))), 0);
        assert_eq!(requested(&h), 2);
    }

    /// A tab inside an answer is text, and Tab takes it word by word with the tab as a word boundary
    /// (`very⇥cool.` → `very`, then `⇥cool`).
    #[test]
    fn a_suggestion_with_a_tab_is_shown_and_taken_word_by_word() {
        let mut h = H::new("The weather today is\t");
        h.reply("very\tcool.");
        assert_eq!(h.shown(), Some("very\tcool"));
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        assert_eq!(h.inserts, vec!["very".to_string()]);
        assert_eq!(h.shown(), Some("\tcool"));
        h.land();
        assert_eq!(h.f.before, "The weather today is\tvery");
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        assert_eq!(h.inserts, vec!["\tcool".to_string()]);
        h.land();
        assert_eq!(h.f.before, "The weather today is\tvery\tcool");
        assert_eq!(h.shown(), None);
        // the trailing-space option joins a plain space to a word, not a tab
        let settings = Settings { trailing_space: true, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Name\tAge\tCity\nBob\t", ""));
        h.reply("25\tNew York");
        h.press(tab());
        assert_eq!(h.inserts, vec!["25".to_string()]);
        // the whole suggestion goes in as it is
        let mut h = H::new("Name\tAge\tCity\nBob\t");
        h.reply("25\tNew York");
        assert!(matches!(h.press(key(SCAN_ABOVE_TAB, NO_MODS)), Decision::Swallow(Some(Command::AcceptAll { .. }))));
        assert_eq!(h.inserts, vec!["25\tNew York".to_string()]);
        // typing the suggestion's own letters, the tab among them, shortens it without a new request
        let mut h = H::new("Name\tAge\tCity\nBob\t");
        h.reply("25\tNew York");
        h.type_text("25\t");
        assert_eq!(h.shown(), Some("New York"));
        assert_eq!(requested(&h), 1);
    }

    #[test]
    fn tab_off_in_the_app_keeps_the_key_above_tab() {
        let mut settings = Settings::default();
        settings.rules.set(RuleKey::App("notepad".into()), AppRule { tab_disabled: true, ..AppRule::default() });
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Thanks for the quick", ""));
        h.reply(" reply");
        assert_eq!(h.press(tab()), Decision::Pass);
        h.read();
        assert!(matches!(h.press(key(SCAN_ABOVE_TAB, NO_MODS)), Decision::Swallow(Some(Command::AcceptAll { .. }))));
        // Tab off everywhere
        let settings = Settings { tab_enabled: false, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Thanks for the quick", ""));
        h.reply(" reply");
        assert_eq!(h.s.keys().offered.unwrap().words, vec![]);
    }

    // --- Esc ---

    #[test]
    fn esc_dismisses_and_pauses_the_field_until_the_pause_ends() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        assert!(matches!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::Dismiss { .. }))));
        assert_eq!(h.shown(), None);
        assert_eq!(h.s.silence(), Some(Silence::EscPause));
        assert_eq!(h.s.silence().unwrap().label_ru(), "пауза по Esc");
        // re-reads during the pause ask nothing
        h.now += 1000;
        h.read();
        assert_eq!(requested(&h), 1);
        assert_eq!(h.press(tab()), Decision::Pass, "«Esc, then Tab»: an ordinary Tab");
        // after the pause suggestions resume by themselves
        h.now += ESC_PAUSE_MS;
        let fx = h.s.tick(h.now);
        h.apply(fx);
        assert_eq!(requested(&h), 2);
    }

    #[test]
    fn esc_pause_ends_as_soon_as_typing_goes_on() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        h.press(key(SCAN_ESC, NO_MODS));
        h.type_text(" u");
        assert_eq!(h.s.silence(), None);
        assert_eq!(h.requests().last().unwrap().1.typed, "Could you please send u");
    }

    #[test]
    fn esc_pause_belongs_to_one_field() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        h.press(key(SCAN_ESC, NO_MODS));
        h.f = Field::text(NOTEPAD, 2, "Another field with text", "");
        h.read();
        assert_eq!(h.s.silence(), None);
        assert_eq!(requested(&h), 2);
    }

    #[test]
    fn esc_mode_off_in_app_lasts_until_another_app() {
        let settings = Settings { esc_mode: EscMode::OffInApp, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Could you please send", ""));
        h.reply(" me the file");
        h.press(key(SCAN_ESC, NO_MODS));
        h.now += 60 * 60_000;
        h.f = Field::text(NOTEPAD, 2, "Another notepad field here", "");
        h.read();
        assert_eq!(h.s.silence(), Some(Silence::AppOff), "still off in the same app, any time later");
        h.f = Field::text("WINWORD.EXE", 3, "A Word document text", "");
        h.read();
        assert_eq!(h.s.silence(), None);
        h.f = Field::text(NOTEPAD, 1, "Could you please send", "");
        h.read();
        assert_eq!(h.s.silence(), None, "switching apps ended it");
    }

    #[test]
    fn esc_mode_leave_alone_does_not_swallow_esc() {
        let settings = Settings { esc_mode: EscMode::Ignore, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Could you please send", ""));
        h.reply(" me the file");
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Pass);
    }

    #[test]
    fn esc_without_a_suggestion_goes_to_the_application() {
        let mut h = H::new("Could you please send");
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Pass);
        // a Dismiss that finds nothing visible sends Esc on
        let fx = h.s.on_command(Command::Dismiss { lineage: 99 }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(Chord::new(SCAN_ESC, NO_MODS))]);
    }

    // --- Tab without suggestion, stale suggestion ---

    #[test]
    fn tab_before_the_reply_waits_and_after_an_empty_reply_goes_to_the_application() {
        let mut h = H::new("Could you please send");
        assert_eq!(h.press(tab()), awaits_hint(), "the reply is still coming: Tab waits for it");
        h.reply("");
        assert_eq!(h.shown(), None, "an empty reply shows nothing");
        assert_eq!(h.press(tab()), Decision::Pass);
    }

    #[test]
    fn accept_of_a_suggestion_that_changed_meanwhile_sends_the_key_on() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        let old = h.ticket();
        // the user typed on and a new suggestion came before the swallowed Tab was handled
        h.type_text(" u");
        h.reply("s the report");
        let fx = h.s.on_command(Command::AcceptWord { lineage: old, from: 0, to: 3, space: false }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(Chord::new(SCAN_TAB, NO_MODS))]);
        let fx = h.s.on_command(Command::AcceptAll { lineage: old, from: 0, to: 3 }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(Chord::new(SCAN_ABOVE_TAB, NO_MODS))]);
    }

    #[test]
    fn snapshot_not_rechecked_in_time_lets_tab_through() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        h.now += STALE_MS;
        assert_eq!(h.press(tab()), Decision::Pass);
    }

    #[test]
    fn accepted_words_the_field_never_took_are_dropped() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        h.press(tab());
        h.inserts.clear(); // the application ignored the input
        h.now += STALE_MS;
        h.read();
        assert_eq!(h.shown(), None);
        assert_eq!(requested(&h), 2);
    }

    // --- end of line, inside text by option ---

    #[test]
    fn inside_existing_text_only_with_the_option() {
        let mut h = H::with(Settings::default(), Field::text(NOTEPAD, 1, "We should meet", " tomorrow at noon"));
        assert_eq!(h.s.silence(), Some(Silence::MidText));
        assert_eq!(requested(&h), 0);
        // text on the next lines only: the caret is at the end of its line
        let h2 = H::with(Settings::default(), Field::text(NOTEPAD, 1, "We should meet", "\nSecond paragraph"));
        assert_eq!(h2.s.silence(), None);
        let settings = Settings { complete_inside: true, ..Settings::default() };
        // with the option, after typing at the place
        h = H::with(settings, Field::text(NOTEPAD, 1, "We should mee", " tomorrow at noon"));
        h.type_text("t");
        assert_eq!(requested(&h), 1);
        let p = &h.requests()[0].1;
        assert!(p.stable.contains(" tomorrow at noon".trim()), "the text after the caret is in the request");
        assert!(p.text().ends_with("We should meet"), "the model continues the text before the caret");
    }

    /// Inside the text a suggestion comes
    /// only after typing at that place, never right after a click or an arrow.
    #[test]
    fn inside_the_text_a_suggestion_comes_only_after_typing_at_that_place() {
        let settings = Settings { complete_inside: true, ..Settings::default() };
        let mut s = Suggester::new(settings);
        s.set_speller(crate::typo::tests::speller());
        let text = "Мы закрыли задачу Issues и";
        let mut h = H { s, gate: KeyGate::default(), now: 1000, f: Field::text(NOTEPAD, 1, text, ""), log: Vec::new(), inserts: Vec::new() };
        h.read();
        assert_eq!(requested(&h), 1, "at the end of the text: the usual suggestion");
        // a click inside a correct word: the same text, the caret elsewhere, no key
        h.f = Field::text(NOTEPAD, 1, "Мы закрыли задачу Iss", "ues и");
        h.read();
        assert_eq!(h.s.silence(), Some(Silence::NotTypedHere));
        assert_eq!(requested(&h), 1, "no request after the click");
        h.now += 3_000;
        h.read();
        assert_eq!((requested(&h), h.shown(), fixes_shown(&h)), (1, None, 0), "nothing shows later either");
        // an arrow moves the caret on: still nothing typed here
        h.f = Field::text(NOTEPAD, 1, "Мы закрыли задачу", " Issues и");
        h.read();
        assert_eq!((h.s.silence(), requested(&h)), (Some(Silence::NotTypedHere), 1));
        // typing at the place: the suggestion comes
        h.type_text(" все");
        assert_eq!(h.s.silence(), None);
        assert!(requested(&h) > 1);
        assert!(h.requests().last().unwrap().1.text().ends_with("задачу все"));
        // Backspace and Delete at the caret keep it
        h.f.before = "Мы закрыли задачу вс".into();
        h.read();
        assert_eq!(h.s.silence(), None, "Backspace is an edit at the caret");
        h.f.after = "Issues и".into();
        h.read();
        assert_eq!(h.s.silence(), None, "Delete is an edit at the caret");
        // the caret goes elsewhere: nothing typed there
        h.f = Field::text(NOTEPAD, 1, "Мы закрыли", " задачу всIssues и");
        h.read();
        assert_eq!(h.s.silence(), Some(Silence::NotTypedHere));
        // the end of the line is not inside the text: no typing needed
        h.f = Field::text(NOTEPAD, 1, "Мы закрыли задачу всIssues и", "");
        h.read();
        assert_ne!(h.s.silence(), Some(Silence::NotTypedHere));
    }

    /// The caret put inside «Isseus» (between «Iss» and
    /// «eus») once got «ues и», a continuation of «Iss» repeating the « и» after the caret. The misspelled word under the caret
    /// is checked whole wherever the caret stands, right after a click too; only its fix is offered and `Tab` replaces
    /// the whole word.
    #[test]
    fn a_misspelled_word_under_the_caret_gets_only_its_fix_and_tab_replaces_it_whole() {
        let settings = Settings { complete_inside: true, ..Settings::default() };
        let mut s = Suggester::new(settings);
        s.set_speller(crate::typo::tests::speller());
        let text = "Мы закрыли задачу Isseus и";
        let mut h = H { s, gate: KeyGate::default(), now: 1000, f: Field::text(NOTEPAD, 1, text, ""), log: Vec::new(), inserts: Vec::new() };
        h.read();
        let asked = requested(&h);
        h.f = Field::text(NOTEPAD, 1, "Мы закрыли задачу Iss", "eus и");
        h.read();
        assert_eq!(h.log.last(), Some(&Effect::ShowFix { typed: "Isseus".into(), fix: "Issues".into() }), "{:?}", h.log);
        assert_eq!(requested(&h), asked, "no continuation is asked for");
        assert_eq!(h.shown(), None);
        // the caret moved inside the same word: the same fix, nothing new
        let shown = fixes_shown(&h);
        h.f = Field::text(NOTEPAD, 1, "Мы закрыли задачу Isse", "us и");
        h.read();
        assert_eq!(fixes_shown(&h), shown);
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert_eq!(h.log.last(), Some(&Effect::Replace { delete: 4, after: 2, text: "Issues".into() }));
        assert_eq!(requested(&h), asked);
        // at the start of a misspelled word
        h.f = Field::text(NOTEPAD, 1, "Я напишу тебе ", "превет завтра");
        h.read();
        assert_eq!(h.log.last(), Some(&Effect::ShowFix { typed: "превет".into(), fix: "привет".into() }));
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert_eq!(h.log.last(), Some(&Effect::Replace { delete: 0, after: 6, text: "привет".into() }));
    }

    /// Esc dismisses the fix of the word under the caret for the whole word: a caret moved inside it does not bring it
    /// back.
    #[test]
    fn esc_on_the_fix_of_the_word_under_the_caret_holds_for_the_whole_word() {
        let settings = Settings { complete_inside: true, ..Settings::default() };
        let mut s = Suggester::new(settings);
        s.set_speller(crate::typo::tests::speller());
        let mut h = H { s, gate: KeyGate::default(), now: 1000, f: Field::text(NOTEPAD, 1, "Мы закрыли задачу Iss", "eus и"), log: Vec::new(), inserts: Vec::new() };
        h.read();
        assert_eq!(fixes_shown(&h), 1);
        assert!(matches!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::DismissSwap { .. }))));
        h.f = Field::text(NOTEPAD, 1, "Мы закрыли задачу Isse", "us и");
        h.read();
        assert_eq!(fixes_shown(&h), 1, "{:?}", h.log);
    }

    #[test]
    fn entering_a_field_inside_its_text_waits_for_typing_and_the_force_key_still_asks() {
        let settings = Settings { complete_inside: true, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "We should meet", " tomorrow at noon"));
        assert_eq!((h.s.silence(), requested(&h)), (Some(Silence::NotTypedHere), 0));
        let fx = h.s.on_command(Command::Force, h.now);
        h.apply(fx);
        assert_eq!(requested(&h), 1, "the force key asks at any place");
        // without the option the old silence stays
        let h = H::with(Settings::default(), Field::text(NOTEPAD, 1, "We should meet", " tomorrow at noon"));
        assert_eq!(h.s.silence(), Some(Silence::MidText));
    }

    #[test]
    fn text_after_the_caret_on_its_line_means_no_request_and_no_hint_by_default() {
        // by default a suggestion comes only at the end of a line, never before text on the same line
        let h = H::with(Settings::default(), Field::text(NOTEPAD, 1, "Мы хотели бы обсудить", " после обеда"));
        assert_eq!(h.s.silence(), Some(Silence::MidText));
        assert_eq!(requested(&h), 0);
        assert_eq!(h.shown(), None);
        // Spaces or tabs after the caret are not text: the caret is at the end of what is written.
        let h = H::with(Settings::default(), Field::text(NOTEPAD, 1, "Мы хотели бы обсудить", "   \t"));
        assert_eq!(h.s.silence(), None);
        assert_eq!(requested(&h), 1);
        // The end of a line with more lines below in a multi-line field: a suggestion.
        let h = H::with(Settings::default(), Field::text(NOTEPAD, 1, "первая строка\nвторая строка", "\nтретья строка"));
        assert_eq!(h.s.silence(), None);
        assert_eq!(requested(&h), 1);
        let h = H::with(Settings::default(), Field::text(NOTEPAD, 1, "первая строка", "\r\nвторая строка"));
        assert_eq!(requested(&h), 1);
    }

    // --- length ---

    #[test]
    fn maximum_completion_length_cuts_the_reply() {
        let reply = " one two three four five six seven";
        let mut h = H::new("Count with me please");
        h.reply(reply);
        assert_eq!(h.shown(), Some(" one two three four five six"), "Medium = six words");
        let settings = Settings { length: CompletionLength::Short, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Count with me please", ""));
        h.reply(reply);
        assert_eq!(h.shown(), Some(" one two three"));
        assert!(h.log.iter().any(|e| matches!(e, Effect::Request { max_words: 3, .. })), "the limit goes to the engine");
        // Long: more than six words, and the engine is told so
        let settings = Settings { length: CompletionLength::Long, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Count with me please", ""));
        assert!(matches!(h.log.last(), Some(Effect::Request { max_words: 12, .. })));
        h.reply(" one two three four five six seven eight nine ten");
        assert_eq!(h.shown(), Some(" one two three four five six seven eight nine ten"));
        let mut h = H::new("Count with me please");
        assert!(matches!(h.log.last(), Some(Effect::Request { max_words: 6, .. })));
        h.reply(reply);
    }

    // --- silence rules and force ---

    #[test]
    fn small_fields_and_nearly_empty_fields_stay_silent_but_force_works() {
        let mut f = Field::text("chrome.exe", 1, "how to make a cake", "");
        f.single_line = Some(true);
        let mut h = H::with(Settings::default(), f.clone());
        assert_eq!(h.s.silence(), Some(Silence::SmallField));
        assert_eq!(h.s.silence().unwrap().label_ru(), "маленькое поле");
        assert_eq!(requested(&h), 0);
        assert!(h.s.keys().force);
        assert_eq!(h.press(key(SCAN_ABOVE_TAB, CTRL)), Decision::Swallow(Some(Command::Force)));
        assert_eq!(requested(&h), 1);
        // force lasts while the user stays in the field
        h.reply(" at home");
        h.type_text(" x");
        assert_eq!(requested(&h), 2);
        // a search box
        let mut f = Field::text("chrome.exe", 2, "weather in lisbon today", "");
        f.search = true;
        assert_eq!(H::with(Settings::default(), f).s.silence(), Some(Silence::SmallField));
        // Automatic suggestions start at two actual words; a single word stays silent.
        let mut h = H::new("Hi");
        assert_eq!(h.s.silence(), Some(Silence::FewWords));
        assert_eq!(requested(&h), 0);
        h.type_text(" t");
        assert_eq!(requested(&h), 1, "two words: suggestions start");
        assert_eq!(h.requests()[0].1.typed, "Hi t");
        let h = H::new("Hi there friend");
        assert_eq!(requested(&h), 1, "three words still request a suggestion");
        let mut h = H::new("Hi");
        h.press(key(SCAN_ABOVE_TAB, CTRL));
        assert_eq!(requested(&h), 1, "force works in a short nonempty field");
    }

    #[test]
    fn empty_fields_never_request_a_completion_even_when_forced() {
        for app in [NOTEPAD, "ChatGPT.exe", "chrome.exe", "Code.exe"] {
            for (before, after) in [("", ""), (" \t\n", "\r\n\u{a0}"), ("", "   ")] {
                let mut field = Field::text(app, 1, before, after);
                field.editor_area = EditorArea::Chat;
                let mut h = H::with(Settings::default(), field);
                let fx = h.s.on_command(Command::Force, h.now);
                h.apply(fx);
                assert_eq!(requested(&h), 0, "{app}: {before:?} | {after:?}");
                assert_eq!(h.shown(), None);
                assert_eq!(h.press(tab()), Decision::Pass);
            }
        }
    }

    #[test]
    fn automatic_two_word_minimum_does_not_count_a_word_split_by_the_caret_twice() {
        let settings = Settings { complete_inside: true, ..Settings::default() };
        for (before, after, requests) in [
            ("hel", "lo", 0),
            ("hello ", "world", 1),
            ("hello", " world", 1),
            ("hel", "lo world", 1),
            ("hello\u{a0}", "world", 1),
            ("hello", "\u{2003}world", 1),
            ("hel", "lo\u{2003}", 0),
        ] {
            // the last character typed at the place: inside the text a suggestion comes only after typing
            let (last, _) = before.char_indices().next_back().unwrap();
            let field = Field::text(NOTEPAD, 1, &before[..last], after);
            let mut h = H::with(settings.clone(), field);
            h.type_text(&before[last..]);
            assert_eq!(requested(&h), requests, "{before:?} | {after:?}");
        }
    }

    #[test]
    fn clearing_a_forced_field_cancels_its_reply_and_does_not_restart_it() {
        for cleared in ["", " \n\t"] {
            let mut h = H::new("An unfinished thought");
            let fx = h.s.on_command(Command::Force, h.now);
            h.apply(fx);
            let ticket = h.ticket();
            let fx = h.s.on_reply(Reply::Word { ticket, text: " continues".into() }, h.now);
            h.apply(fx);
            assert_eq!(h.shown(), Some(" continues"));
            let requests = requested(&h);
            h.f.before = cleared.into();
            h.now += 40;
            h.read();
            assert_eq!(h.shown(), None);
            assert_eq!(requested(&h), requests, "a forced empty field must not ask again");
            h.reply_to(ticket, " continues in another direction");
            let fx = h.s.on_screen(NOTEPAD, None, 1, "Synthetic context on screen", h.now);
            h.apply(fx);
            h.read();
            assert_eq!(h.shown(), None);
            assert_eq!(requested(&h), requests);
            assert_eq!(h.press(tab()), Decision::Pass);
            assert!(h.inserts.is_empty());
        }
    }

    #[test]
    fn password_fields_password_managers_and_excluded_apps() {
        let mut f = Field::text("chrome.exe", 1, "secret words go here", "");
        f.password = true;
        let mut h = H::with(Settings::default(), f);
        assert_eq!(h.s.silence(), Some(Silence::Password));
        let k = h.s.keys();
        assert!(!k.force && !k.rewrite && !k.toggle_app && k.offered.is_none());
        assert_eq!(h.press(key(SCAN_ABOVE_TAB, CTRL)), Decision::Pass);
        let h = H::with(Settings::default(), Field::text("KeePassXC.exe", 1, "some notes in the vault", ""));
        assert_eq!(h.s.silence(), Some(Silence::Excluded));
        assert!(!h.s.keys().force);
        let mut settings = Settings::default();
        settings.rules.set(RuleKey::App("telegram".into()), AppRule { excluded: true, ..AppRule::default() });
        let h = H::with(settings.clone(), Field::text(r"C:\Apps\Telegram.exe", 1, "hello my dear friend", ""));
        assert_eq!(h.s.silence(), Some(Silence::Excluded));
        assert_eq!(h.s.silence().unwrap().label_ru(), "исключено");
        // a site entry adds to the browser's: an excluded site is silent, a browser turned off is silent on every site
        settings.rules.set(RuleKey::Site("mail.example.com".into()), AppRule { excluded: true, ..AppRule::default() });
        let mut f = Field::text("chrome.exe", 1, "hello my dear friend", "");
        f.domain = Some("mail.example.com".into());
        assert_eq!(H::with(settings.clone(), f.clone()).s.silence(), Some(Silence::Excluded));
        f.domain = Some("inbox.mail.example.com".into());
        assert_eq!(H::with(settings.clone(), f.clone()).s.silence(), Some(Silence::Excluded), "a subdomain of the site");
        f.domain = Some("docs.example.com".into());
        assert_eq!(H::with(settings.clone(), f.clone()).s.silence(), None);
        settings.rules.set(RuleKey::App("chrome".into()), AppRule { excluded: true, ..AppRule::default() });
        settings.rules.set(RuleKey::Site("docs.example.com".into()), AppRule { instructions: "Docs.".into(), ..AppRule::default() });
        assert_eq!(H::with(settings, f).s.silence(), Some(Silence::Excluded), "the site entry does not lift the browser's ban");
        let h = H::with(Settings::default(), Field::text("mstsc.exe", 1, "text in a remote session", ""));
        assert_eq!(h.s.silence(), Some(Silence::Unsupported));
    }

    #[test]
    fn terminals_only_in_an_agent_prompt_or_by_force() {
        let f = Field::text("WindowsTerminal.exe", 1, "git commit -m \"fix the", "");
        let mut h = H::with(Settings::default(), f.clone());
        assert_eq!(h.s.silence(), Some(Silence::Terminal));
        assert_eq!(requested(&h), 0);
        h.press(key(SCAN_ABOVE_TAB, CTRL));
        assert_eq!(requested(&h), 1, "force works in a terminal");
        let mut f = f;
        f.agent_prompt = true;
        let h = H::with(Settings::default(), f);
        assert_eq!(h.s.silence(), None);
        assert_eq!(requested(&h), 1);
    }

    #[test]
    fn code_editors_off_by_default_chat_when_added_code_area_by_option() {
        let mut f = Field::text("Code.exe", 1, "fn main() { let total =", "");
        f.editor_area = EditorArea::Main;
        let mut h = H::with(Settings::default(), f.clone());
        assert_eq!(h.s.silence(), Some(Silence::CodeEditorOff));
        assert!(!h.s.keys().force, "force does not turn on an editor that is off");
        assert_eq!(h.press(key(SCAN_ABOVE_TAB, CTRL)), Decision::Pass);
        let mut settings = Settings::default();
        settings.rules.set(RuleKey::App("code".into()), AppRule { editor_enabled: true, ..AppRule::default() });
        assert_eq!(H::with(settings.clone(), f.clone()).s.silence(), Some(Silence::CodeArea));
        let mut chat = f.clone();
        chat.editor_area = EditorArea::Chat;
        assert_eq!(H::with(settings.clone(), chat).s.silence(), None);
        settings.rules.set(RuleKey::App("code".into()), AppRule { editor_enabled: true, complete_in_code_editors: true, ..AppRule::default() });
        assert_eq!(H::with(settings, f).s.silence(), None);
    }

    #[test]
    fn selection_means_no_suggestion() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        h.f.has_selection = true;
        h.read();
        assert_eq!(h.shown(), None);
        assert_eq!(h.s.silence(), Some(Silence::Selection));
        assert_eq!(h.s.keys().offered, None);
    }

    // --- Ctrl+D, temporary toggle, global toggle ---

    #[test]
    fn ctrl_d_is_swallowed_only_when_everything_rewrite_needs_is_confirmed() {
        let mut f = Field::text("chrome.exe", 1, "Text to rewrite here", "");
        let mut h = H::with(Settings::default(), f.clone());
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Pass, "nothing confirmed: the bookmark shortcut stays the browser's");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        h.f = f.clone();
        h.read();
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert_eq!(h.log.last(), Some(&Effect::StartRewrite));
        for broken in [
            RewriteAccess { selection: false, ..f.access },
            RewriteAccess { restore_selection: false, ..f.access },
            RewriteAccess { replace: false, ..f.access },
            RewriteAccess { elevated: true, ..f.access },
        ] {
            let mut g = f.clone();
            g.access = broken;
            assert!(!H::with(Settings::default(), g).s.keys().rewrite, "{broken:?}");
        }
        let mut g = f.clone();
        g.composing = true;
        assert!(!H::with(Settings::default(), g).s.keys().rewrite, "not during a composition");
        let mut g = f.clone();
        g.app = "Code.exe".into();
        assert!(!H::with(Settings::default(), g).s.keys().rewrite, "an editor that is off keeps its Ctrl+D");
        // a terminal keeps Ctrl+D (end of input), also in an agent's prompt
        for app in ["WindowsTerminal.exe", "conhost.exe", "pwsh.exe"] {
            let mut g = f.clone();
            g.app = app.into();
            assert!(!H::with(Settings::default(), g.clone()).s.keys().rewrite, "{app}");
            g.agent_prompt = true;
            assert!(!H::with(Settings::default(), g).s.keys().rewrite, "{app}, agent prompt");
        }
        // nothing to rewrite: an empty field or an empty line at the caret, without a selection (A20)
        for (before, after) in [("", ""), ("  ", " "), ("First line.\n", "\nThird line.")] {
            let mut g = f.clone();
            (g.before, g.after) = (before.into(), after.into());
            assert!(!H::with(Settings::default(), g.clone()).s.keys().rewrite, "{before:?} {after:?}");
            g.has_selection = true;
            assert!(H::with(Settings::default(), g).s.keys().rewrite, "a selection is something: {before:?}");
        }
        let mut g = f.clone();
        (g.before, g.after) = ("First line.\nSec".into(), "ond line.".into());
        assert!(H::with(Settings::default(), g).s.keys().rewrite, "a line with text at the caret");
        let mut settings = Settings::default();
        settings.rules.set(RuleKey::App("chrome".into()), AppRule { excluded: true, ..AppRule::default() });
        assert!(!H::with(settings, f.clone()).s.keys().rewrite, "excluded app");
        // Rewrite works in small fields and during an Esc pause: those silence only suggestions
        let mut g = f;
        g.single_line = Some(true);
        assert!(H::with(Settings::default(), g).s.keys().rewrite);
    }

    #[test]
    fn a_rewrite_key_chosen_in_the_settings_replaces_ctrl_d() {
        // Ctrl+D is voice input in Claude, so another key for Rewrite is chosen in the settings
        let mut f = Field::text("claude.exe", 1, "Text to rewrite here", "");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        let mut settings = Settings::default();
        settings.bindings.rewrite = Some(Chord::new(0x13, CTRL_ALT));
        let mut h = H::with(settings, f);
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Pass, "Ctrl+D is the application's again");
        // the application's Ctrl+D may have opened a window of its own: Rewrite waits for the next reading (A20)
        h.read();
        assert_eq!(h.press(key(0x13, CTRL_ALT)), Decision::Swallow(Some(Command::Rewrite)));
        assert_eq!(h.log.last(), Some(&Effect::StartRewrite));
    }

    #[test]
    fn the_snapshot_names_why_rewrite_is_off() {
        let mut f = Field::text("chrome.exe", 1, "Text to rewrite here", "");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        let block = |g: Field| H::with(Settings::default(), g).s.keys().rewrite_block;
        assert_eq!(block(f.clone()), None, "Rewrite is on");
        let cases: [(fn(&mut Field), RewritePass); 9] = [
            (|g| g.readable = false, RewritePass::Unreadable),
            (|g| g.composing = true, RewritePass::Composing),
            (|g| g.password = true, RewritePass::Password),
            (|g| g.access.elevated = true, RewritePass::Elevated),
            (|g| g.app = "WindowsTerminal.exe".into(), RewritePass::Terminal),
            (|g| g.access.selection = false, RewritePass::SelectionUnknown),
            (|g| g.access.restore_selection = false, RewritePass::SelectionNotRestorable),
            (|g| g.access.replace = false, RewritePass::NotReplaceable),
            (|g| (g.before, g.after) = ("First line.\n".into(), "\nThird line.".into()), RewritePass::NothingToRewrite),
        ];
        for (change, reason) in cases {
            let mut g = f.clone();
            change(&mut g);
            let keys = H::with(Settings::default(), g).s.keys();
            assert!(!keys.rewrite, "{reason:?}");
            assert_eq!(keys.rewrite_block, Some(reason));
        }
        let mut settings = Settings::default();
        settings.rules.set(RuleKey::App("chrome".into()), AppRule { excluded: true, ..AppRule::default() });
        assert_eq!(H::with(settings, f.clone()).s.keys().rewrite_block, Some(RewritePass::AppExcluded));
        // the first reason in the order of the checks: an unreadable field says so, not «nothing to rewrite»
        let mut g = f;
        g.readable = false;
        (g.before, g.after) = (String::new(), String::new());
        assert_eq!(block(g), Some(RewritePass::Unreadable));
        // a read-only document with a selection is not read: the reason stays «not replaceable»
        let mut g = Field::text("chrome.exe", 1, "", "");
        (g.readable, g.read_only, g.has_selection) = (false, true, true);
        g.access = RewriteAccess { selection: false, restore_selection: false, replace: false, elevated: false };
        let mut h = H::with(Settings::default(), g);
        assert_eq!(h.s.keys().rewrite_block, Some(RewritePass::NotReplaceable));
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Pass, "Ctrl+D goes to the application");
    }

    #[test]
    fn temporary_toggle_turns_the_app_off_for_minutes_and_back_on() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        assert_eq!(h.press(key(SCAN_ABOVE_TAB, CTRL_ALT)), Decision::Swallow(Some(Command::ToggleApp)));
        assert_eq!(h.shown(), None);
        assert_eq!(h.s.silence(), Some(Silence::AppOff));
        h.type_text(" u");
        assert_eq!(requested(&h), 1, "off while typing");
        // pressing again turns it back on at once
        h.press(key(SCAN_ABOVE_TAB, CTRL_ALT));
        assert_eq!(h.s.silence(), None);
        assert_eq!(requested(&h), 2);
        // off again, then the minutes run out
        h.press(key(SCAN_ABOVE_TAB, CTRL_ALT));
        h.now += APP_TOGGLE_MS - 100;
        let fx = h.s.tick(h.now);
        h.apply(fx);
        assert_eq!(h.s.silence(), Some(Silence::AppOff));
        h.now += 200;
        let fx = h.s.tick(h.now);
        h.apply(fx);
        assert_eq!(requested(&h), 3, "back on by itself");
        // another app is not affected
        h.press(key(SCAN_ABOVE_TAB, CTRL_ALT));
        h.f = Field::text("WINWORD.EXE", 9, "A Word document text", "");
        h.read();
        assert_eq!(h.s.silence(), None);
    }

    #[test]
    fn global_toggle_when_assigned() {
        let mut settings = Settings::default();
        settings.bindings.toggle_global = Some(Chord::new(SCAN_ABOVE_TAB, Mods { ctrl: true, shift: true, ..NO_MODS }));
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Could you please send", ""));
        h.press(key(SCAN_ABOVE_TAB, Mods { ctrl: true, shift: true, ..NO_MODS }));
        assert_eq!(h.s.silence(), Some(Silence::GlobalOff));
        h.f = Field::text("WINWORD.EXE", 9, "A Word document text", "");
        h.read();
        assert_eq!(h.s.silence(), Some(Silence::GlobalOff));
        h.press(key(SCAN_ABOVE_TAB, Mods { ctrl: true, shift: true, ..NO_MODS }));
        assert_eq!(h.s.silence(), None);
    }

    #[test]
    fn plain_tab_key_sends_an_ordinary_tab_past_the_suggestion() {
        let mut settings = Settings::default();
        let chord = Chord::new(SCAN_TAB, Mods { ctrl: true, shift: true, ..NO_MODS });
        settings.bindings.plain_tab = Some(chord);
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Could you please send", ""));
        h.reply(" me the file");
        assert_eq!(h.press(key(SCAN_TAB, chord.mods)), Decision::Swallow(Some(Command::PlainTab)));
        assert_eq!(h.log.last(), Some(&Effect::SendKey(Chord::new(SCAN_TAB, NO_MODS))));
    }

    // --- evil cases ---

    #[test]
    fn reply_to_a_request_from_another_field_is_dropped() {
        let mut h = H::new("Could you please send");
        let old = h.ticket();
        h.f = Field::text("WINWORD.EXE", 2, "A Word document text", "");
        h.read();
        assert!(h.log.contains(&Effect::Cancel { ticket: old }));
        h.reply_to(old, " me the file");
        assert_eq!(h.shown(), None, "the old field's suggestion must not appear in the new field");
        assert_eq!(h.s.keys().offered, None);
        // and a reply to an older text in the same field
        let mut h = H::new("Could you please send");
        let old = h.ticket();
        h.type_text(" u");
        h.reply_to(old, " me the file");
        assert_eq!(h.shown(), None);
        let fx = h.s.on_reply(Reply::Word { ticket: old, text: " me".into() }, h.now);
        assert!(fx.is_empty());
    }

    #[test]
    fn backspace_through_an_accepted_word_drops_the_rest() {
        let mut h = H::new("Please find attached the");
        h.reply(" signed contract today");
        h.press(tab());
        h.land();
        assert_eq!(h.shown(), Some(" contract today"));
        // backspace twice: "the signed" -> "the sign"
        for _ in 0..2 {
            h.now += 40;
            h.gate.decide(key(0x0E, NO_MODS), h.now);
            h.f.before.pop();
            h.read();
        }
        assert_eq!(h.shown(), None, "the rest must not hang after a half-deleted word");
        assert_eq!(h.s.keys().offered, None);
        assert_eq!(h.requests().last().unwrap().1.typed, "Please find attached the sign");
        assert_eq!(h.press(tab()), awaits_hint());
    }

    #[test]
    fn mixed_languages_shorten_letter_by_letter() {
        let mut h = H::new("Скинь мне, пожалуйста, PDF");
        h.reply("-файл с report за май");
        h.type_text("-фай");
        assert_eq!(h.shown(), Some("л с report за май"));
        h.press(tab());
        assert_eq!(h.inserts, vec!["л".to_string()]);
        h.land();
        h.press(tab());
        h.press(tab());
        assert_eq!(h.inserts, vec![" с".to_string(), " report".to_string()]);
        h.land();
        assert_eq!(h.f.before, "Скинь мне, пожалуйста, PDF-файл с report");
        assert_eq!(h.shown(), Some(" за май"));
        assert_eq!(requested(&h), 1);
        // an English word typed into a Russian suggestion diverges
        h.type_text(" fo");
        assert_eq!(h.shown(), None);
    }

    #[test]
    fn streamed_words_grow_the_suggestion_and_keep_typed_letters() {
        let mut h = H::new("Thanks for the quick");
        let t = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: " reply".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" reply"));
        h.type_text(" reply");
        assert_eq!(h.shown(), None, "everything shown was typed; the model is still writing");
        assert_eq!(requested(&h), 1);
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: " reply, I".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(", I"));
        let fx = h.s.on_reply(Reply::Done { ticket: t, text: " reply, I".into() }, h.now);
        h.apply(fx);
        h.type_text(", I");
        assert_eq!(requested(&h), 2, "used up after the model finished: next request");
        // a stream that contradicts typed letters is dropped
        let mut h = H::new("Thanks for the quick");
        let t = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: " reply".into() }, h.now);
        h.apply(fx);
        h.type_text(" re");
        let fx = h.s.on_reply(Reply::Done { ticket: t, text: " answer".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), None);
    }

    #[test]
    fn wrappers_from_the_model_are_never_shown() {
        let mut h = H::new("Could you please send");
        h.reply("Here is the continuation: me the file");
        assert_eq!(h.shown(), None);
        let mut h = H::new("Could you please send");
        h.reply(" me\nthe file");
        assert_eq!(h.shown(), None);
        let t = h.ticket();
        assert!(matches!(Reply::from_worker(&WorkerMsg::Superseded { id: t }), Some(Reply::Ended { .. })));
        assert_eq!(Reply::from_worker(&WorkerMsg::Done { id: 4, text: "x".into() }), Some(Reply::Done { ticket: 4, text: "x".into() }));
        assert_eq!(Reply::from_worker(&WorkerMsg::Alive { id: 4 }), None);
    }

    // --- request layout that keeps the cache ---

    #[test]
    fn start_of_the_request_stays_byte_for_byte_while_typing_in_one_field() {
        let settings = Settings { instructions: "I am a support agent.".into(), complete_inside: true, ..Settings::default() };
        let mut h = H::with(settings, Field::text("chrome.exe", 1, "Dear customer, thank", "\n\nBest regards"));
        h.s.set_context(Context { screen: "Order #42 delayed".into(), ..Context::default() });
        h.f.element = 2; // enter a new field: context taken over
        h.read();
        let first = h.requests().last().unwrap().1.clone();
        assert!(first.stable.contains("I am a support agent.") && first.stable.contains("Order #42 delayed"));
        assert!(first.stable.contains("Best regards"));
        // the screen context changes while typing: not used until the field changes
        h.s.set_context(Context { screen: "New chat message".into(), ..Context::default() });
        for c in " you for waiting".chars() {
            h.type_text(&c.to_string());
            if let Some(t) = h.requests().last().map(|r| r.0) {
                h.reply_to(t, "");
            }
        }
        let reqs = h.requests();
        assert!(reqs.len() > 10);
        for (_, p) in &reqs[reqs.len() - 10..] {
            assert_eq!(p.stable, first.stable);
            assert!(p.text().starts_with(&first.text()), "each request extends the previous text, no byte of the start changes");
        }
        assert!(!reqs.last().unwrap().1.text().contains("New chat message"));
        h.f = Field::text("chrome.exe", 3, "Another field with words", "");
        h.read();
        assert!(h.requests().last().unwrap().1.stable.contains("New chat message"), "the new field takes the new context");
    }

    // --- screen and clipboard text arriving after the field was entered ---

    fn screen(h: &mut H, element: u64, text: &str) -> Vec<Effect> {
        let fx = h.s.on_screen(NOTEPAD, None, element, text, h.now);
        h.apply(fx.clone());
        fx
    }

    #[test]
    fn screen_text_after_entering_goes_into_the_request_sent_again() {
        let mut h = H::new("Could you please send");
        let first = h.ticket();
        assert!(!h.requests()[0].1.stable.contains("Anna"));
        h.now += 60;
        let fx = screen(&mut h, 1, "Anna: where is the report?");
        assert_eq!(fx.first(), Some(&Effect::Cancel { ticket: first }));
        let (t, p) = h.requests().last().unwrap().clone();
        assert!(t != first && p.stable.contains("Text on the screen around where I am writing:\nAnna: where is the report?\n\n"), "{}", p.stable);
        assert_eq!(p.typed, "Could you please send");
        h.reply(" me the report");
        assert_eq!(h.shown(), Some(" me the report"));
        // typing on keeps the start with the screen text
        h.type_text("x");
        assert_eq!(h.requests().last().unwrap().1.stable, p.stable);
    }

    #[test]
    fn screen_text_of_another_field_is_ignored_and_a_second_text_changes_nothing() {
        let mut h = H::new("Could you please send");
        assert!(screen(&mut h, 2, "Other field").is_empty());
        assert!(h.s.on_screen("telegram.exe", None, 1, "Other app", h.now).is_empty());
        assert!(h.s.on_screen(NOTEPAD, Some("example.com"), 1, "Other site", h.now).is_empty());
        let n = requested(&h);
        screen(&mut h, 1, "First capture");
        assert_eq!(requested(&h), n + 1);
        let stable = h.requests().last().unwrap().1.stable.clone();
        assert!(screen(&mut h, 1, "Second capture").is_empty(), "the stable start stays for the cache");
        h.reply(" me");
        h.type_text("z");
        let last = h.requests().last().unwrap().1.clone();
        assert_eq!(last.stable, stable);
        assert!(!last.stable.contains("Second capture") && !last.stable.contains("Other"));
        // a new field: its own screen text again
        h.f = Field::text(NOTEPAD, 5, "Another field with words", "");
        h.read();
        assert!(!h.requests().last().unwrap().1.stable.contains("First capture"), "screen text belongs to its field");
        screen(&mut h, 5, "Next capture");
        assert!(h.requests().last().unwrap().1.stable.contains("Next capture"));
    }

    #[test]
    fn visible_suggestion_stays_and_is_not_replaced_by_the_late_context() {
        // the screen text came while the answer was on screen; sending the request again made its other
        // answer replace the hint a moment later
        let mut h = H::new("Could you please send");
        let t = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: " me".into() }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(" me"));
        let fx = screen(&mut h, 1, "Anna: where is the report?");
        assert!(fx.is_empty(), "no cancel, no new request: {fx:?}");
        h.reply_to(t, " me the report");
        assert_eq!(h.shown(), Some(" me the report"));
        assert_eq!(h.count(|e| matches!(e, Effect::Cancel { .. })), 0);
        // the next request takes the new start
        h.type_text("x");
        let p = h.requests().last().unwrap().1.clone();
        assert_eq!(p.typed, "Could you please sendx");
        assert!(p.stable.contains("Anna"), "{}", p.stable);
        // a capture with nothing under way and a suggestion shown: no request, the start waits for the next one
        h.reply(" now");
        let n = requested(&h);
        assert!(h.s.on_clipboard(NOTEPAD, None, 1, "Q3 report.pdf", h.now).is_empty());
        assert_eq!(requested(&h), n);
        assert_eq!(h.shown(), Some(" now"));
    }

    #[test]
    fn clipboard_text_goes_after_the_screen_text_and_is_forgotten_when_turned_off() {
        let mut h = H::new("Could you please send");
        screen(&mut h, 1, "Anna: the report?");
        let fx = h.s.on_clipboard(NOTEPAD, None, 1, "Q3 report draft", h.now);
        h.apply(fx);
        let p = h.requests().last().unwrap().1.clone();
        assert!(p.stable.contains("Text on the screen around where I am writing:\nAnna: the report?\n\nWhat is in my clipboard:\nQ3 report draft\n\n"), "{}", p.stable);
        assert!(h.s.on_clipboard(NOTEPAD, None, 1, "other", h.now).is_empty());
        let fx = h.s.forget_context(true, true, h.now);
        h.apply(fx.clone());
        assert!(matches!(fx.first(), Some(Effect::Cancel { .. })), "{fx:?}");
        let p = h.requests().last().unwrap().1.clone();
        assert!(!p.stable.contains("Anna") && !p.stable.contains("Q3"), "{}", p.stable);
        assert!(h.s.forget_context(true, true, h.now).is_empty(), "nothing left to forget");
    }

    #[test]
    fn app_instructions_follow_the_general_ones_in_the_request() {
        let mut settings = Settings { instructions: "I write in Russian and English.".into(), ..Settings::default() };
        settings.rules.set(RuleKey::App("telegram".into()), AppRule { instructions: "Short and informal.".into(), ..AppRule::default() });
        let h = H::with(settings, Field::text("Telegram.exe", 1, "Привет, как дела у", ""));
        let p = &h.requests()[0].1;
        let general = p.stable.find("I write in Russian").unwrap();
        let app = p.stable.find("Short and informal.").unwrap();
        assert!(general < app);
        assert_eq!(p.typed, "Привет, как дела у");
    }

    #[test]
    fn language_of_the_rule_goes_into_the_stable_part() {
        let mut settings = Settings::default();
        settings.rules.set(RuleKey::App("chrome".into()), AppRule { language: Some("en-US".into()), ..AppRule::default() });
        settings.rules.set(
            RuleKey::Site("mail.example.com".into()),
            AppRule { instructions: "Formal e-mail.".into(), language: Some("ru".into()), ..AppRule::default() },
        );
        settings.rules.set(RuleKey::Site("docs.example.com".into()), AppRule { tab_disabled: true, ..AppRule::default() });
        let mut f = Field::text("chrome.exe", 1, "Добрый день, коллеги, отправляю", "");
        f.domain = Some("mail.example.com".into());
        let h = H::with(settings.clone(), f.clone());
        let stable = &h.requests()[0].1.stable;
        assert!(stable.contains("Formal e-mail.\n\n\u{1E}Language of my text here:\nRussian\n\n"), "{stable}");
        assert!(!stable.contains("English"), "the site's language wins over the browser's");
        // a site without a language: the browser's
        f.domain = Some("docs.example.com".into());
        let h = H::with(settings.clone(), f.clone());
        assert!(h.requests()[0].1.stable.contains("Language of my text here:\nEnglish"));
        // no language anywhere: no line
        let h = H::with(Settings::default(), f.clone());
        assert!(!h.requests()[0].1.stable.contains("Language of my text"));
        // a settings change takes the new language for the current field
        let mut h = H::with(Settings::default(), f);
        settings.rules.set(RuleKey::Site("docs.example.com".into()), AppRule { language: Some("de".into()), ..AppRule::default() });
        let fx = h.s.set_settings(settings, h.now);
        h.apply(fx);
        assert!(h.requests().last().unwrap().1.stable.contains("Language of my text here:\nGerman"));
    }

    #[test]
    fn settings_change_drops_the_suggestion() {
        let mut h = H::new("Could you please send");
        h.reply(" me the file");
        let fx = h.s.set_settings(Settings { length: CompletionLength::Short, ..Settings::default() }, h.now);
        assert!(fx.contains(&Effect::Hide(HideReason::Settings)));
        assert!(matches!(fx.last(), Some(Effect::Request { .. })));
        assert!(h.s.set_settings(Settings { length: CompletionLength::Short, ..Settings::default() }, h.now).is_empty());
    }

    #[test]
    fn focus_lost_hides_and_cancels() {
        let mut h = H::new("Could you please send");
        let t = h.ticket();
        let fx = h.s.on_focus_lost();
        assert_eq!(fx, vec![Effect::Cancel { ticket: t }]);
        assert_eq!(h.s.keys().offered, None);
        assert!(!h.s.keys().force && !h.s.keys().rewrite);
    }

    // --- placement ---

    #[test]
    fn placement_in_the_line_or_the_mirror_window() {
        let g = Geometry { caret: Some(Rect { x: 100, y: 50, w: 1, h: 18 }), font_known: true, field_right: Some(500) };
        assert_eq!(placement(&g, ""), Placement::Inline);
        assert_eq!(placement(&g, "\nnext line"), Placement::Inline);
        assert_eq!(placement(&g, "   "), Placement::Inline);
        assert_eq!(placement(&g, " text after"), Placement::Mirror, "text after the caret on its line");
        assert_eq!(placement(&Geometry { caret: None, ..g }, ""), Placement::Mirror, "caret unknown");
        assert_eq!(placement(&Geometry { font_known: false, ..g }, ""), Placement::Mirror, "font unknown");
        assert_eq!(placement(&Geometry { field_right: None, ..g }, ""), Placement::Mirror, "no right edge to wrap at");
    }

    #[test]
    fn free_lines_below_the_caret_end_at_the_next_text() {
        // a Claude field, the caret at the end of a paragraph, the next one below
        assert_eq!(free_lines_below("\n«У других» я имел в виду"), Some(0), "the next line holds text");
        assert_eq!(free_lines_below("\n\nnext"), Some(1), "one blank line between");
        assert_eq!(free_lines_below("\r\n\r\nnext"), Some(1), "CRLF is one line break");
        assert_eq!(free_lines_below("\r\rnext"), Some(1), "CR alone (RichEdit) too");
        assert_eq!(free_lines_below("  \n \u{a0}\n\tnext"), Some(1), "spaces and NBSP are blank");
        assert_eq!(free_lines_below(""), None, "the end of the text");
        assert_eq!(free_lines_below("\n\n  \n"), None, "only blank lines follow");
        assert_eq!(free_lines_below(" rest of the line"), None, "no line below: the caret's line is not counted");
    }

    #[test]
    fn word_ends_of_a_suggestion() {
        assert_eq!(word_ends(" reply, I will", 0, false), vec![(7, false), (9, false), (14, false)]);
        assert_eq!(word_ends("ment is", 0, false), vec![(4, false), (7, false)]);
        assert_eq!(word_ends("ment is", 4, false), vec![(7, false)]);
        assert_eq!(word_ends(" reply now", 0, true), vec![(7, false), (10, true)]);
        assert_eq!(word_ends(" a  ", 0, true), vec![(3, false)]);
        assert_eq!(word_ends("   ", 0, false), vec![]);
        assert_eq!(word_ends(" дела", 0, false), vec![(" дела".len(), false)]);
    }

    // --- personalization ---

    const EARLIER: &str = "Мой прежний текст о квартальном отчёте и бюджете отдела на следующий год.";

    fn earlier(scope: &str) -> Vec<Writing> {
        vec![Writing { scope: scope.into(), text: EARLIER.into(), created: 1 }]
    }

    fn last_request(fx: &[Effect]) -> SuggestPrompt {
        match fx.last() {
            Some(Effect::Request { prompt, .. }) => prompt.clone(),
            other => panic!("a new request was expected, got {other:?}"),
        }
    }

    #[test]
    fn deleting_recorded_texts_removes_the_profile_at_once_even_in_the_current_field() {
        let mut h = H::new("Добрый день, отправляю отчёт");
        h.s.set_writing(earlier("notepad"), 0);
        h.f.element = 2; // a new field takes the profile
        h.read();
        assert!(h.requests().last().unwrap().1.stable.contains(EARLIER));
        let old = h.ticket();
        let fx = h.s.delete_writing(Vec::new(), 1, h.now);
        assert!(fx.contains(&Effect::Cancel { ticket: old }), "the request made with the old profile is cancelled: {fx:?}");
        assert_eq!(last_request(&fx).stable, "", "no profile and no other context: an empty start");
        h.apply(fx);
        // an answer to the old request is not shown
        h.reply_to(old, " и бюджет отдела");
        assert_eq!(h.shown(), None);
        // typing on in the same field: the profile stays gone
        h.type_text(" за");
        assert!(h.requests().iter().all(|(t, p)| *t <= old || !p.stable.contains(EARLIER)));
        // a deletion that leaves the current field's profile as it is changes nothing
        assert!(h.s.delete_writing(Vec::new(), 1, h.now).is_empty());
    }

    #[test]
    fn deleting_one_scope_rebuilds_the_profile_from_what_is_left() {
        let mut h = H::new("Добрый день, отправляю отчёт");
        let mut texts = earlier("notepad");
        texts.push(Writing { scope: "telegram".into(), text: "Короче, завтра созвонимся и всё обсудим по проекту, ок?".into(), created: 2 });
        h.s.set_writing(texts.clone(), 0);
        h.f.element = 2;
        h.read();
        let p = h.requests().last().unwrap().1.clone();
        assert!(p.stable.find(EARLIER).unwrap() < p.stable.find("Короче").unwrap(), "the current app's text first");
        texts.retain(|w| w.scope != "notepad");
        let fx = h.s.delete_writing(texts, 1, h.now);
        let p = last_request(&fx);
        assert!(!p.stable.contains(EARLIER) && p.stable.contains("Короче, завтра созвонимся"));
    }

    #[test]
    fn texts_read_before_the_last_deletion_do_not_come_back() {
        let mut h = H::new("Добрый день, отправляю отчёт");
        h.s.set_writing(earlier("notepad"), 4);
        let fx = h.s.delete_writing(Vec::new(), 5, h.now);
        h.apply(fx);
        // a read that began before the deletion finishes late: ignored
        h.s.set_writing(earlier("notepad"), 4);
        h.f = Field::text(NOTEPAD, 2, "Ещё одно письмо коллегам", "");
        h.read();
        assert!(!h.requests().last().unwrap().1.stable.contains(EARLIER), "the deleted text is back");
        // an older deletion call does not undo the newer one either
        assert!(h.s.delete_writing(earlier("notepad"), 4, h.now).is_empty());
        // texts read after the deletion are taken
        h.s.set_writing(earlier("notepad"), 5);
        h.f = Field::text(NOTEPAD, 3, "И третье письмо коллегам", "");
        h.read();
        assert!(h.requests().last().unwrap().1.stable.contains(EARLIER));
    }

    #[test]
    fn a_new_recorded_text_changes_the_profile_from_the_next_field_on() {
        let mut h = H::new("Добрый день, отправляю отчёт");
        let first = h.requests().last().unwrap().1.clone();
        h.s.set_writing(earlier("notepad"), 0);
        h.type_text(" по");
        assert_eq!(h.requests().last().unwrap().1.stable, first.stable, "the start does not change while typing");
        h.f = Field::text(NOTEPAD, 2, "Ещё одно письмо коллегам", "");
        h.read();
        assert!(h.requests().last().unwrap().1.stable.contains(EARLIER));
    }

    #[test]
    fn word_choice_off_keeps_the_data_out_and_a_new_strength_applies_at_once() {
        let settings = Settings { personalize: Strength::Off, ..Settings::default() };
        let mut h = H::with(settings.clone(), Field::text(NOTEPAD, 1, "Добрый день, отправляю отчёт", ""));
        h.s.set_writing(earlier("notepad"), 0);
        h.f.element = 2;
        h.read();
        assert!(!h.requests().last().unwrap().1.stable.contains(EARLIER));
        let fx = h.s.set_settings(Settings { personalize: Strength::Low, ..settings }, h.now);
        assert!(last_request(&fx).stable.contains(EARLIER));
    }

    #[test]
    fn language_of_the_app_follows_its_instructions() {
        let mut settings = Settings { instructions: "I am a lawyer.".into(), ..Settings::default() };
        settings.rules.set(RuleKey::App("telegram".into()), AppRule { instructions: "Short and informal.".into(), language: Some("en".into()), ..AppRule::default() });
        settings.rules.set(RuleKey::App("winword".into()), AppRule { language: Some("de".into()), ..AppRule::default() });
        let h = H::with(settings.clone(), Field::text("Telegram.exe", 1, "Привет, как дела у", ""));
        let p = &h.requests()[0].1;
        assert!(p.stable.contains("Short and informal.\n\n\u{1E}Language of my text here:\nEnglish\n\n"), "{}", p.stable);
        assert!(p.stable.find("I am a lawyer.").unwrap() < p.stable.find("Language of my text here:\nEnglish").unwrap());
        assert_eq!(p.stable.matches("English").count(), 1, "the language is named once: {}", p.stable);
        let h = H::with(settings, Field::text("WINWORD.EXE", 1, "Sehr geehrte Damen und", ""));
        let p = &h.requests()[0].1;
        assert!(p.stable.contains("Language of my text here:\nGerman\n\n"), "{}", p.stable);
        assert!(!p.stable.contains("Instructions for this app"), "{}", p.stable);
    }

    // --- typo fixes and the emoji picker ---

    /// A field with the built-in dictionaries.
    fn spelled(settings: Settings, before: &str) -> H {
        let mut s = Suggester::new(settings);
        s.set_speller(crate::typo::tests::speller());
        let mut h = H { s, gate: KeyGate::default(), now: 1000, f: Field::text(NOTEPAD, 1, before, ""), log: Vec::new(), inserts: Vec::new() };
        h.read();
        h
    }

    fn autocorrect(show_fixes: bool, hold_back: bool) -> Settings {
        Settings { autocorrect: Autocorrect { show_fixes, hold_back }, ..Settings::default() }
    }

    fn fixes_shown(h: &H) -> usize {
        h.count(|e| matches!(e, Effect::ShowFix { .. }))
    }

    #[test]
    fn spelling_dictionary_suppresses_only_its_words_and_removal_restores_the_fix() {
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        assert!(h.s.keys().swap.is_some());
        let words = crate::spelling::Words::try_from(vec!["превет".into()]).unwrap();
        h.s.set_spellcheck_words(words);
        h.read();
        assert!(h.s.keys().swap.is_none());
        h.f.app = "chrome.exe".into();
        h.read();
        assert!(h.s.keys().swap.is_none(), "the explicit dictionary applies in every app");
        h.s.set_spellcheck_words(crate::spelling::Words::default());
        h.read();
        assert!(h.s.keys().swap.is_some(), "removing the term restores ordinary proofreading");
    }

    // --- typo candidates scored by the model ---

    /// A field with the built-in dictionaries and an engine that scores typo candidates.
    fn scored(settings: Settings, before: &str, after: &str) -> H {
        let mut s = Suggester::new(settings);
        s.set_speller(crate::typo::tests::speller());
        s.set_model_scoring(true);
        let mut h = H { s, gate: KeyGate::default(), now: 1000, f: Field::text(NOTEPAD, 1, before, after), log: Vec::new(), inserts: Vec::new() };
        h.read();
        h
    }

    fn score_requests(h: &H) -> Vec<(u64, String, String, Vec<String>)> {
        h.log
            .iter()
            .filter_map(|e| match e {
                Effect::RequestScore { ticket, stable, typed, words } => Some((*ticket, stable.clone(), typed.clone(), words.clone())),
                _ => None,
            })
            .collect()
    }

    fn answer_scores(h: &mut H, ticket: u64, logprobs: Vec<f64>) {
        let fx = h.s.on_reply(Reply::Scores { ticket, logprobs }, h.now);
        h.apply(fx);
    }

    #[test]
    fn automaticly_is_fixed_when_the_model_prefers_automatically() {
        let mut h = scored(Settings::default(), "The file is saved automaticly ", "");
        let asked = score_requests(&h);
        assert_eq!(asked.len(), 1);
        let (ticket, _, typed, words) = asked[0].clone();
        assert_eq!(typed, "The file is saved ", "the context is the text up to the word");
        assert_eq!(words[0], "automaticly");
        assert_eq!(words[1], "automatically");
        assert_eq!(fixes_shown(&h), 0, "no fix before the model weighed the candidates");
        assert_eq!(h.s.silence(), Some(Silence::Typo));
        assert_eq!(requested(&h), 0);
        let mut lp = vec![-30.0, -9.0];
        lp.extend((2..words.len()).map(|i| -12.0 - i as f64));
        answer_scores(&mut h, ticket, lp);
        assert_eq!(h.log.last(), Some(&Effect::ShowFix { typed: "automaticly ".into(), fix: "automatically ".into() }));
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert_eq!(h.log.last(), Some(&Effect::Replace { delete: 12, after: 0, text: "automatically ".into() }));
    }

    #[test]
    fn intended_words_get_no_fix_when_the_model_prefers_them() {
        // words typed on purpose that the dictionary rejects
        let legit = [
            "gonna", "wanna", "kinda", "lol", "btw", "repo", "repos", "config", "async", "localhost", "webhook",
            "frontend", "backend", "kubectl", "qwen", "llama", "cuda", "vulkan", "tauri", "rustc", "github", "npm",
            "dedupe", "okay", "ok", "selfie", "emoji", "blockchain", "podcast", "covid", "zoomer", "vibe", "lowkey",
            "writepilot", "monorepo", "lisbon", "ingvar", "brynja", "tamsin",
        ];
        let mut asked_for = 0;
        for w in legit {
            let mut h = scored(Settings::default(), &format!("We talked about {w} "), "");
            for (ticket, _, _, words) in score_requests(&h) {
                asked_for += 1;
                assert_eq!(words[0], w);
                // the model likes the typed word best
                let lp = (0..words.len()).map(|i| if i == 0 { -5.0 } else { -6.0 - i as f64 }).collect();
                answer_scores(&mut h, ticket, lp);
            }
            assert_eq!(fixes_shown(&h), 0, "«{w}» gets no fix");
        }
        assert!(asked_for >= 20, "most of them have candidates and are asked about: {asked_for}");
        // a candidate only a little better than the typed word is not offered either (`typo::MIN_LOGPROB_DELTA`)
        let mut h = scored(Settings::default(), "I pushed it to the repo ", "");
        let (ticket, _, _, words) = score_requests(&h)[0].clone();
        let lp = (0..words.len()).map(|i| if i == 1 { -5.0 + typo::MIN_LOGPROB_DELTA } else { -5.0 - i as f64 }).collect();
        answer_scores(&mut h, ticket, lp);
        assert_eq!(fixes_shown(&h), 0);
    }

    #[test]
    fn new_typing_cancels_the_scoring_and_a_late_answer_is_dropped() {
        let mut h = scored(Settings::default(), "The file is saved automaticly", "");
        let (old, ..) = score_requests(&h)[0].clone();
        h.type_text(" ");
        assert!(h.log.contains(&Effect::Cancel { ticket: old }));
        let asked = score_requests(&h);
        assert_eq!(asked.len(), 2, "the finished word is asked about again");
        let n = asked[1].3.len();
        answer_scores(&mut h, old, (0..n).map(|i| if i == 1 { 0.0 } else { -40.0 }).collect());
        assert_eq!(fixes_shown(&h), 0, "an answer for the old text shows nothing");
    }

    #[test]
    fn without_an_answer_in_time_the_dictionary_fix_is_offered() {
        let mut h = scored(Settings::default(), "Я напишу тебе превет", "");
        let (ticket, ..) = score_requests(&h)[0].clone();
        assert_eq!(fixes_shown(&h), 0);
        h.tick_at(h.now + SCORE_TIMEOUT_MS - 1);
        assert_eq!(fixes_shown(&h), 0);
        h.tick_at(h.now + 1);
        assert!(h.log.contains(&Effect::Cancel { ticket }));
        assert!(h.log.contains(&Effect::ShowFix { typed: "превет".into(), fix: "привет".into() }));
        // a failed request settles at once on the dictionary's fix too
        let mut h = scored(Settings::default(), "Я напишу тебе превет", "");
        let (ticket, ..) = score_requests(&h)[0].clone();
        let fx = h.s.on_reply(Reply::Ended { ticket }, h.now);
        h.apply(fx);
        assert_eq!(fixes_shown(&h), 1);
        // without a ready engine nothing waits
        let h = spelled(Settings::default(), "Я напишу тебе превет");
        assert!(score_requests(&h).is_empty());
        assert_eq!(fixes_shown(&h), 1);
    }

    #[test]
    fn the_same_text_in_another_field_is_scored_again() {
        let mut h = scored(Settings::default(), "The file is saved automaticly ", "");
        let (old, ..) = score_requests(&h)[0].clone();
        h.f.element = 2;
        h.read();
        assert!(h.log.contains(&Effect::Cancel { ticket: old }));
        assert_eq!(score_requests(&h).len(), 2);
        let n = score_requests(&h)[1].3.len();
        answer_scores(&mut h, old, (0..n).map(|i| if i == 1 { 0.0 } else { -40.0 }).collect());
        assert_eq!(fixes_shown(&h), 0, "the first field's answer does not count here");
    }

    #[test]
    fn the_rest_of_a_word_under_the_caret_is_weighed_not_context() {
        let h = scored(Settings::default(), "It saves automat", "icly the file");
        let (_, stable, typed, words) = score_requests(&h)[0].clone();
        assert_eq!(typed, "It saves ");
        assert_eq!(words[0], "automaticly");
        assert!(!stable.contains("icly"), "{stable:?}");
        assert!(stable.contains("the file"), "{stable:?}");
    }

    #[test]
    fn typo_fix_is_shown_instead_of_a_suggestion_and_tab_replaces_the_word() {
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        assert_eq!(h.log, vec![Effect::ShowFix { typed: "превет".into(), fix: "привет".into() }]);
        assert_eq!(requested(&h), 0, "the suggestion is held back while a fix is offered");
        assert_eq!(h.s.silence(), Some(Silence::Typo));
        assert_eq!(h.s.silence().unwrap().label_ru(), "подозрение на опечатку");
        assert_eq!(h.s.keys().offered, None);
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert_eq!(&h.log[1..], &[Effect::HideFix, Effect::Replace { delete: 6, after: 0, text: "привет".into() }]);
        assert_eq!(h.s.keys().swap, None);
        // the field still holds the old text for a moment: the fix does not come back
        h.read();
        assert_eq!(fixes_shown(&h), 1);
        h.f.before = "Я напишу тебе привет".into();
        h.read();
        assert_eq!(h.requests().last().unwrap().1.typed, "Я напишу тебе привет");
        assert_eq!(h.s.silence(), None);
    }

    #[test]
    fn fix_after_the_finished_word_keeps_the_space_and_the_key_above_tab_applies_it() {
        let mut h = spelled(Settings::default(), "I said helo");
        assert_eq!(fixes_shown(&h), 0, "«helo» may still become «helot»");
        h.type_text(" ");
        assert!(h.log.contains(&Effect::ShowFix { typed: "helo ".into(), fix: "hello ".into() }));
        assert!(matches!(h.press(key(SCAN_ABOVE_TAB, NO_MODS)), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert_eq!(h.log.last(), Some(&Effect::Replace { delete: 5, after: 0, text: "hello ".into() }));
    }

    #[test]
    fn hold_back_without_fixes_keeps_tab_for_the_application() {
        let mut h = spelled(autocorrect(false, true), "Я напишу тебе превет");
        assert_eq!(fixes_shown(&h), 0);
        assert_eq!(requested(&h), 0);
        assert_eq!(h.s.silence(), Some(Silence::Typo));
        assert_eq!(h.s.keys().swap, None);
        assert_eq!(h.press(tab()), Decision::Pass);
        assert_eq!(h.count(|e| matches!(e, Effect::Replace { .. })), 0);
    }

    #[test]
    fn autocorrect_off_means_the_usual_suggestion() {
        let mut h = spelled(autocorrect(false, false), "Я напишу тебе превет");
        assert_eq!(fixes_shown(&h), 0);
        assert_eq!(requested(&h), 1);
        assert_eq!(h.s.silence(), None);
        h.reply(" сегодня");
        assert_eq!(h.shown(), Some(" сегодня"));
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        // fixes shown, no hold-back, no fix for the word: the suggestion is not held back
        let h = spelled(autocorrect(true, false), "Я напишу тебе ывапрол");
        assert_eq!((fixes_shown(&h), requested(&h)), (0, 1));
    }

    #[test]
    fn force_key_asks_for_a_suggestion_when_a_typo_is_suspected() {
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        assert_eq!(requested(&h), 0);
        assert_eq!(h.press(key(SCAN_ABOVE_TAB, CTRL)), Decision::Swallow(Some(Command::Force)));
        assert_eq!(requested(&h), 1);
        assert!(h.log.contains(&Effect::HideFix));
        assert_eq!(h.s.keys().swap, None);
        h.reply(" завтра");
        assert_eq!(h.shown(), Some(" завтра"));
        let mut h = spelled(autocorrect(false, true), "Я напишу тебе превет");
        h.press(key(SCAN_ABOVE_TAB, CTRL));
        assert_eq!(requested(&h), 1, "hold-back alone is lifted by the force key too");
    }

    #[test]
    fn esc_dismisses_the_fix_for_that_word_only() {
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::DismissSwap { lineage: 1 })));
        assert_eq!(h.log.last(), Some(&Effect::HideFix));
        assert_eq!(h.s.keys().swap, None);
        h.read();
        h.type_text(" ");
        assert_eq!(fixes_shown(&h), 1, "the same word in the same place is not offered again");
        assert_eq!(h.press(tab()), awaits_hint());
        h.type_text("и превет");
        assert_eq!(fixes_shown(&h), 2, "a new word is checked");
        assert!(h.log.ends_with(&[Effect::ShowFix { typed: "превет".into(), fix: "привет".into() }]));
    }

    #[test]
    fn stale_snapshot_lets_tab_through_past_a_fix() {
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        h.now += STALE_MS;
        assert_eq!(h.press(tab()), Decision::Pass, "the field was not re-read for too long");
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        assert_eq!(h.press(key(LETTER, NO_MODS)), Decision::Pass);
        assert_eq!(h.press(tab()), Decision::Pass, "a key reached the application after the snapshot");
        assert_eq!(h.count(|e| matches!(e, Effect::Replace { .. })), 0);
    }

    #[test]
    fn stale_apply_command_sends_its_key() {
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        let fx = h.s.on_command(Command::ApplySwap { lineage: 99, key: Chord::new(SCAN_TAB, NO_MODS) }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(Chord::new(SCAN_TAB, NO_MODS))]);
        assert!(h.s.keys().swap.is_some(), "the current fix stays");
        let fx = h.s.on_command(Command::DismissSwap { lineage: 99 }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(Chord::new(SCAN_ESC, NO_MODS))]);
    }

    #[test]
    fn nothing_is_offered_or_swallowed_while_composing() {
        let mut h = spelled(Settings::default(), "Я напишу тебе превет");
        h.f.composing = true;
        h.f.before.push('ь');
        h.read();
        assert_eq!(h.log.last(), Some(&Effect::HideFix));
        assert_eq!(h.s.keys().swap, None);
        for scan in [SCAN_TAB, SCAN_ABOVE_TAB, SCAN_ESC] {
            assert_eq!(h.press(key(scan, NO_MODS)), Decision::Pass);
        }
        assert_eq!(h.count(|e| matches!(e, Effect::Replace { .. } | Effect::Insert { .. })), 0);
    }

    #[test]
    fn no_typo_check_without_dictionaries_or_in_private_fields() {
        let h = H::new("Я напишу тебе превет");
        assert_eq!((fixes_shown(&h), requested(&h)), (0, 1));
        let mut s = Suggester::new(Settings::default());
        s.set_speller(crate::typo::tests::speller());
        let f = Field { password: true, ..Field::text(NOTEPAD, 1, "Я напишу тебе превет", "") };
        assert!(!s.on_field(f, 1000).iter().any(|e| matches!(e, Effect::ShowFix { .. })));
    }

    fn emoji_list(h: &H) -> Option<List> {
        h.log.iter().rev().find_map(|e| match e {
            Effect::ShowList(l) => Some(l.clone()),
            _ => None,
        })
    }

    #[test]
    fn emoji_picker_opens_after_a_colon_and_tab_inserts_the_top_emoji() {
        let mut h = H::new("Это было так смешно");
        let old = h.ticket();
        let fx = h.s.on_reply(Reply::Word { ticket: old, text: " и мило".into() }, h.now);
        h.apply(fx);
        h.type_text(" :joy");
        let list = emoji_list(&h).expect("the picker is shown");
        assert_eq!((list.kind, list.anchor, list.numbered, list.selected), (ListKind::Emoji, Anchor::Caret, false, Some(0)));
        assert_eq!(list.items[0], ListItem { text: "😂".into(), label: ":joy:".into(), mark: false, emoji: false });
        assert_eq!(h.s.silence(), Some(Silence::Emoji));
        assert_eq!(h.s.keys().offered, None);
        assert!(h.log.contains(&Effect::Cancel { ticket: old }));
        // the model answers the request made before the picker opened
        let shows = h.count(|e| matches!(e, Effect::Show { .. }));
        h.reply_to(old, " и мило");
        assert_eq!(h.count(|e| matches!(e, Effect::Show { .. })), shows);
        assert_eq!(h.shown(), None);
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::Replace { delete: 4, after: 0, text: "😂".into() }]));
    }

    #[test]
    fn emoji_picker_filters_closes_on_space_and_takes_the_key_above_tab() {
        let mut h = H::new("Встретимся в 10");
        h.type_text(":30");
        assert_eq!(emoji_list(&h), None, "«10:30» is not a short name");
        h.type_text(" :+");
        assert_eq!(emoji_list(&h).unwrap().items[0].text, "👍", "one character already filters the open colon picker");
        h.type_text("1");
        assert_eq!(emoji_list(&h).unwrap().items[0].text, "👍");
        h.type_text(" ");
        assert_eq!(h.log.last(), Some(&Effect::HideList), "a space closes the picker");
        assert_eq!(h.s.keys().swap, None);
        h.type_text(":100:");
        assert_eq!(emoji_list(&h).unwrap().items[0].text, "💯");
        assert!(matches!(h.press(key(SCAN_ABOVE_TAB, NO_MODS)), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert_eq!(h.log.last(), Some(&Effect::Replace { delete: 5, after: 0, text: "💯".into() }));
    }

    // --- Labs: Word Alternatives and Synonyms ---

    const DIGIT_1: u16 = 0x02;
    const DIGIT_2: u16 = 0x03;
    const DIGIT_3: u16 = 0x04;
    const DIGIT_4: u16 = 0x05;
    const DIGIT_5: u16 = 0x06;
    const DIGIT_0: u16 = 0x0B;
    const LABS_KEY: Chord = Chord::new(0x1E, CTRL_ALT);

    // Explicit custom delay: legacy saved settings still request alternatives after 800 ms.
    fn alts_on(mode: ShowMode, key: Option<Chord>) -> Settings {
        let mut s = Settings::default();
        s.labs.alternatives = LabFeature { enabled: true, mode, delay_ms: 800, key };
        s
    }

    fn alt(word: &str) -> Alternative {
        Alternative { word: word.to_string(), probability: 0.2 }
    }

    impl H {
        fn tick_at(&mut self, at: u64) {
            self.now = at;
            let fx = self.s.tick(at);
            self.apply(fx);
        }
        fn alts_requests(&self) -> Vec<(u64, String, u32)> {
            self.log
                .iter()
                .filter_map(|e| match e {
                    Effect::RequestAlts { ticket, typed, count, .. } => Some((*ticket, typed.clone(), *count)),
                    _ => None,
                })
                .collect()
        }
        /// The stable start of each alternatives request, in order.
        fn alts_stables(&self) -> Vec<String> {
            self.log
                .iter()
                .filter_map(|e| match e {
                    Effect::RequestAlts { stable, .. } => Some(stable.clone()),
                    _ => None,
                })
                .collect()
        }
        fn synonym_requests(&self) -> Vec<(u64, SynonymsRequest)> {
            self.log
                .iter()
                .filter_map(|e| match e {
                    Effect::RequestSynonyms { ticket, request } => Some((*ticket, request.clone())),
                    _ => None,
                })
                .collect()
        }
        fn alts_reply(&mut self, ticket: u64, words: &[&str]) {
            let fx = self.s.on_reply(Reply::Alts { ticket, words: words.iter().map(|w| alt(w)).collect() }, self.now);
            self.apply(fx);
        }
        fn last_list(&self) -> Option<List> {
            self.log.iter().rev().find_map(|e| match e {
                Effect::ShowList(l) => Some(l.clone()),
                _ => None,
            })
        }
    }

    fn texts(l: &List) -> Vec<&str> {
        l.items.iter().map(|i| i.text.as_str()).collect()
    }

    /// «Thanks for the » with the suggestion «quick reply» shown at 1000 and alternatives asked for at 1800.
    fn alts_shown(settings: Settings) -> (H, u64) {
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Thanks for the ", ""));
        h.reply("quick reply");
        h.tick_at(1800);
        h.read(); // the periodic re-read keeps the snapshot fresh while the list is visible
        let t = h.alts_requests().last().expect("alternatives asked for").0;
        (h, t)
    }

    #[test]
    fn deleting_recorded_texts_drops_word_alternatives_asked_with_the_old_profile() {
        for answered in [false, true] {
            let mut h = H::with(alts_on(ShowMode::Pause, None), Field::text(NOTEPAD, 1, "Thanks for the ", ""));
            h.s.set_writing(earlier("notepad"), 0);
            h.f.element = 2; // a new field takes the profile
            h.read();
            h.reply("quick reply");
            h.tick_at(1800);
            let (t, typed, _) = h.alts_requests().last().cloned().expect("alternatives asked for");
            let stable = h.alts_stables().last().cloned().unwrap();
            assert!(stable.contains(EARLIER), "the alternatives request carries the profile: {stable}");
            assert!(!typed.contains(EARLIER), "in its stable start, not in the typed text: {typed}");
            if answered {
                h.alts_reply(t, &["fast", "kind"]);
                assert!(h.s.list_visible());
            }
            let fx = h.s.delete_writing(Vec::new(), 1, h.now);
            let gone = if answered { Effect::HideList } else { Effect::Cancel { ticket: t } };
            assert!(fx.contains(&gone), "answered = {answered}: {fx:?}");
            h.apply(fx);
            assert!(!h.s.list_visible());
            assert!(!h.requests().last().unwrap().1.stable.contains(EARLIER));
        }
    }

    #[test]
    fn word_alternatives_are_off_by_default() {
        assert!(!Settings::default().labs.alternatives.enabled);
        let mut h = H::new("Thanks for the ");
        h.reply("quick reply");
        for at in [1800, 2600, 5000] {
            h.tick_at(at);
        }
        assert_eq!(h.alts_requests(), vec![]);
        assert_eq!(h.s.keys().alternatives_key, None);
        assert_eq!(h.s.next_tick(), None);
    }

    #[test]
    fn alternatives_default_pause_is_2000_ms() {
        let mut settings = Settings::default();
        settings.labs.alternatives.enabled = true;
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Thanks for the ", ""));
        h.reply("quick reply");
        assert_eq!(h.s.next_tick(), Some(3000), "the field was read at 1000");
        h.tick_at(2999);
        assert!(h.alts_requests().is_empty());
        h.tick_at(3000);
        assert_eq!(h.alts_requests().len(), 1);
        h.tick_at(5000);
        assert_eq!(h.alts_requests().len(), 1, "one request per unchanged field");
    }

    #[test]
    fn alternatives_are_asked_for_once_after_a_pause_of_800_ms() {
        let mut h = H::with(alts_on(ShowMode::Pause, None), Field::text(NOTEPAD, 1, "Thanks for the ", ""));
        h.reply("quick reply");
        assert_eq!(h.s.next_tick(), Some(1800), "the pause started with the field read at 1000");
        h.tick_at(1799);
        assert_eq!(h.alts_requests(), vec![]);
        h.tick_at(1800);
        let ticket = h.requests()[0].0 + 1;
        assert_eq!(h.alts_requests(), vec![(ticket, "Thanks for the".to_string(), 5)]);
        h.now = 1950;
        h.read(); // the periodic re-read of an unchanged field
        h.tick_at(3000);
        assert_eq!(h.alts_requests().len(), 1, "one request per pause");
        assert_eq!(h.s.next_tick(), None);
    }

    /// «Привет, как прошла встреч» with the suggestion «а вчера» shown at 1000 and alternatives asked for at 1800,
    /// answered with `words`.
    fn strip_shown(settings: Settings, f: Field, words: &[&str]) -> (H, u64) {
        let mut h = H::with(settings, f);
        h.reply("а вчера");
        h.tick_at(1800);
        h.read();
        let t = h.alts_requests().last().expect("alternatives asked for").0;
        h.alts_reply(t, words);
        (h, t)
    }

    fn meeting() -> Field {
        Field::text(NOTEPAD, 1, "Привет, как прошла встреч", "")
    }

    fn labels(l: &List) -> Vec<&str> {
        l.items.iter().map(|i| i.label.as_str()).collect()
    }

    /// Without a typo: place 2 is what `Tab` takes (the word finished), place 3 the engine's best other
    /// word, place 4 the emoji of the word's meaning; place 1 is empty and its digit types itself, as `0` without
    /// Rewrite and `5`.
    #[test]
    fn strip_without_a_typo_shows_the_tab_word_another_word_and_an_emoji_in_their_places() {
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), meeting(), &["встреча", "встречи", "встрече"]);
        let list = h.last_list().expect("the strip is shown");
        assert_eq!((list.kind, list.anchor, list.numbered, list.selected), (ListKind::Strip, Anchor::Caret, true, Some(0)));
        assert_eq!(texts(&list), vec!["встреча", "встречи", "🤝"]);
        assert_eq!(labels(&list), vec!["1", "2", "3"], "numbered without gaps");
        assert!(list.items.iter().all(|i| !i.mark));
        assert_eq!(list.items.iter().map(|i| i.emoji).collect::<Vec<_>>(), vec![false, false, true]);
        assert!(h.s.list_visible());
        assert_eq!(h.s.keys().pick, Some(Pick { lineage: t, count: 0, esc: true, digits: true, places: 0b11100 }));
        // the empty Done that follows the alternatives changes nothing
        let n = h.log.len();
        h.reply_to(t, "");
        assert_eq!((h.log.len(), h.shown()), (n, Some("а вчера")));
        for digit in [DIGIT_4, DIGIT_0, DIGIT_5] {
            assert_eq!(h.press(key(digit, NO_MODS)), Decision::Pass, "{digit:#x}: no such place");
            h.read();
        }
        assert_eq!(h.press(key(DIGIT_2, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 1 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::Hide(HideReason::Command), Effect::Insert { text: "и".into() }]));
        assert!(!h.s.list_visible());
        h.land();
        assert_eq!(h.f.before, "Привет, как прошла встречи");
    }

    #[test]
    fn strip_place_2_is_tab_and_place_4_types_the_emoji_after_a_space() {
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), meeting(), &["встречи"]);
        assert_eq!(h.press(key(DIGIT_1, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 0 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::Insert { text: "а".into() }, Effect::Show { text: " вчера".into() }]));
        h.land();
        assert_eq!((h.f.before.as_str(), h.shown()), ("Привет, как прошла встреча", Some(" вчера")), "the rest stays for the next Tab");

        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), meeting(), &["встречи"]);
        assert_eq!(h.press(key(DIGIT_3, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 2 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::Hide(HideReason::Command), Effect::Insert { text: " 🤝".into() }]));
        // after a space, the emoji of the word before it and no second space
        let f = Field::text(NOTEPAD, 1, "Ну привет ", "");
        let mut h = H::with(alts_on(ShowMode::Pause, None), f);
        h.reply("как дела");
        h.tick_at(1800);
        h.read();
        let t = h.alts_requests().last().unwrap().0;
        h.alts_reply(t, &["как", "что"]);
        let list = h.last_list().unwrap();
        assert_eq!((texts(&list), labels(&list)), (vec!["как", "что", "👋"], vec!["1", "2", "3"]));
        h.press(key(DIGIT_3, NO_MODS));
        assert_eq!(h.log.last(), Some(&Effect::Insert { text: "👋".into() }));
    }

    /// The strip of a misspelled word under the caret: place 1 keeps the whole word, places 2
    /// and 3 replace the whole word, its letters after the caret too, as `Tab` does.
    #[test]
    fn strip_of_a_word_under_the_caret_replaces_the_whole_word() {
        let strip = |before: &str, after: &str, first: [&str; 2]| {
            let settings = Settings { complete_inside: true, ..alts_on(ShowMode::Pause, None) };
            let mut s = Suggester::new(settings);
            s.set_speller(crate::typo::tests::speller());
            let f = Field::text(NOTEPAD, 1, before, after);
            let mut h = H { s, gate: KeyGate::default(), now: 1000, f, log: Vec::new(), inserts: Vec::new() };
            h.read();
            assert_eq!(fixes_shown(&h), 1);
            h.tick_at(1800);
            h.read();
            let list = h.last_list().expect("the strip is shown");
            assert_eq!(texts(&list)[..2], first);
            let t = h.s.keys().pick.expect("digits choose").lineage;
            (h, t)
        };
        let sample = || strip("Мы закрыли задачу Iss", "eus и", ["«Isseus»", "Issues"]);
        let (mut h, t) = sample();
        assert_eq!(h.press(key(DIGIT_2, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 1 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::HideFix, Effect::Replace { delete: 3, after: 3, text: "Issues".into() }]), "{:?}", &h.log[h.log.len() - 3..]);
        // place 3, the second fix, in a word with two; no emoji in place 4: typed at the caret it would split the word
        let (mut h, t) = strip("Ну при", "ьвет", ["«приьвет»", "привет"]);
        assert_eq!(texts(&h.last_list().unwrap()), vec!["«приьвет»", "привет", "привьет"]);
        assert_eq!(h.press(key(DIGIT_3, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 2 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::HideFix, Effect::Replace { delete: 3, after: 4, text: "привьет".into() }]), "{:?}", &h.log[h.log.len() - 3..]);
        // place 1 keeps the whole word
        let (mut h, t) = sample();
        assert_eq!(h.press(key(DIGIT_1, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 0 })));
        assert!(!h.log.iter().any(|e| matches!(e, Effect::Replace { .. })), "the word stays");
        h.f.before = "Мы закрыли задачу Isse".into();
        h.f.after = "us и".into();
        h.read();
        assert_eq!(fixes_shown(&h), 1, "kept for the whole word: a caret moved inside it does not bring the fix back");
    }

    /// visible and asks the engine nothing.
    #[test]
    fn strip_with_a_typo_keeps_the_word_or_puts_a_fix_in_its_place() {
        let strip = || {
            let mut h = spelled(alts_on(ShowMode::Pause, None), "Ну приьвет");
            assert_eq!(fixes_shown(&h), 1);
            h.tick_at(1800);
            h.read();
            let list = h.last_list().expect("the strip is shown");
            assert_eq!(texts(&list), vec!["«приьвет»", "привет", "привьет", "👋"]);
            assert_eq!((labels(&list), list.selected), (vec!["1", "2", "3", "4"], Some(1)));
            assert_eq!(h.press(key(DIGIT_0, NO_MODS)), Decision::Pass, "0 is no place");
            h.read();
            assert_eq!(h.alts_requests(), vec![], "nothing asked of the engine");
            let t = h.s.keys().pick.expect("digits choose").lineage;
            (h, t)
        };
        let (mut h, t) = strip();
        assert_eq!(h.press(key(DIGIT_1, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 0 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::HideFix]), "{:?}", &h.log[h.log.len() - 3..]);
        assert!(!h.log.iter().any(|e| matches!(e, Effect::Replace { .. })));
        h.read();
        assert_eq!((fixes_shown(&h), h.s.keys().swap), (1, None), "not offered again for this word");

        let (mut h, t) = strip();
        assert_eq!(h.press(key(DIGIT_2, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 1 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::HideFix, Effect::Replace { delete: 7, after: 0, text: "привет".into() }]));
        let (mut h, t) = strip();
        assert_eq!(h.press(key(DIGIT_3, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 2 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::HideFix, Effect::Replace { delete: 7, after: 0, text: "привьет".into() }]));
        let (mut h, t) = strip();
        assert_eq!(h.press(key(DIGIT_4, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 3 })));
        assert_eq!(h.log.last(), Some(&Effect::Insert { text: " 👋".into() }), "the typed word stays");

        // Esc: the strip first, the fix stays for the next Esc; Tab is the fix's as before
        let (mut h, t) = strip();
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::CloseList { lineage: t })));
        assert!(!h.s.list_visible());
        h.read();
        assert!(h.s.keys().swap.is_some(), "the fix is still on offer");
        assert!(matches!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::DismissSwap { .. }))));
        let (mut h, _) = strip();
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        assert!(h.log.contains(&Effect::HideList));
    }

    fn with_rewrite(f: Field) -> Field {
        Field { access: RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false }, ..f }
    }

    /// Place 0 is the WritePilot mark where Rewrite is confirmed for the field; `0` starts it as `Ctrl+D` without a
    /// selection would. Alone it does not bring the strip.
    #[test]
    fn strip_place_0_starts_rewrite_and_alone_shows_no_strip() {
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), with_rewrite(meeting()), &["встречи"]);
        let list = h.last_list().unwrap();
        assert_eq!(labels(&list), vec!["1", "2", "3", "4"]);
        assert_eq!((list.items[0].mark, list.items[0].text.as_str(), list.selected), (true, "", Some(1)));
        assert_eq!(h.s.keys().pick.map(|p| p.places), Some(0b11101));
        assert_eq!(h.press(key(DIGIT_0, NO_MODS)), Decision::Pass, "0 is no place");
        h.read();
        assert_eq!(h.press(key(DIGIT_1, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 0 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::Hide(HideReason::Command), Effect::StartRewrite]), "{:?}", &h.log[h.log.len() - 3..]);
        h.read();
        assert!(h.s.rewrite_open());

        // by the key, no suggestion, no other word, no emoji: only place 0 would be filled
        let mut h = H::with(alts_on(ShowMode::Shortcut, Some(LABS_KEY)), with_rewrite(Field::text(NOTEPAD, 1, "Ыых ", "")));
        assert_eq!(h.press(key(0x1E, CTRL_ALT)), Decision::Swallow(Some(Command::ShowAlternatives)));
        let t = h.alts_requests()[0].0;
        h.alts_reply(t, &[]);
        assert_eq!(h.last_list(), None);
        assert!(!h.s.list_visible());
        assert_eq!(h.s.keys().pick, None);
    }

    /// Clicks choose a place like its digit, without a held key: the text goes in as a replacement of nothing.
    #[test]
    fn a_click_on_a_place_chooses_it_and_a_stale_or_other_list_takes_no_click() {
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), meeting(), &["встречи"]);
        let fx = h.s.on_list_click(t, 1, h.now);
        assert_eq!(fx, vec![Effect::HideList, Effect::Hide(HideReason::Command), Effect::Replace { delete: 0, after: 0, text: "и".into() }]);
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), meeting(), &["встречи"]);
        let fx = h.s.on_list_click(t, 0, h.now);
        assert_eq!(fx, vec![Effect::HideList, Effect::Replace { delete: 0, after: 0, text: "а".into() }, Effect::Show { text: " вчера".into() }]);
        h.apply(fx);
        h.f.before.push('а');
        h.now += 20;
        h.read();
        assert_eq!(h.shown(), Some(" вчера"));
        assert!(h.log.contains(&Effect::Completed { text: "а".into() }), "counted as a completion");
        // a reading older than the snapshot's life, a row past the strip, a list that is not the strip
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), meeting(), &["встречи"]);
        assert_eq!(h.s.on_list_click(t, 1, h.now + STALE_MS), vec![]);
        assert_eq!(h.s.on_list_click(t, 7, h.now), vec![]);
        assert!(h.s.list_visible());
        let (mut h, t) = synonyms_shown();
        assert_eq!(h.s.on_list_click(t, 0, h.now), vec![]);
        // with a typo: place 1 by a click keeps the word
        let mut h = spelled(alts_on(ShowMode::Pause, None), "Ну приьвет");
        h.tick_at(1800);
        h.read();
        let t = h.last_list().expect("the strip is shown").ticket;
        let fx = h.s.on_list_click(t, 0, h.now);
        assert_eq!(fx, vec![Effect::HideList, Effect::HideFix]);
    }

    /// The click names the strip it went down on ([`List::ticket`]); a click on a strip
    /// another has taken the place of since (the same places, other words) chooses nothing.
    #[test]
    fn a_click_on_a_strip_another_took_the_place_of_chooses_nothing() {
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), meeting(), &["встречи"]);
        assert_eq!(h.last_list().map(|l| l.ticket), Some(t), "the strip carries its ticket");
        assert_eq!(h.s.on_list_click(t.wrapping_sub(1), 1, h.now), vec![]);
        assert_eq!(h.s.on_list_click(t + 1, 1, h.now), vec![]);
        assert!(h.s.list_visible());
        assert!(!h.s.on_list_click(t, 1, h.now).is_empty(), "a click on this strip still chooses");
    }

    /// A digit swallowed for a strip that went in the meantime types itself: `1` for the first shown place.
    #[test]
    fn a_digit_for_a_strip_that_went_types_its_own_key() {
        let (mut h, t) = strip_shown(alts_on(ShowMode::Pause, None), with_rewrite(meeting()), &["встречи"]);
        h.type_text("и");
        assert!(!h.s.list_visible());
        let fx = h.s.on_command(Command::Pick { lineage: t, index: 0 }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(Chord::new(DIGIT_1, NO_MODS))]);
        let fx = h.s.on_command(Command::Pick { lineage: t, index: 2 }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(Chord::new(DIGIT_3, NO_MODS))]);
    }

    /// The strip and the emoji picker share the list window: no strip while the picker is open, by pause or by key.
    #[test]
    fn no_strip_next_to_the_emoji_picker() {
        let mut h = H::with(alts_on(ShowMode::Pause, Some(LABS_KEY)), Field::text(NOTEPAD, 1, "Это было так смешно", ""));
        h.reply(" и мило");
        h.type_text(" :joy");
        assert!(emoji_list(&h).is_some());
        h.tick_at(h.now + 5000);
        h.read();
        assert_eq!(h.alts_requests(), vec![]);
        assert_eq!(h.s.keys().alternatives_key, None);
        assert_eq!(h.press(key(0x1E, CTRL_ALT)), Decision::Pass);
        assert!(h.log.iter().all(|e| !matches!(e, Effect::ShowList(l) if l.kind == ListKind::Strip)));
    }

    #[test]
    fn trailing_space_option_adds_a_space_after_the_alternative() {
        let mut s = alts_on(ShowMode::Pause, None);
        s.trailing_space = true;
        let (mut h, t) = alts_shown(s);
        h.alts_reply(t, &["fast"]);
        h.press(key(DIGIT_2, NO_MODS));
        assert_eq!(h.log.last(), Some(&Effect::Insert { text: "fast ".into() }));
    }

    /// The stable start goes apart from the typed text, exactly as the suggestion's request has it, so
    /// the engine cuts only the typed text and reuses the prompt the suggestion read.
    #[test]
    fn word_alternatives_carry_the_stable_start_apart_from_the_typed_text() {
        let mut settings = alts_on(ShowMode::Pause, None);
        settings.instructions = "I am a lawyer.".into();
        // text after the caret is part of the stable start
        settings.complete_inside = true;
        let long = format!("{}Thanks for the ", "Dear colleague, I looked into it. ".repeat(400));
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, &long, "\nBest regards"));
        let prompt = h.requests().last().expect("a suggestion request").1.clone();
        h.reply("quick reply");
        h.tick_at(1800);
        let (_, typed, count) = h.alts_requests().last().cloned().expect("alternatives asked for");
        let stable = h.alts_stables().last().cloned().unwrap();
        assert_eq!(stable, prompt.stable, "the same stable start as the suggestion's request");
        assert!(stable.contains("I am a lawyer.") && stable.contains("Best regards"), "{stable}");
        assert!(!typed.contains("I am a lawyer."), "the typed text holds no instructions");
        assert_eq!(count, labs::MAX_ITEMS as u32);
        // the typed text is the suggestion's own window of the field, up to the last whole word
        assert_eq!(format!("{typed} "), prompt.typed);
        assert!(typed.ends_with("Thanks for the") && typed.len() < long.len());
        // no context at all: an empty stable start, as in the engine measurements
        let mut h = H::with(alts_on(ShowMode::Pause, None), Field::text(NOTEPAD, 1, "Thanks for the ", ""));
        h.reply("quick reply");
        h.tick_at(1800);
        assert_eq!(h.alts_stables(), vec![String::new()]);
    }

    #[test]
    fn inside_a_word_alternatives_keep_the_typed_letters_and_type_the_rest() {
        let mut h = H::with(alts_on(ShowMode::Pause, None), Field::text(NOTEPAD, 1, "I love my wo", ""));
        h.reply("rk and");
        h.tick_at(1800);
        h.read();
        let (t, typed, _) = h.alts_requests()[0].clone();
        assert_eq!(typed, "I love my", "the request ends before the current word");
        h.alts_reply(t, &["work", "world", "team", "Wonder", "wo"]);
        assert_eq!(texts(&h.last_list().unwrap())[..2], ["work", "world"], "place 2 finishes the word as Tab, place 3 the best other");
        assert_eq!(h.press(key(DIGIT_2, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 1 })));
        assert_eq!(h.log.last(), Some(&Effect::Insert { text: "rld".into() }));
    }

    #[test]
    fn typing_hides_the_list_and_a_reply_to_the_old_request_is_not_shown() {
        let (mut h, t) = alts_shown(alts_on(ShowMode::Pause, None));
        h.alts_reply(t, &["fast", "short"]);
        h.type_text("q");
        assert!(h.log.contains(&Effect::HideList));
        assert!(!h.s.list_visible());
        assert_eq!(h.s.keys().pick, None);
        // a pending request is cancelled by typing, and its late reply is dropped
        let (mut h, t) = alts_shown(alts_on(ShowMode::Pause, None));
        h.type_text("q");
        assert!(h.log.contains(&Effect::Cancel { ticket: t }));
        h.alts_reply(t, &["fast", "short"]);
        assert_eq!(h.last_list(), None);
        assert!(!h.s.list_visible());
    }

    /// The strip closes first; the suggestion under it stays for the next `Esc`.
    #[test]
    fn esc_closes_the_strip_first_and_then_the_suggestion() {
        let (mut h, t) = alts_shown(alts_on(ShowMode::Pause, None));
        h.alts_reply(t, &["fast"]);
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::CloseList { lineage: t })));
        assert_eq!(h.log.last(), Some(&Effect::HideList));
        assert!(!h.s.list_visible());
        assert_eq!(h.shown(), Some("quick reply"));
        h.read();
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::Dismiss { lineage: 1 })));
        assert_eq!(h.log.last(), Some(&Effect::Hide(HideReason::Dismissed)));
        h.tick_at(h.now + 1000);
        assert_eq!(h.alts_requests().len(), 1, "the closed strip does not come back in the same pause");
    }

    #[test]
    fn shortcut_mode_shows_alternatives_only_by_the_key() {
        let mut h = H::with(alts_on(ShowMode::Shortcut, Some(LABS_KEY)), Field::text(NOTEPAD, 1, "Thanks for the ", ""));
        h.reply("quick reply");
        h.tick_at(5000);
        assert_eq!(h.alts_requests(), vec![]);
        assert_eq!(h.s.next_tick(), None);
        h.read();
        assert_eq!(h.s.keys().alternatives_key, Some(LABS_KEY));
        assert_eq!(h.press(key(0x1E, CTRL_ALT)), Decision::Swallow(Some(Command::ShowAlternatives)));
        assert_eq!(h.alts_requests().len(), 1);
        // in the pause mode the key asks at once too
        let mut h = H::with(alts_on(ShowMode::Pause, Some(LABS_KEY)), Field::text(NOTEPAD, 1, "Thanks for the ", ""));
        h.reply("quick reply");
        h.press(key(0x1E, CTRL_ALT));
        assert_eq!(h.alts_requests().len(), 1, "before the pause ran out");
        // without a suggestion in a field where the force key would get one
        let mut h = H::with(alts_on(ShowMode::Shortcut, Some(LABS_KEY)), Field::text(NOTEPAD, 1, "Hi ", ""));
        assert_eq!(h.s.silence(), Some(Silence::FewWords));
        assert_eq!(h.press(key(0x1E, CTRL_ALT)), Decision::Swallow(Some(Command::ShowAlternatives)));
        assert_eq!(h.alts_requests()[0].1, "Hi");
        // not in a password field or with text selected
        let f = Field { password: true, ..Field::text(NOTEPAD, 1, "Thanks for the ", "") };
        let mut h = H::with(alts_on(ShowMode::Shortcut, Some(LABS_KEY)), f);
        assert_eq!(h.s.keys().alternatives_key, None);
        assert_eq!(h.press(key(0x1E, CTRL_ALT)), Decision::Pass);
        let f = Field { has_selection: true, selected: "the".into(), ..Field::text(NOTEPAD, 1, "Thanks for ", "") };
        let h = H::with(alts_on(ShowMode::Shortcut, Some(LABS_KEY)), f);
        assert_eq!(h.s.keys().alternatives_key, None);
    }

    fn selected(before: &str, sel: &str, after: &str) -> Field {
        let access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        Field { has_selection: true, selected: sel.into(), access, ..Field::text(NOTEPAD, 1, before, after) }
    }

    /// «The quick fox» with «quick» selected at 1000 and synonyms shown.
    fn synonyms_shown() -> (H, u64) {
        let mut h = H::with(Settings::default(), selected("The ", "quick", " fox"));
        h.tick_at(2500);
        h.read();
        let t = h.synonym_requests()[0].0;
        h.reply_to(t, "1. fast\n- rapid\nquick\nSpeedy");
        (h, t)
    }

    #[test]
    fn explicit_synonyms_pause_of_600_ms_is_preserved() {
        let mut settings = Settings::default();
        settings.labs.synonyms.delay_ms = 600;
        let mut h = H::with(settings, selected("The ", "quick", " fox"));
        assert_eq!(h.s.next_tick(), Some(1600));
        h.tick_at(1599);
        assert!(h.synonym_requests().is_empty());
        h.tick_at(1600);
        assert_eq!(h.synonym_requests().len(), 1);
    }

    #[test]
    fn synonyms_of_a_selection_that_stayed_put_for_1500_ms() {
        assert!(Settings::default().labs.synonyms.enabled);
        let mut h = H::with(Settings::default(), selected("The ", "quick", " fox"));
        assert_eq!(requested(&h), 0, "no suggestion with text selected");
        assert_eq!(h.s.next_tick(), Some(2500));
        h.tick_at(2499);
        assert_eq!(h.synonym_requests().len(), 0);
        h.tick_at(2500);
        let reqs = h.synonym_requests();
        assert_eq!(reqs.len(), 1);
        let (t, req) = &reqs[0];
        assert!(!req.instruction.contains("quick"), "the selection is data, not part of the instruction");
        let v: serde_json::Value = serde_json::from_str(&req.text).unwrap();
        assert_eq!((v["selected_text"].as_str(), v["text_before"].as_str(), v["text_after"].as_str()), (Some("quick"), Some("The "), Some(" fox")));
        h.reply_to(*t, "1. fast\n- rapid\nquick\nSpeedy");
        let list = h.last_list().unwrap();
        assert_eq!((list.kind, list.anchor, list.numbered), (ListKind::Synonyms, Anchor::Selection, true));
        assert_eq!(texts(&list), vec!["fast", "rapid", "speedy"]);
        h.tick_at(4000);
        assert_eq!(h.synonym_requests().len(), 1, "one request per selection");
    }

    #[test]
    fn a_digit_replaces_the_selection() {
        let (mut h, t) = synonyms_shown();
        assert_eq!(h.press(key(DIGIT_2, NO_MODS)), Decision::Swallow(Some(Command::Pick { lineage: t, index: 1 })));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::ReplaceSelection { text: "rapid".into() }]));
        assert!(!h.s.list_visible());
    }

    /// The setting «choose a list item with a digit» off: the lists come without numbers, the hook does
    /// not take the digits, and a digit typed over the selection is the application's.
    #[test]
    fn with_digits_off_the_lists_are_unnumbered_and_digits_pass() {
        let mut s = Settings::default();
        s.labs.digits = false;
        let mut h = H::with(s, selected("The ", "quick", " fox"));
        h.tick_at(2500);
        h.read();
        let t = h.synonym_requests()[0].0;
        h.reply_to(t, "1. fast\n- rapid\nquick\nSpeedy");
        let list = h.last_list().expect("the synonyms are still shown");
        assert_eq!((list.kind, list.numbered), (ListKind::Synonyms, false));
        assert_eq!(texts(&list), vec!["fast", "rapid", "speedy"]);
        assert!(h.s.list_visible());
        assert_eq!(h.s.keys().pick, Some(Pick { lineage: t, count: 3, esc: true, digits: false, places: 0 }));
        let n = h.log.len();
        assert_eq!(h.press(key(DIGIT_2, NO_MODS)), Decision::Pass, "2 types itself");
        assert!(!h.log[n..].iter().any(|e| matches!(e, Effect::ReplaceSelection { .. })));

        let mut s = alts_on(ShowMode::Pause, None);
        s.labs.digits = false;
        let (mut h, t) = alts_shown(s);
        h.alts_reply(t, &["quick", "fast", "short"]);
        let list = h.last_list().expect("the alternatives are still shown");
        assert_eq!((list.kind, list.numbered, texts(&list)), (ListKind::Strip, false, vec!["quick", "fast"]));
        assert_eq!(h.s.keys().pick.map(|p| p.digits), Some(false));
        assert_eq!(h.press(key(DIGIT_1, NO_MODS)), Decision::Pass);
        h.read();
        assert_eq!(h.press(KeyEvent { numpad: Some(1), ..key(0x4F, NO_MODS) }), Decision::Pass, "numpad 1 too");
    }

    /// Only the digits are turned off: `Esc` still closes the list.
    #[test]
    fn with_digits_off_esc_still_closes_the_list() {
        let mut s = Settings::default();
        s.labs.digits = false;
        let mut h = H::with(s, selected("The ", "quick", " fox"));
        h.tick_at(2500);
        h.read();
        let t = h.synonym_requests()[0].0;
        h.reply_to(t, "fast\nrapid");
        assert!(h.s.list_visible());
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::CloseList { lineage: t })));
        assert!(!h.s.list_visible());
    }

    #[test]
    fn digits_choose_by_default() {
        assert!(Settings::default().labs.digits, "on by default");
    }

    #[test]
    fn changed_or_removed_selection_hides_the_synonyms() {
        let (mut h, _) = synonyms_shown();
        h.f.has_selection = false;
        h.f.selected.clear();
        h.read();
        assert_eq!(h.log.last(), Some(&Effect::HideList));
        assert!(!h.s.list_visible());
        // a new selection is asked for after its own pause; the old request is cancelled when the selection moves
        let mut h = H::with(Settings::default(), selected("The ", "quick", " fox"));
        h.tick_at(2500);
        let t = h.synonym_requests()[0].0;
        h.now = 2600;
        h.f = selected("The quick ", "fox", "");
        h.read();
        assert!(h.log.contains(&Effect::Cancel { ticket: t }));
        h.reply_to(t, "fast");
        assert_eq!(h.last_list(), None, "the reply for the old selection is not shown");
        assert_eq!(h.s.next_tick(), Some(4100));
        h.tick_at(4100);
        assert_eq!(h.synonym_requests().len(), 2);
    }

    #[test]
    fn no_synonyms_for_long_multiline_or_private_selections() {
        for f in [
            selected("", "one two three four five six", ""),
            selected("", "quick\nfox", ""),
            selected("", "2026", ""),
            Field { password: true, ..selected("", "quick", "") },
            Field { composing: true, ..selected("", "quick", "") },
            Field { readable: false, ..selected("", "quick", "") },
            selected("", "", ""),
        ] {
            let mut h = H::with(Settings::default(), f.clone());
            h.tick_at(5000);
            assert_eq!(h.synonym_requests().len(), 0, "{f:?}");
        }
        let mut s = Settings::default();
        s.rules.set(RuleKey::App("notepad".into()), AppRule { excluded: true, ..AppRule::default() });
        let mut h = H::with(s, selected("", "quick", ""));
        h.tick_at(5000);
        assert_eq!(h.synonym_requests().len(), 0, "excluded app");
    }

    #[test]
    fn esc_closes_the_synonyms_and_does_not_reach_the_application() {
        let (mut h, t) = synonyms_shown();
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::CloseList { lineage: t })));
        assert_eq!(h.log.last(), Some(&Effect::HideList));
        assert_eq!(h.count(|e| matches!(e, Effect::SendKey(_))), 0);
        assert!(!h.s.list_visible());
        h.tick_at(5000);
        assert_eq!(h.synonym_requests().len(), 1, "closed lists stay closed for that selection");
    }

    #[test]
    fn synonyms_without_items_show_no_list_and_a_failed_request_ends_quietly() {
        let mut h = H::with(Settings::default(), selected("The ", "quick", " fox"));
        h.tick_at(2500);
        let t = h.synonym_requests()[0].0;
        h.reply_to(t, "quick\n\n1.");
        assert_eq!((h.last_list(), h.s.list_visible()), (None, false));
        let mut h = H::with(Settings::default(), selected("The ", "quick", " fox"));
        h.tick_at(2500);
        let t = h.synonym_requests()[0].0;
        let fx = h.s.on_reply(Reply::Ended { ticket: t }, 2600);
        assert_eq!(fx, vec![]);
        h.f.has_selection = false;
        h.read();
        assert!(!h.log.contains(&Effect::Cancel { ticket: t }), "nothing to cancel any more");
    }

    #[test]
    fn synonyms_shortcut_mode_and_focus_loss() {
        let mut s = Settings::default();
        s.labs.synonyms = LabFeature { enabled: true, mode: ShowMode::Shortcut, delay_ms: 600, key: Some(LABS_KEY) };
        let mut h = H::with(s, selected("The ", "quick", " fox"));
        h.tick_at(5000);
        assert_eq!(h.synonym_requests().len(), 0);
        h.read();
        assert_eq!(h.s.keys().synonyms_key, Some(LABS_KEY));
        assert_eq!(h.press(key(0x1E, CTRL_ALT)), Decision::Swallow(Some(Command::ShowSynonyms)));
        let t = h.synonym_requests()[0].0;
        h.reply_to(t, "fast");
        assert!(h.s.list_visible());
        let fx = h.s.on_focus_lost();
        assert_eq!(fx, vec![Effect::HideList]);
        assert!(!h.s.list_visible());
    }

    // --- Battery Settings ---

    impl H {
        fn battery(&mut self, on: bool) {
            let fx = self.s.set_on_battery(on, self.now);
            self.apply(fx);
        }
        fn last_max_words(&self) -> Option<u32> {
            self.log.iter().rev().find_map(|e| match e {
                Effect::Request { max_words, .. } => Some(*max_words),
                _ => None,
            })
        }
    }

    fn on_battery_settings(battery: BatterySettings, length: CompletionLength) -> Settings {
        Settings { battery, length, ..Settings::default() }
    }

    #[test]
    fn battery_options_off_change_nothing_on_battery() {
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        let before = h.log.len();
        h.battery(true);
        assert_eq!(h.log.len(), before, "no effects");
        assert_eq!(h.shown(), Some(" reply, I will check"));
        h.type_text(" x");
        assert_eq!(h.s.silence(), None);
        assert_eq!(h.last_max_words(), Some(6));
    }

    #[test]
    fn on_demand_only_on_battery_waits_for_the_force_key_and_mains_brings_suggestions_back() {
        let battery = BatterySettings { on_demand_only: true, ..BatterySettings::default() };
        let mut h = H::with(on_battery_settings(battery, CompletionLength::Medium), Field::text(NOTEPAD, 1, "Thanks for the quick", ""));
        h.reply(" reply, I will check");
        let t = h.ticket();
        h.battery(true);
        assert!(h.log.ends_with(&[Effect::Hide(HideReason::Settings)]), "{:?}", h.log);
        assert_eq!(h.shown(), None);
        assert_eq!(h.s.silence(), Some(Silence::Battery));
        assert_eq!(Silence::Battery.label_ru(), "на батарее: только по запросу");
        assert_eq!(Silence::Battery.label_en(), "on battery: on request only");
        h.type_text(" and");
        assert_eq!(requested(&h), 1, "no suggestion by itself on battery");
        assert_eq!(h.press(key(SCAN_ABOVE_TAB, CTRL)), Decision::Swallow(Some(Command::Force)));
        assert_eq!(requested(&h), 2, "the force key asks");
        assert_ne!(h.ticket(), t);
        h.reply(" thanks");
        assert_eq!(h.shown(), Some(" thanks"));
        // another field on battery: silent again
        h.f = Field::text(NOTEPAD, 2, "Another field with words", "");
        h.read();
        assert_eq!(h.s.silence(), Some(Silence::Battery));
        assert_eq!(requested(&h), 2);
        h.battery(false);
        assert_eq!(h.s.silence(), None);
        assert_eq!(requested(&h), 3, "back on mains: suggestions come by themselves");
    }

    #[test]
    fn shorter_on_battery_asks_for_fewer_words() {
        for (length, mains, battery) in [(CompletionLength::Long, 12, 6), (CompletionLength::Medium, 6, 3), (CompletionLength::Short, 3, 3)] {
            let shorter = BatterySettings { shorter: true, ..BatterySettings::default() };
            let mut h = H::with(on_battery_settings(shorter, length), Field::text(NOTEPAD, 1, "Count with me please", ""));
            assert_eq!(h.last_max_words(), Some(mains));
            h.battery(true);
            assert_eq!(h.last_max_words(), Some(battery), "{length:?}");
            h.reply(" one two three four five six seven eight nine ten eleven twelve thirteen");
            let shown = h.shown().unwrap_or_default().split_whitespace().count();
            assert_eq!(shown, battery as usize, "{length:?}");
            h.battery(false);
            assert_eq!(h.last_max_words(), Some(mains));
        }
    }

    // --- the open Rewrite window and the keys ---

    #[test]
    fn the_open_rewrite_window_owns_enter_tab_and_esc_until_it_closes_or_takes_the_focus() {
        let mut f = Field::text("chrome.exe", 1, "Text to rewrite here", "");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        let mut h = H::with(Settings::default(), f);
        assert!(!h.s.keys().rewrite_open);
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert!(h.s.keys().rewrite_open, "the window is open");
        let enter = Chord::new(crate::keys::SCAN_ENTER, NO_MODS);
        assert_eq!(h.s.on_command(Command::RewriteAccept { key: enter }, 3000), vec![Effect::AcceptRewrite]);
        // the window decides what Esc does: back from its options, or it closes the session itself
        assert_eq!(h.s.on_command(Command::RewriteCancel { key: Chord::new(SCAN_ESC, NO_MODS) }, 3000),
            vec![Effect::RewriteKey(RewriteWindowKey::Escape)]);
        h.s.set_rewrite_window_focus(true);
        assert!(!h.s.keys().rewrite_open, "typing an instruction in the window");
        h.s.set_rewrite_window_focus(false);
        assert!(h.s.keys().rewrite_open);
        h.s.rewrite_finished(3100);
        assert!(!h.s.keys().rewrite_open, "closed");
        assert_eq!(
            h.s.on_command(Command::RewriteAccept { key: enter }, 3200),
            vec![Effect::SendKey(enter)],
            "a key decided before the window closed goes back to the application"
        );
    }

    /// The window's own keys reach it as [`Effect::RewriteKey`], `Esc` too: only the window knows whether
    /// its strip shows the options of Style or Translate, so it decides between going back and closing; after the
    /// window closed the keys are the application's.
    #[test]
    fn the_open_rewrite_window_gets_its_tab_digits_and_esc() {
        let mut f = Field::text("chrome.exe", 1, "Text to rewrite here", "");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        let mut h = H::with(Settings::default(), f);
        let tab = Chord::new(SCAN_TAB, NO_MODS);
        let esc = Chord::new(SCAN_ESC, NO_MODS);
        assert_eq!(h.s.on_command(Command::RewriteCancel { key: esc }, 2000), vec![Effect::SendKey(esc)],
            "no window: Esc is the application's");
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert_eq!(h.s.on_command(Command::RewriteKey { key: tab, what: RewriteKey::Next }, 3000),
            vec![Effect::RewriteKey(RewriteWindowKey::Next)]);
        assert_eq!(h.s.on_command(Command::RewriteKey { key: tab, what: RewriteKey::Previous }, 3000),
            vec![Effect::RewriteKey(RewriteWindowKey::Previous)]);
        assert_eq!(h.s.on_command(Command::RewriteKey { key: Chord::new(0x02, NO_MODS), what: RewriteKey::Digit(1) }, 3000),
            vec![Effect::RewriteKey(RewriteWindowKey::Digit(1))]);
        assert_eq!(h.s.on_command(Command::RewriteCancel { key: esc }, 3000), vec![Effect::RewriteKey(RewriteWindowKey::Escape)]);
        assert!(h.s.keys().rewrite_open, "the logic does not close the session on Esc: the window answers");
        h.s.rewrite_finished(3100);
        assert_eq!(h.s.on_command(Command::RewriteKey { key: tab, what: RewriteKey::Next }, 3200), vec![Effect::SendKey(tab)]);
        assert_eq!(h.s.on_command(Command::RewriteCancel { key: esc }, 3200), vec![Effect::SendKey(esc)]);
    }

    // The hint was drawn over the open Rewrite window, where `Tab`
    // replaces the text instead of taking the hint.
    #[test]
    fn no_hint_is_shown_or_asked_for_while_the_rewrite_window_is_open() {
        let mut f = Field::text("chrome.exe", 1, "Could you please send", "");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        let mut h = H::with(Settings::default(), f);
        h.reply(" me the file");
        assert_eq!(h.shown(), Some(" me the file"));
        h.log.clear();
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert!(h.log.contains(&Effect::Hide(HideReason::Command)), "{:?}", h.log);
        assert!(h.log.contains(&Effect::StartRewrite));
        assert_eq!(h.shown(), None);
        assert_eq!(h.s.silence(), Some(Silence::Rewrite));
        // typing in the same field while the window is open: nothing is asked for, nothing shown
        h.log.clear();
        h.type_text(" now");
        assert_eq!(requested(&h), 0, "{:?}", h.log);
        assert_eq!(h.count(|e| matches!(e, Effect::Show { .. })), 0);
        // not even by the force key
        h.log.clear();
        let fx = h.s.on_command(Command::Force, h.now);
        h.apply(fx);
        assert_eq!(requested(&h), 0, "{:?}", h.log);
        // the window closed: suggestions come back with the next change of the field
        h.s.rewrite_finished(h.now);
        assert_eq!(h.s.silence(), None);
        h.type_text(" a");
        assert!(requested(&h) > 0);
        assert!(!h.s.keys().rewrite_open);
    }

    // --- the Rewrite window, undrawn suggestions, failed inserts, lists and Esc ---

    fn rewrite_field(app: &str, element: u64) -> Field {
        let mut f = Field::text(app, element, "Text to rewrite here", "");
        f.access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        f
    }

    const ENTER: KeyEvent = KeyEvent { scan: crate::keys::SCAN_ENTER, down: true, mods: NO_MODS, numpad: None, own: false };

    #[test]
    fn the_rewrite_window_keys_belong_to_the_field_ctrl_d_was_pressed_in() {
        let mut h = H::with(Settings::default(), rewrite_field("chrome.exe", 1));
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert!(h.s.keys().rewrite_open && h.s.rewrite_open());
        // a click into another application: its Enter is its own, and the Rewrite closes
        h.f = Field::text("slack.exe", 9, "ok, see you", "");
        h.now += 100;
        h.log.clear();
        h.read();
        assert_eq!(h.log.first(), Some(&Effect::CancelRewrite), "the window is told to close");
        assert!(!h.s.keys().rewrite_open);
        assert_eq!(h.press(ENTER), Decision::Pass, "Enter reaches the other application");
        // back in the first field nothing is left of the Rewrite
        h.f = rewrite_field("chrome.exe", 1);
        h.now += 100;
        h.read();
        assert!(!h.s.keys().rewrite_open);
        assert_eq!(h.count(|e| *e == Effect::CancelRewrite), 1);
        // another field of the same application closes it too
        let mut h = H::with(Settings::default(), rewrite_field("chrome.exe", 1));
        h.press(key(SCAN_D, CTRL));
        h.f = rewrite_field("chrome.exe", 2);
        h.read();
        assert!(h.log.contains(&Effect::CancelRewrite));
        assert_eq!(h.press(ENTER), Decision::Pass);
    }

    #[test]
    fn the_rewrite_survives_its_own_window_taking_the_focus_and_a_lost_reading() {
        let mut h = H::with(Settings::default(), rewrite_field("chrome.exe", 1));
        h.s.add_own_app("WritePilot.exe");
        h.press(key(SCAN_D, CTRL));
        // the instruction field of the Rewrite window: the reading may come before the window reports its focus
        h.f = Field::text("writepilot.exe", 77, "shorter", "");
        h.read();
        assert!(!h.log.contains(&Effect::CancelRewrite), "WritePilot's own window is not another application");
        assert!(!h.s.keys().rewrite_open, "but its keys are its own");
        h.s.set_rewrite_window_focus(true);
        h.read();
        h.s.set_rewrite_window_focus(false);
        h.f = rewrite_field("chrome.exe", 1);
        h.now += 50;
        h.read();
        assert!(h.s.keys().rewrite_open, "back in the field: Enter accepts again");
        assert_eq!(h.press(ENTER), Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(crate::keys::SCAN_ENTER, NO_MODS) })));
        // with the window's focus reported, any field read meanwhile is the window's
        h.s.set_rewrite_window_focus(true);
        h.f = Field::text("some-helper.exe", 3, "", "");
        h.read();
        assert!(!h.log.contains(&Effect::CancelRewrite));
        // the focus is lost for a moment (failed input): no keys are taken, the Rewrite stays
        h.s.set_rewrite_window_focus(false);
        h.f = rewrite_field("chrome.exe", 1);
        h.read();
        let fx = h.s.on_focus_lost();
        h.apply(fx);
        assert!(!h.s.keys().rewrite_open);
        h.read();
        assert!(h.s.keys().rewrite_open);
        assert!(!h.log.contains(&Effect::CancelRewrite));
    }

    #[test]
    fn the_rewrite_survives_the_window_process_taking_the_focus_before_it_reports_it() {
        // the Rewrite window is drawn by WritePilot.UI.exe: its instruction field is read before the
        // window process reports the focus, and that reading must not close the Rewrite either
        let mut h = H::with(Settings::default(), rewrite_field("chrome.exe", 1));
        h.s.add_own_app("WritePilot.exe");
        h.s.add_own_app("WritePilot.UI.exe");
        h.press(key(SCAN_D, CTRL));
        h.f = Field::text("WritePilot.UI.exe", 78, "shorter", "");
        h.read();
        assert!(!h.log.contains(&Effect::CancelRewrite), "the window process is not another application");
        assert!(!h.s.keys().rewrite_open, "but its keys are its own");
        h.s.set_rewrite_window_focus(true);
        h.read();
        h.s.set_rewrite_window_focus(false);
        h.f = rewrite_field("chrome.exe", 1);
        h.now += 50;
        h.read();
        assert!(h.s.keys().rewrite_open, "back in the field: Enter accepts again");
        // another application still closes it
        h.f = Field::text("notepad.exe", 5, "", "");
        h.read();
        assert!(h.log.contains(&Effect::CancelRewrite));
    }

    #[test]
    fn the_rewrite_mark_runs_out_with_the_snapshot() {
        let mut h = H::with(Settings::default(), rewrite_field("chrome.exe", 1));
        h.press(key(SCAN_D, CTRL));
        let k = h.s.keys();
        assert!(k.rewrite_open);
        assert_eq!(k.valid_until, 1000 + STALE_MS, "valid as long as the last reading of the field");
        h.now = 1000 + STALE_MS;
        assert_eq!(h.press(ENTER), Decision::Pass, "nothing confirmed the focus for STALE_MS");
        h.read();
        assert_eq!(h.press(ENTER), Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(crate::keys::SCAN_ENTER, NO_MODS) })));
    }

    #[test]
    fn a_suggestion_the_window_could_not_draw_is_not_offered_to_the_keys() {
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        assert!(h.s.keys().offered.is_some());
        h.s.set_suggestion_drawn(false);
        h.gate.publish(h.s.keys());
        assert_eq!(h.s.keys().offered, None);
        assert_eq!(h.s.undrawn(), Some(" reply, I will check"));
        assert_eq!(h.s.silence(), Some(Silence::CaretUnknown));
        assert_eq!(h.s.silence().unwrap().label_ru(), "положение каретки неизвестно");
        assert_eq!(h.press(tab()), Decision::Pass, "Tab types no text the user never saw");
        assert!(h.inserts.is_empty());
        h.read();
        h.s.set_suggestion_drawn(true);
        h.gate.publish(h.s.keys());
        assert_eq!((h.s.silence(), h.s.undrawn()), (None, None));
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        // without a suggestion the mark says nothing
        let mut h = H::new("Thanks for the quick");
        h.s.set_suggestion_drawn(false);
        assert_eq!(h.s.silence(), None);
    }

    #[test]
    fn a_failed_insert_gives_the_key_back_only_into_the_same_field() {
        let tab_key = Chord::new(SCAN_TAB, NO_MODS);
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        assert_eq!(h.inserts, vec![" reply,"]);
        let fx = h.s.on_insert_failed(true);
        assert_eq!(fx.last(), Some(&Effect::SendKey(tab_key)), "the input did not go through: Tab is the application's");
        assert!(fx.contains(&Effect::Hide(HideReason::FocusLost)));
        assert_eq!(h.s.on_insert_failed(true), vec![], "one key, given back once");
        // the focus went elsewhere: no Tab into the other field
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        h.press(tab());
        let fx = h.s.on_insert_failed(false);
        assert!(!fx.iter().any(|e| matches!(e, Effect::SendKey(_))), "{fx:?}");
        assert!(fx.contains(&Effect::Hide(HideReason::FocusLost)));
        // the key above Tab comes back as itself
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        h.press(key(SCAN_ABOVE_TAB, NO_MODS));
        assert_eq!(h.s.on_insert_failed(true).last(), Some(&Effect::SendKey(Chord::new(SCAN_ABOVE_TAB, NO_MODS))));
    }

    #[test]
    fn rewrite_before_the_synonyms_pause_runs_out_gets_no_synonyms_request() {
        let mut h = H::with(Settings::default(), selected("The ", "quick fox", " jumps"));
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert_eq!(h.log.last(), Some(&Effect::StartRewrite));
        h.tick_at(2500);
        h.tick_at(3000);
        assert_eq!(h.synonym_requests().len(), 0, "the Rewrite in the engine's only Rewrite slot is not cancelled");
        assert_eq!(h.s.next_tick(), None);
        let fx = h.s.rewrite_finished(3100);
        h.apply(fx);
        h.tick_at(4000);
        assert_eq!(h.synonym_requests().len(), 0, "the same selection does not pop up after the Rewrite window");
        h.f = selected("The quick ", "fox", " jumps");
        h.read();
        h.tick_at(5499);
        assert_eq!(h.synonym_requests().len(), 0, "the new selection has its full pause");
        h.tick_at(5500);
        assert_eq!(h.synonym_requests().len(), 1, "a new selection after the Rewrite");
        // a pending synonyms request is cancelled by Ctrl+D
        let mut h = H::with(Settings::default(), selected("The ", "quick", " fox"));
        h.tick_at(2500);
        h.read();
        let t = h.synonym_requests()[0].0;
        h.press(key(SCAN_D, CTRL));
        assert!(h.log.ends_with(&[Effect::Cancel { ticket: t }, Effect::StartRewrite]));
    }

    #[test]
    fn rewrite_closes_a_visible_synonyms_list() {
        let (mut h, _) = synonyms_shown();
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::StartRewrite]));
        assert!(!h.s.list_visible());
        assert_eq!(h.s.keys().pick, None);
        assert_eq!(h.press(key(DIGIT_1, NO_MODS)),
            Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(DIGIT_1, NO_MODS), what: RewriteKey::Digit(1) })),
            "digits go to the Rewrite window (its Translate), not to the selection's list");
    }

    #[test]
    fn accepting_the_suggestion_takes_the_alternatives_away() {
        let (mut h, t) = alts_shown(alts_on(ShowMode::Pause, None));
        h.alts_reply(t, &["fast", "short"]);
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        assert!(h.log.ends_with(&[Effect::HideList, Effect::Insert { text: "quick".into() }, Effect::Show { text: " reply".into() }]));
        assert!(!h.s.list_visible());
        h.read();
        assert_eq!(h.s.keys().pick, None);
        assert_eq!(h.press(key(DIGIT_1, NO_MODS)), Decision::Pass, "no «quickfast»");
        // a pending request goes too
        let (mut h, t) = alts_shown(alts_on(ShowMode::Pause, None));
        h.press(key(SCAN_ABOVE_TAB, NO_MODS));
        assert!(h.log.contains(&Effect::Cancel { ticket: t }));
        h.alts_reply(t, &["fast"]);
        assert_eq!(h.last_list(), None);
    }

    #[test]
    fn esc_left_alone_does_not_close_a_list() {
        let settings = Settings { esc_mode: EscMode::Ignore, ..Settings::default() };
        let mut h = H::with(settings, selected("The ", "quick", " fox"));
        h.tick_at(2500);
        h.read();
        let t = h.synonym_requests()[0].0;
        h.reply_to(t, "fast");
        assert_eq!(h.s.keys().pick, Some(Pick { lineage: t, count: 1, esc: false, digits: true, places: 0 }));
        assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Pass);
        assert!(h.s.list_visible());
    }

    #[test]
    fn esc_on_a_typo_fix_neither_pauses_nor_turns_the_app_off() {
        for esc_mode in [EscMode::Pause, EscMode::OffInApp] {
            let mut h = spelled(Settings { esc_mode, ..Settings::default() }, "Я напишу тебе превет");
            assert_eq!(requested(&h), 0, "a typo holds the suggestion back");
            assert_eq!(h.press(key(SCAN_ESC, NO_MODS)), Decision::Swallow(Some(Command::DismissSwap { lineage: 1 })));
            assert_eq!(h.s.silence(), None, "{esc_mode:?}");
            h.read();
            assert_eq!(requested(&h), 1, "{esc_mode:?}: the suggestion comes back at once");
        }
    }

    #[test]
    fn no_synonyms_where_the_selection_cannot_be_replaced() {
        let mut f = selected("The ", "quick", " fox");
        f.access.replace = false;
        let mut h = H::with(Settings::default(), f);
        h.tick_at(5000);
        assert_eq!(h.synonym_requests().len(), 0);
        assert_eq!(h.s.next_tick(), None);
    }

    #[test]
    fn on_demand_only_on_battery_keeps_typo_fixes_and_the_emoji_picker() {
        let battery = BatterySettings { on_demand_only: true, ..BatterySettings::default() };
        let mut h = spelled(on_battery_settings(battery, CompletionLength::Medium), "Я напишу тебе");
        h.battery(true);
        let asked = requested(&h);
        h.type_text(" превет");
        assert_eq!(h.s.silence(), Some(Silence::Battery));
        assert_eq!(fixes_shown(&h), 1);
        assert!(matches!(h.press(tab()), Decision::Swallow(Some(Command::ApplySwap { .. }))));
        h.type_text(" :jo");
        h.type_text("y");
        assert_eq!(emoji_list(&h).map(|l| l.items[0].text.clone()), Some("😂".to_string()));
        assert_eq!(requested(&h), asked, "still no suggestion by itself");
    }

    #[test]
    fn a_changing_picker_is_shown_again_without_hiding_first() {
        let mut h = H::new("Это было так смешно");
        h.reply(" и мило");
        h.type_text(" :jo");
        let shows = h.count(|e| matches!(e, Effect::ShowList(_)));
        assert_eq!(shows, 3, "colon opens, j and jo each filter");
        h.type_text("y");
        assert_eq!(h.count(|e| matches!(e, Effect::ShowList(_))), 4, "the list changed");
        h.now += 150;
        h.read();
        assert_eq!(h.count(|e| matches!(e, Effect::ShowList(_))), 4, "nothing sent when it looks the same");
        assert_eq!(h.count(|e| *e == Effect::HideList), 0, "no hide between two lists: the window does not blink");
        h.type_text(" ");
        assert_eq!(h.count(|e| *e == Effect::HideList), 1);
    }

    fn completed(h: &H) -> Vec<String> {
        h.log
            .iter()
            .filter_map(|e| match e {
                Effect::Completed { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn completed_text_is_reported_once_the_field_holds_it() {
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        h.press(tab());
        assert_eq!(completed(&h), Vec::<String>::new(), "not in the field yet");
        h.land();
        assert_eq!(completed(&h), vec![" reply,"]);
        // an insertion the field never took, then the same word again: counted once
        let mut h = H::new("Thanks for the quick");
        h.reply(" reply, I will check");
        h.press(tab());
        h.inserts.clear(); // the field did not take it
        h.now += STALE_MS;
        h.read();
        h.reply(" reply, I will check");
        h.press(tab());
        h.land();
        h.now += 150;
        h.read();
        assert_eq!(completed(&h), vec![" reply,"]);
        // a Word Alternative counts too
        let (mut h, t) = alts_shown(alts_on(ShowMode::Pause, None));
        h.alts_reply(t, &["fast"]);
        h.press(key(DIGIT_2, NO_MODS));
        h.land();
        assert_eq!(completed(&h), vec!["fast"]);
    }

    #[test]
    fn worker_alternatives_become_a_reply() {
        let msg = WorkerMsg::Alts { id: 4, words: vec![alt("fast")] };
        assert_eq!(Reply::from_worker(&msg), Some(Reply::Alts { ticket: 4, words: vec![alt("fast")] }));
    }

    #[test]
    fn every_silence_has_both_labels() {
        let all = [
            Silence::NoAccess,
            Silence::Password,
            Silence::Excluded,
            Silence::Unsupported,
            Silence::CodeEditorOff,
            Silence::CodeArea,
            Silence::GlobalOff,
            Silence::AppOff,
            Silence::Composing,
            Silence::Selection,
            Silence::EscPause,
            Silence::Terminal,
            Silence::SmallField,
            Silence::FewWords,
            Silence::MidText,
            Silence::NotTypedHere,
            Silence::Typo,
            Silence::Emoji,
            Silence::Battery,
        ];
        let ru: std::collections::HashSet<_> = all.iter().map(|s| s.label_ru()).collect();
        let en: std::collections::HashSet<_> = all.iter().map(|s| s.label_en()).collect();
        assert_eq!((ru.len(), en.len()), (all.len(), all.len()));
        assert_eq!(Silence::NoAccess.label_ru(), "нет доступа");
    }

    // --- a long document read through a sliding window ---

    /// A document of `n` characters of words that do not repeat in a cycle (a repeating text makes the slide of the
    /// window ambiguous).
    fn long_doc(n: usize) -> String {
        let words = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet", "kilo", "lima"];
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut doc = String::new();
        while doc.chars().count() < n {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            doc.push_str(words[(seed % words.len() as u64) as usize]);
            doc.push(if seed.is_multiple_of(9) { '\n' } else { ' ' });
        }
        doc.chars().take(n).collect::<String>().trim_end().to_string()
    }

    /// What the field reader gives: the last `window` characters before the caret.
    fn window(doc: &str, window: usize) -> String {
        let n = doc.chars().count();
        doc.chars().skip(n.saturating_sub(window)).collect()
    }

    #[test]
    fn in_a_long_document_the_start_of_the_request_stays_while_the_user_types() {
        for w in [4000, 16_000] {
            let mut doc = long_doc(20_000);
            let mut h = H::new(&window(&doc, w));
            // letters that never match a suggestion: every one asks the engine again
            for c in "the quick brown fox jumps over the lazy dog again".chars().cycle().take(2100) {
                h.now += 40;
                doc.push(c);
                h.f.before = window(&doc, w);
                h.read();
            }
            let reqs = h.requests();
            assert!(reqs.len() > 2000, "window {w}: {} requests", reqs.len());
            let starts = |f: &dyn Fn(&SuggestPrompt) -> String| reqs.windows(2).filter(|p| f(&p[0].1) != f(&p[1].1)).count();
            assert_eq!(starts(&|p| p.stable.clone()), 0, "window {w}: the stable part changed");
            let start_changes = starts(&|p| p.typed.chars().take(32).collect());
            // at most once per 1000 typed characters, plus once when the window first slides
            assert!(start_changes <= 3, "window {w}: the start of the typed text changed {start_changes} times in 2100 letters");
            assert!(reqs.iter().all(|(_, p)| p.typed.chars().count() <= prompt::MAX_BEFORE_CHARS), "window {w}");
            assert!(reqs.iter().all(|(_, p)| p.typed.chars().count() >= prompt::MAX_BEFORE_CHARS - prompt::BEFORE_STEP_CHARS), "window {w}");
            assert!(doc.ends_with(&reqs.last().unwrap().1.typed), "window {w}: the end is the caret");
        }
        // 50 letters: the start changes at most once (when the window first slides)
        let mut doc = long_doc(20_000);
        let mut h = H::new(&window(&doc, 16_000));
        for c in "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwx".chars() {
            h.now += 40;
            doc.push(c);
            h.f.before = window(&doc, 16_000);
            h.read();
        }
        let typed: std::collections::HashSet<String> = h.requests().iter().map(|(_, p)| p.typed.chars().take(32).collect()).collect();
        assert!(typed.len() <= 2, "{} different starts for 50 letters", typed.len());
    }

    #[test]
    fn in_a_long_document_typing_and_tab_keep_the_suggestion_and_count_the_words() {
        for w in [4000, 16_000] {
            let mut doc = long_doc(20_000);
            doc.push_str(" thanks for the quick");
            let mut h = H::new(&window(&doc, w));
            h.reply(" reply, see you soon");
            // typing the suggestion's own letters shortens it without a new request (A4 a)
            for c in " re".chars() {
                h.now += 40;
                assert_eq!(h.gate.decide(key(LETTER, NO_MODS), h.now), Decision::Pass);
                doc.push(c);
                h.f.before = window(&doc, w);
                h.read();
            }
            assert_eq!(h.shown(), Some("ply, see you soon"), "window {w}");
            assert_eq!(requested(&h), 1, "window {w}");
            // Tab takes a word, the field takes it, the rest stays and the word is counted
            h.press(tab());
            for t in std::mem::take(&mut h.inserts) {
                doc.push_str(&t);
            }
            h.now += 20;
            h.f.before = window(&doc, w);
            h.read();
            assert_eq!(completed(&h), vec!["ply,"], "window {w}");
            assert_eq!(h.shown(), Some(" see you soon"), "window {w}");
            assert_eq!(requested(&h), 1, "window {w}");
        }
    }

    #[test]
    fn a_long_final_suggestion_keeps_the_words_already_shown() {
        // Long, long words; the final answer of 215 characters hid the shown words
        let settings = Settings { length: CompletionLength::Long, ..Settings::default() };
        let mut h = H::with(settings, Field::text(NOTEPAD, 1, "Wir brauchen dafür das neue", ""));
        let t = h.ticket();
        // three different words of 30 letters in turn: one word three times in a row is a loop
        let words = [" Arbeitnehmerüberlassungsgesetz", " Grundstücksverkehrsgenehmigung", " Kraftfahrzeughaftpflichtgesetz"];
        let text = |n: usize| words.iter().cycle().take(n).copied().collect::<String>();
        let fx = h.s.on_reply(Reply::Word { ticket: t, text: text(3) }, h.now);
        h.apply(fx);
        assert_eq!(h.shown(), Some(text(3).as_str()));
        h.reply_to(t, &text(7));
        let shown = h.shown().expect("the suggestion stays").to_string();
        assert_eq!(shown, text(5), "the whole words that fit in 160 characters");
        assert!(shown.chars().count() <= prompt::MAX_COMPLETION_CHARS);
    }

    // --- a quick second Space ends the sentence with a period ---

    const SPACE: KeyEvent = KeyEvent { scan: crate::keys::SCAN_SPACE, down: true, mods: NO_MODS, numpad: None, own: false };
    const SPACE_CHORD: Chord = Chord::new(crate::keys::SCAN_SPACE, NO_MODS);

    impl H {
        /// `Space` pressed `after` ms after the previous key; a key that passes lands in the field and is read.
        fn space(&mut self, after: u64) -> Decision {
            self.now += after - 30; // press() adds 30
            let d = self.press(SPACE);
            if d == Decision::Pass {
                self.f.before.push(' ');
                self.now += 10;
                self.read();
            }
            d
        }
        fn periods(&self) -> usize {
            self.count(|e| matches!(e, Effect::Replace { delete: 1, after: 0, text } if text == ". "))
        }
        /// The field takes WritePilot's «. » in place of the space before the caret.
        fn land_period(&mut self) {
            assert_eq!(self.f.before.pop(), Some(' '));
            self.f.before.push_str(". ");
            self.now += 10;
            self.read();
        }
    }

    #[test]
    fn two_quick_spaces_after_a_word_type_a_period_and_a_space() {
        let mut h = H::new("Hello world");
        assert_eq!(h.space(100), Decision::Pass);
        assert_eq!(h.space(200), Decision::Swallow(Some(Command::DoubleSpace { key: SPACE_CHORD })));
        assert_eq!(h.log.iter().rev().find(|e| matches!(e, Effect::Replace { .. } | Effect::SendKey(_))), Some(&Effect::Replace { delete: 1, after: 0, text: ". ".into() }));
        h.land_period();
        assert_eq!(h.f.before, "Hello world. ");
        // a third Space is an ordinary one
        assert_eq!(h.space(100), Decision::Pass);
        assert_eq!(h.f.before, "Hello world.  ");
        assert_eq!(h.periods(), 1);
        // digits, one letter and Cyrillic end a word too
        for text in ["Total 42", "a", "Привет"] {
            let mut h = H::new(text);
            h.space(100);
            h.space(150);
            assert_eq!(h.periods(), 1, "{text}");
        }
    }

    #[test]
    fn two_spaces_after_a_mark_or_at_the_start_stay_spaces() {
        for text in ["Hello.", "Hello!", "Hello?", "Hello,", "Hello;", "Hello:", "Hello -", "", "line\n"] {
            let mut h = H::new(text);
            assert_eq!(h.space(100), Decision::Pass);
            // the logic gets the second Space and gives it back as an ordinary one
            assert_eq!(h.space(150), Decision::Swallow(Some(Command::DoubleSpace { key: SPACE_CHORD })), "{text:?}");
            assert_eq!(h.periods(), 0, "{text:?}");
            assert_eq!(h.log.iter().rev().find(|e| matches!(e, Effect::Replace { .. } | Effect::SendKey(_))), Some(&Effect::SendKey(SPACE_CHORD)), "{text:?}");
        }
    }

    #[test]
    fn a_slow_second_space_stays_a_space() {
        let mut h = H::new("Hello world");
        h.space(100);
        assert_eq!(h.space(crate::keys::DOUBLE_SPACE_MS + 50), Decision::Pass);
        assert_eq!(h.f.before, "Hello world  ");
        assert_eq!(h.periods(), 0);
    }

    #[test]
    fn no_period_in_passwords_unreadable_fields_terminals_with_the_setting_off_or_rewrite_open() {
        let mut password = Field::text(NOTEPAD, 1, "secret", "");
        password.password = true;
        let mut unreadable = Field::text(NOTEPAD, 1, "Hello", "");
        unreadable.readable = false;
        let mut read_only = Field::text(NOTEPAD, 1, "Hello", "");
        read_only.read_only = true;
        let terminal = Field::text("WindowsTerminal.exe", 1, "git commit", "");
        let off = Settings { double_space_period: false, ..Settings::default() };
        for (name, settings, f) in [
            ("password", Settings::default(), password),
            ("unreadable", Settings::default(), unreadable),
            ("read-only", Settings::default(), read_only),
            ("terminal", Settings::default(), terminal),
            ("setting off", off, Field::text(NOTEPAD, 1, "Hello", "")),
        ] {
            let mut h = H::with(settings, f);
            assert_eq!(h.space(100), Decision::Pass, "{name}");
            assert_eq!(h.space(150), Decision::Pass, "{name}");
            assert_eq!(h.periods(), 0, "{name}");
        }
        let mut h = H::with(Settings::default(), rewrite_field("chrome.exe", 1));
        assert_eq!(h.press(key(SCAN_D, CTRL)), Decision::Swallow(Some(Command::Rewrite)));
        assert!(!h.s.keys().double_space, "the Rewrite window is open");
        // a Space that reached the logic after Ctrl+D opened the window types a plain space
        let fx = h.s.on_command(Command::DoubleSpace { key: SPACE_CHORD }, h.now);
        assert_eq!(fx, vec![Effect::SendKey(SPACE_CHORD)]);
    }

    #[test]
    fn a_double_space_under_a_suggestion_changes_it_like_typing() {
        let mut h = H::new("Thanks for the reply");
        h.reply(" and the files");
        assert_eq!(h.shown(), Some(" and the files"));
        assert_eq!(h.space(100), Decision::Pass);
        assert_eq!(h.shown(), Some("and the files"), "the space was the suggestion's own");
        let asked = requested(&h);
        assert_eq!(h.space(150), Decision::Swallow(Some(Command::DoubleSpace { key: SPACE_CHORD })));
        assert_eq!(h.press(tab()), Decision::Pass, "Tab does not take the suggestion of the field before the period");
        // hidden as a typed letter hides it: the window may replace it in place
        assert!(h.log.contains(&Effect::Hide(HideReason::TextChanged)), "{:?}", h.log);
        h.land_period();
        assert_eq!(h.f.before, "Thanks for the reply. ");
        assert_ne!(h.shown(), Some("and the files"), "the suggestion no longer fits");
        assert!(requested(&h) > asked, "a new suggestion is asked for the new text");
    }

    #[test]
    fn period_due_needs_one_space_right_after_a_word() {
        for yes in ["word ", "a ", "42 ", "слово ", "said \"yes\" ", "(word) ", "«слово» ", "it's ", "end’ "] {
            assert!(period_due(yes), "{yes:?}");
        }
        for no in ["", " ", "word", "word  ", "word. ", "word! ", "word? ", "word, ", "word; ", "word: ", "- ", "\" ", "() ", "word\n "] {
            assert!(!period_due(no), "{no:?}");
        }
    }
}
