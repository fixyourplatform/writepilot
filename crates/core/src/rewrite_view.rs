//! What the Rewrite window shows, built from the events of the main-process
//! loop, and where the window stands at the selection.
//!
//! The window draws [`View`] and nothing else: the loop reports the start of a Rewrite, the variant token by token, its
//! end, the replacement or its refusal ([`Event`]); the user's choices in the window ([`View::choose`],
//! [`View::close`]) change the view at once, before the loop answers. Keys (`Enter`, `Tab`, `Esc`) are caught by the
//! keyboard hook of the loop, not by the window; the view only tells whether a replacement can be asked for
//! ([`View::can_accept`]).

use serde::{Deserialize, Serialize};

use crate::rewrite::{Action, MAX_QUICK_INSTRUCTION_CHARS};
use crate::suggest::Rect;

/// What the loop reports to the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `Ctrl+D` took `text`; `selection` is its rectangle in physical screen pixels.
    Started { session_id: u64, text: String, word_selected: bool, spelling_language: crate::spelling::Language, selection: Rect },
    /// The runtime acknowledged this operation before emitting its token stream.
    Restarted { session_id: u64, revision: u64 },
    /// The next piece of the variant, in the order the engine gave it.
    Token(String),
    /// The engine ended the variant.
    Finished,
    /// The engine could not give a variant (`message` is technical, shown small under the general sentence).
    Failed { message: String },
    /// The variant is in the field: the window closes.
    Replaced,
    /// The replacement was not made; the variant stays for copying.
    Refused { reason: Refusal },
}

/// Why a replacement was not made, as the window names it (the loop maps the refusals of `writepilot-replace`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The field, its text or the selection changed after `Ctrl+D`.
    FieldChanged,
    /// A multi-line replacement the field does not let confirm.
    Multiline,
    /// The field is gone or cannot be read any more.
    FieldUnavailable,
    /// The field gives none of the safe ways to replace.
    Unsupported,
    /// Typing into the field failed (the focus moved away).
    InputFailed,
    /// Only part of the variant went in; it is shown as it is, without a repeat or an undo.
    Partial,
    /// The replacement was not confirmed and the variant is left in the clipboard: a paste the application has not
    /// done yet puts in the variant, not the user's old clipboard.
    InClipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The window has just opened: it shows the text taken by `Ctrl+D` and nothing is asked of the model until the user
    /// chooses an action; `Enter` has nothing to replace with.
    Choosing,
    /// The variant is being written.
    Writing,
    /// The variant is complete: `Enter` replaces.
    Ready,
    /// The replacement was refused: the variant stays for copying, the reason is shown.
    Refused,
    /// No variant: the engine failed or gave nothing.
    Failed,
}

/// Everything the window draws. Sent to the page whole (`seq` changes with every new Rewrite).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    pub open: bool,
    /// Grows with every [`Event::Started`]: the page clears what it keeps itself (the typed instruction).
    pub seq: u64,
    /// Stable runtime capture identity, unlike the window-local `seq`.
    pub session_id: u64,
    /// Latest native operation, including one still queued for the runtime.
    pub revision: u64,
    pub acknowledged_revision: u64,
    pub phase: Phase,
    /// The variant so far.
    pub text: String,
    /// The action that writes the current variant; `None` for the first one (the settings' tone and length).
    pub action: Option<Action>,
    pub refusal: Option<Refusal>,
    /// [`Event::Failed`]'s message; `None` when the engine ended without text.
    pub failure: Option<String>,
    /// The text taken by `Ctrl+D`, shown until an action is chosen.
    pub source: String,
    /// Characters of the text taken by `Ctrl+D`.
    pub source_chars: usize,
    /// True only for an explicit source selection containing exactly one term.
    pub word_selected: bool,
    /// Editable heuristic from this captured source, never an arbitrary client-supplied word/app.
    pub spelling_language: crate::spelling::Language,
    #[serde(skip)]
    pub selection: Rect,
}

/// A key of the open Rewrite window that the keyboard hook caught for the window itself: the window
/// steps through its strip, takes `Esc` (back from the options of Style or Translate to the actions, else it closes),
/// or starts an action as a click on it would. Between the main process and the page: `{"key": "next"}`, `{"key": "run", "action": {...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "key", content = "action", rename_all = "snake_case")]
pub enum WindowKey {
    Next,
    Previous,
    /// `Esc`: the window alone knows what its strip shows, so it decides between going back and closing.
    Escape,
    Run(Action),
    /// `Enter` reached the loop, which replaces the text itself: the window only drops a step still waiting to act, so
    /// it cannot write over the variant a refusal keeps for copying.
    Accept,
}

/// What the window does after a change of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Nothing to draw (an event that does not belong to the shown Rewrite).
    None,
    /// Place the window at [`View::selection`] and show it without activation.
    Show,
    /// Draw the new view.
    Update,
    /// Hide the window.
    Hide,
}

pub struct SpellingSelection<'a> {
    pub word: &'a str,
    pub language: crate::spelling::Language,
    pub guessed: bool,
}

impl Default for View {
    fn default() -> View {
        View {
            open: false,
            seq: 0,
            session_id: 0,
            revision: 0,
            acknowledged_revision: 0,
            phase: Phase::Writing,
            text: String::new(),
            action: None,
            refusal: None,
            failure: None,
            source: String::new(),
            source_chars: 0,
            word_selected: false,
            spelling_language: crate::spelling::Language::default(),
            selection: Rect { x: 0, y: 0, w: 0, h: 0 },
        }
    }
}

impl View {
    /// A command from one rendered frame must not act on a newer capture/action.
    pub fn matches_operation(&self, session_id: u64, revision: u64) -> bool {
        self.open && self.session_id == session_id && self.revision == revision
    }

    /// A dictionary action belongs only to the original explicit selection, before any model action.
    pub fn spelling_term(&self, session_id: u64, revision: u64) -> Option<&str> {
        if !self.open || self.phase != Phase::Choosing || !self.word_selected
            || self.session_id != session_id || self.revision != revision { return None; }
        crate::spelling::selected_term(&self.source)
    }

    pub fn spelling_selection(&self, session_id: u64, revision: u64, language: Option<crate::spelling::Language>) -> Option<SpellingSelection<'_>> {
        let word = self.spelling_term(session_id, revision)?;
        Some(SpellingSelection { word, guessed: language.is_none(), language: language.unwrap_or_else(|| self.spelling_language.clone()) })
    }

    pub fn apply(&mut self, event: Event) -> Change {
        match event {
            Event::Started { session_id, text, word_selected, spelling_language, selection } => {
                *self = View {
                    open: true,
                    seq: self.seq + 1,
                    session_id,
                    phase: Phase::Choosing,
                    source_chars: text.chars().count(),
                    source: text,
                    word_selected,
                    spelling_language,
                    selection,
                    ..View::default()
                };
                Change::Show
            }
            Event::Restarted { session_id, revision } => {
                if !self.open || self.session_id != session_id || revision < self.acknowledged_revision {
                    return Change::None;
                }
                self.acknowledged_revision = revision;
                if revision < self.revision { return Change::None; }
                self.revision = revision;
                if let Some(action) = self.action.clone() {
                    self.choose(action);
                }
                Change::Update
            }
            Event::Token(_) | Event::Finished | Event::Failed { .. } | Event::Refused { .. } | Event::Replaced
                if self.revision > self.acknowledged_revision => Change::None,
            // Pieces after the end, the refusal or the closing belong to a variant no longer shown.
            Event::Token(piece) if self.open && self.phase == Phase::Writing => {
                self.text.push_str(&piece);
                Change::Update
            }
            Event::Token(_) => Change::None,
            Event::Finished if self.open && self.phase == Phase::Writing => {
                if self.text.trim().is_empty() {
                    self.phase = Phase::Failed;
                    self.failure = None;
                } else {
                    self.phase = Phase::Ready;
                }
                Change::Update
            }
            Event::Finished => Change::None,
            // While choosing: the text cannot be rewritten at all (too long), told at once.
            Event::Failed { message } if self.open && matches!(self.phase, Phase::Writing | Phase::Choosing) => {
                self.phase = Phase::Failed;
                self.failure = Some(message);
                Change::Update
            }
            Event::Failed { .. } => Change::None,
            Event::Replaced if self.open => {
                self.open = false;
                Change::Hide
            }
            Event::Replaced => Change::None,
            // A refusal can come before the end (the user asked for the replacement while it was written): what was
            // written stays for copying.
            Event::Refused { reason } if self.open => {
                self.phase = Phase::Refused;
                self.refusal = Some(reason);
                Change::Update
            }
            Event::Refused { .. } => Change::None,
        }
    }

    /// The user chose a quick action or sent the own instruction: the new variant starts from nothing. `false` (and
    /// no change) when the window is closed or the instruction is empty or too long.
    pub fn choose(&mut self, action: Action) -> bool {
        if !self.open {
            return false;
        }
        if let Action::Custom(own) = &action {
            let own = own.trim();
            if own.is_empty() || own.chars().count() > MAX_QUICK_INSTRUCTION_CHARS {
                return false;
            }
        }
        self.phase = Phase::Writing;
        self.text.clear();
        self.refusal = None;
        self.failure = None;
        self.action = Some(match action {
            Action::Custom(own) => Action::Custom(own.trim().to_string()),
            other => other,
        });
        true
    }

    /// `Enter`, `Tab` or a click on «Replace» may ask for the replacement: a complete, non-empty variant.
    pub fn can_accept(&self) -> bool {
        self.open && self.phase == Phase::Ready && !self.text.trim().is_empty()
    }

    /// `Esc` or the window's close: the source text stays untouched.
    pub fn close(&mut self) -> Change {
        if !self.open {
            return Change::None;
        }
        self.open = false;
        Change::Hide
    }
}

/// Space between the selection and the window, in logical points.
pub const GAP: i32 = 6;

/// The top-left corner of a window of `size` (physical pixels) at `selection` on a monitor whose work area (without
/// the taskbar) is `work`; `gap` is in physical pixels.
///
/// The side is chosen for `reach`, the most height the window can grow to, not for its height now:
/// under the selection when `reach` fits there, else above it when it fits there, else the side with more room. So the
/// side stays while the variant is written, and the window grows from the edge next to the selection: its top stays
/// under the selection, its bottom over it. Kept inside the work area in any case (at its top-left corner when the
/// window is larger than it), horizontally from the selection's left edge.
pub fn place(selection: Rect, size: (i32, i32), reach: i32, work: Rect, gap: i32) -> (i32, i32) {
    let (w, h) = size;
    let reach = reach.max(h);
    let below = selection.y + selection.h + gap;
    let bottom = work.y + work.h;
    let under = if below + reach <= bottom {
        true
    } else if selection.y - gap - reach >= work.y {
        false
    } else {
        // Room on neither side: the side with more of it.
        bottom - below >= selection.y - gap - work.y
    };
    let y = if under { below } else { selection.y - gap - h };
    let x = selection.x.min(work.x + work.w - w).max(work.x);
    (x, y.min(bottom - h).max(work.y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rewrite::Tone;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn started(text: &str) -> Event {
        Event::Started { session_id: 1, text: text.into(), word_selected: true, spelling_language: Default::default(), selection: rect(100, 200, 300, 20) }
    }

    #[test]
    fn rendered_commands_cannot_cross_a_capture_or_action_revision() {
        let mut view = View::default();
        view.apply(started("first selection"));
        let first = (view.session_id, view.revision);
        view.apply(Event::Started { session_id: 2, text: "second selection".into(), word_selected: false, spelling_language: Default::default(), selection: rect(1, 2, 3, 4) });
        assert!(!view.matches_operation(first.0, first.1));
        assert!(view.matches_operation(2, 0));
        view.choose(Action::Fix);
        view.revision = 9;
        assert!(!view.matches_operation(2, 0));
        assert!(view.matches_operation(2, 9));
        view.close();
        assert!(!view.matches_operation(2, 9));
    }

    #[test]
    fn spelling_action_requires_the_same_original_one_word_selection() {
        let mut view = View::default();
        view.apply(started("Пайтон"));
        assert_eq!(view.spelling_term(1, 0), Some("Пайтон"));
        view.spelling_language = crate::spelling::Language::from_tag("ru").unwrap();
        let guessed = view.spelling_selection(1, 0, None).unwrap();
        assert_eq!(guessed.language.tag(), "ru");
        assert!(guessed.guessed);
        let manual = view.spelling_selection(1, 0, crate::spelling::Language::from_tag("en")).unwrap();
        assert_eq!((manual.word, manual.language.tag(), manual.guessed), ("Пайтон", "en", false));
        assert!(view.spelling_selection(2, 0, crate::spelling::Language::from_tag("any")).is_none());
        assert_eq!(view.spelling_term(2, 0), None);
        assert_eq!(view.spelling_term(1, 1), None);
        view.word_selected = false;
        assert_eq!(view.spelling_term(1, 0), None, "a captured sentence at the caret is not an explicit selection");
        view.word_selected = true;
        view.choose(Action::Fix);
        assert_eq!(view.spelling_term(1, 0), None, "an already chosen action cannot change the original dictionary selection");
        view.close();
        assert_eq!(view.spelling_term(1, 0), None);
        view.apply(started("two words"));
        assert_eq!(view.spelling_term(1, 0), None);
    }

    #[test]
    fn queued_operation_ignores_old_stream_until_its_runtime_acknowledgement() {
        let mut view = View::default();
        view.apply(started("source"));
        view.choose(Action::Custom("Edit it".into()));
        view.revision = 1;
        for old in [Event::Token("old variant".into()), Event::Finished, Event::Failed { message: "old failure".into() }, Event::Refused { reason: Refusal::FieldChanged }, Event::Replaced] {
            assert_eq!(view.apply(old), Change::None);
        }
        assert!(view.open && view.text.is_empty());
        assert_eq!(view.apply(Event::Restarted { session_id: 99, revision: 1 }), Change::None);
        assert_eq!(view.apply(Event::Restarted { session_id: 1, revision: 1 }), Change::Update);
        view.apply(Event::Token("first".into()));
        assert_eq!(view.text, "first");
        view.choose(Action::Fix);
        view.revision = 2;
        assert_eq!(view.apply(Event::Restarted { session_id: 1, revision: 1 }), Change::None);
        assert_eq!(view.apply(Event::Token("stale".into())), Change::None);
        assert_eq!(view.action, Some(Action::Fix));
        view.apply(Event::Restarted { session_id: 1, revision: 2 });
        view.apply(Event::Token("second".into()));
        view.apply(Event::Finished);
        assert_eq!(view.text, "second");
        assert!(view.can_accept());
    }

    /// `Ctrl+D`, then «Improve» chosen in the window.
    fn open(v: &mut View, text: &str) {
        assert_eq!(v.apply(started(text)), Change::Show);
        assert!(v.choose(Action::Improve));
    }

    fn tokens(v: &mut View, pieces: &[&str]) {
        for p in pieces {
            v.apply(Event::Token((*p).into()));
        }
    }

    #[test]
    fn tokens_are_written_in_order_and_the_end_makes_it_ready() {
        let mut v = View::default();
        assert_eq!(v.apply(started("Привет, как дела?")), Change::Show);
        assert!(v.open);
        assert_eq!((v.phase, v.source.as_str(), v.source_chars, v.seq), (Phase::Choosing, "Привет, как дела?", 17, 1));
        assert!(!v.can_accept(), "nothing to replace with before an action is chosen");
        assert_eq!(v.apply(Event::Token("сам".into())), Change::None, "nothing is written before a choice");
        assert!(v.choose(Action::Improve));
        assert_eq!(v.phase, Phase::Writing);
        assert!(!v.can_accept(), "nothing to replace with while it is written");
        assert_eq!(v.apply(Event::Token("Здравствуйте".into())), Change::Update);
        tokens(&mut v, &[",", " как", " ваши", " дела", "?"]);
        assert_eq!(v.text, "Здравствуйте, как ваши дела?");
        assert_eq!(v.apply(Event::Finished), Change::Update);
        assert_eq!(v.phase, Phase::Ready);
        assert!(v.can_accept());
        assert_eq!(v.apply(Event::Replaced), Change::Hide);
        assert!(!v.open);
        assert!(!v.can_accept());
    }

    #[test]
    fn refusal_after_part_of_the_text_keeps_it_for_copying() {
        let mut v = View::default();
        open(&mut v, "x");
        tokens(&mut v, &["Первая", " половина"]);
        assert_eq!(v.apply(Event::Refused { reason: Refusal::FieldChanged }), Change::Update);
        assert_eq!((v.phase, v.refusal), (Phase::Refused, Some(Refusal::FieldChanged)));
        assert_eq!(v.text, "Первая половина");
        assert!(v.open, "the window stays for copying");
        // the rest of the stream belongs to a variant no longer written
        assert_eq!(v.apply(Event::Token(" вторая".into())), Change::None);
        assert_eq!(v.apply(Event::Finished), Change::None);
        assert_eq!(v.text, "Первая половина");
        assert!(!v.can_accept(), "no second replacement of a refused variant by Enter");
        // a refusal after a complete variant
        let mut v = View::default();
        open(&mut v, "x");
        tokens(&mut v, &["Готово"]);
        v.apply(Event::Finished);
        v.apply(Event::Refused { reason: Refusal::Multiline });
        assert_eq!((v.phase, v.text.as_str(), v.refusal), (Phase::Refused, "Готово", Some(Refusal::Multiline)));
    }

    #[test]
    fn a_new_start_clears_the_previous_rewrite() {
        let mut v = View::default();
        open(&mut v, "первый");
        tokens(&mut v, &["старый вариант"]);
        v.apply(Event::Refused { reason: Refusal::Partial });
        v.choose(Action::Tone(Tone::Kind));
        let next = Event::Started { session_id: 2, text: "второй текст".into(), word_selected: false, spelling_language: Default::default(), selection: rect(-1500, 40, 80, 18) };
        assert_eq!(v.apply(next), Change::Show);
        assert_eq!(v.seq, 2);
        assert_eq!((v.phase, v.text.as_str(), v.refusal, v.action.clone(), v.failure.clone()), (Phase::Choosing, "", None, None, None));
        assert_eq!((v.source_chars, v.selection), (12, rect(-1500, 40, 80, 18)));
        // a start while the window is open (Ctrl+D again) shows it again at the new place
        assert_eq!(v.apply(started("третий")), Change::Show);
        assert_eq!(v.seq, 3);
    }

    #[test]
    fn events_without_an_open_window_change_nothing() {
        let mut v = View::default();
        for e in [Event::Token("a".into()), Event::Finished, Event::Replaced, Event::Refused { reason: Refusal::Unsupported }, Event::Failed { message: "m".into() }] {
            assert_eq!(v.apply(e), Change::None);
        }
        assert_eq!(v, View::default());
        open(&mut v, "t");
        tokens(&mut v, &["вариант"]);
        assert_eq!(v.close(), Change::Hide);
        assert_eq!(v.close(), Change::None, "Esc twice hides once");
        assert_eq!(v.apply(Event::Token(" ещё".into())), Change::None);
        assert_eq!(v.apply(Event::Refused { reason: Refusal::FieldChanged }), Change::None);
        assert!(!v.choose(Action::Shorter), "no action in a closed window");
    }

    #[test]
    fn an_action_starts_the_variant_again() {
        let mut v = View::default();
        open(&mut v, "t");
        tokens(&mut v, &["длинный вариант"]);
        v.apply(Event::Finished);
        assert!(v.choose(Action::Shorter));
        assert_eq!((v.phase, v.text.as_str(), v.action.clone()), (Phase::Writing, "", Some(Action::Shorter)));
        tokens(&mut v, &["короткий"]);
        v.apply(Event::Finished);
        assert_eq!(v.text, "короткий");
        // after a refusal an action clears the reason
        v.apply(Event::Refused { reason: Refusal::InputFailed });
        assert!(v.choose(Action::Improve));
        assert_eq!((v.phase, v.refusal), (Phase::Writing, None));
        // the own instruction is trimmed; empty or too long is not sent
        assert!(v.choose(Action::Custom("  вежливее ".into())));
        assert_eq!(v.action, Some(Action::Custom("вежливее".into())));
        assert!(!v.choose(Action::Custom("   ".into())));
        assert!(!v.choose(Action::Custom("я".repeat(MAX_QUICK_INSTRUCTION_CHARS + 1))));
        assert!(v.choose(Action::Custom("я".repeat(MAX_QUICK_INSTRUCTION_CHARS))), "the bound is in characters");
    }

    #[test]
    fn a_text_that_cannot_be_rewritten_fails_before_a_choice() {
        let mut v = View::default();
        v.apply(started("t"));
        assert_eq!(v.apply(Event::Failed { message: "the text is too long to rewrite at once".into() }), Change::Update);
        assert_eq!(v.phase, Phase::Failed);
        assert_eq!(v.apply(Event::Finished), Change::None);
        assert!(!v.can_accept());
    }

    #[test]
    fn an_empty_variant_or_an_engine_error_is_a_failure() {
        let mut v = View::default();
        open(&mut v, "t");
        tokens(&mut v, &[" ", "\n"]);
        v.apply(Event::Finished);
        assert_eq!((v.phase, v.failure.clone()), (Phase::Failed, None));
        assert!(!v.can_accept());
        open(&mut v, "t");
        v.apply(Event::Failed { message: "engine restarted".into() });
        assert_eq!((v.phase, v.failure.as_deref()), (Phase::Failed, Some("engine restarted")));
    }

    #[test]
    fn the_view_and_the_actions_as_the_page_sees_them() {
        let mut v = View::default();
        open(&mut v, "ab");
        v.choose(Action::Tone(Tone::Professional));
        tokens(&mut v, &["c"]);
        v.apply(Event::Refused { reason: Refusal::FieldChanged });
        let json = serde_json::to_value(&v).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "open": true, "seq": 1, "session_id": 1, "revision": 0,
                "acknowledged_revision": 0, "phase": "refused", "text": "c", "source": "ab",
                "action": {"kind": "tone", "value": "professional"},
                "refusal": "field_changed", "failure": null, "source_chars": 2, "word_selected": true,
                "spelling_language": "und"
            })
        );
        let a: Action = serde_json::from_str(r#"{"kind":"custom","value":"короче и теплее"}"#).unwrap();
        assert_eq!(a, Action::Custom("короче и теплее".into()));
        let a: Action = serde_json::from_str(r#"{"kind":"longer"}"#).unwrap();
        assert_eq!(a, Action::Longer);
        assert!(serde_json::from_str::<Action>(r#"{"kind":"tone","value":"angry"}"#).is_err());
    }

    const WORK: Rect = Rect { x: 0, y: 0, w: 1920, h: 1040 };

    #[test]
    fn the_window_stands_under_the_selection_from_its_left_edge() {
        assert_eq!(place(rect(300, 400, 200, 20), (440, 220), 220, WORK, 6), (300, 426));
    }

    #[test]
    fn at_the_bottom_edge_the_window_goes_above_the_selection() {
        // 1000 + 20 + 6 + 220 > 1040: above, its bottom 6 px over the selection
        assert_eq!(place(rect(300, 1000, 200, 20), (440, 220), 220, WORK, 6), (300, 1000 - 6 - 220));
    }

    #[test]
    fn at_the_right_edge_the_window_moves_left_inside_the_work_area() {
        assert_eq!(place(rect(1800, 400, 100, 20), (440, 220), 220, WORK, 6), (1920 - 440, 426));
        // left of the work area (a selection partly off screen)
        assert_eq!(place(rect(-50, 400, 100, 20), (440, 220), 220, WORK, 6), (0, 426));
    }

    #[test]
    fn on_a_monitor_left_of_the_main_one_with_a_larger_scale() {
        // the second monitor at negative coordinates, scale 150 %: the window is 660×330 physical pixels
        let work = rect(-2560, 0, 2560, 1380);
        assert_eq!(place(rect(-500, 1300, 300, 30), (660, 330), 330, work, 9), (-660, 1300 - 9 - 330));
        assert_eq!(place(rect(-2400, 100, 300, 30), (660, 330), 330, work, 9), (-2400, 139));
    }

    #[test]
    fn a_window_taller_than_both_sides_stays_inside_on_the_larger_side() {
        let work = rect(0, 0, 1280, 700);
        // selection in the middle: 300 above, 370 below; window 500 tall
        assert_eq!(place(rect(10, 300, 100, 20), (440, 500), 500, work, 6), (10, 200));
        // selection near the bottom: more room above
        assert_eq!(place(rect(10, 600, 100, 20), (440, 650), 650, work, 6), (10, 0));
        // a window larger than the whole work area: its top-left corner
        assert_eq!(place(rect(900, 300, 100, 20), (1600, 900), 900, work, 6), (0, 0));
    }

    #[test]
    fn the_side_is_chosen_for_the_reach_and_stays_while_the_window_grows() {
        // A field near the bottom of the screen (a chat): 1040 - 846 = 194 px under the selection. The window starts
        // 120 tall (it would fit under) and grows to 440: it stands above from the start, its bottom edge 6 px over the
        // selection, and only its top moves up as it grows; the same place for the same height every time.
        let sel = rect(300, 820, 200, 20);
        let at = |h: i32| place(sel, (440, h), 440, WORK, 6);
        for h in [120, 184, 230, 300, 440] {
            let (x, y) = at(h);
            assert_eq!((x, y + h), (300, 820 - 6), "height {h}: the bottom edge stays over the selection");
        }
        // without the reach (old rule) the small window went under the selection and then jumped above
        assert_eq!(place(sel, (440, 120), 120, WORK, 6), (300, 846));
    }

    #[test]
    fn under_the_selection_the_top_edge_stays_while_the_window_grows() {
        let sel = rect(300, 400, 200, 20);
        for h in [120, 200, 440] {
            assert_eq!(place(sel, (440, h), 440, WORK, 6), (300, 426), "height {h}");
        }
        // the reach never makes the window smaller than its height
        assert_eq!(place(sel, (440, 300), 0, WORK, 6), (300, 426));
    }

    #[test]
    fn with_room_for_the_reach_on_neither_side_the_larger_side_keeps_its_edge() {
        let work = rect(0, 0, 1280, 700);
        // 290 above, 380 below, reach 440: under the selection, top edge kept until the work area's bottom stops it
        let sel = rect(10, 300, 100, 20);
        assert_eq!(place(sel, (440, 150), 440, work, 6), (10, 326));
        assert_eq!(place(sel, (440, 374), 440, work, 6), (10, 326));
        assert_eq!(place(sel, (440, 440), 440, work, 6), (10, 700 - 440));
        // 380 above, 290 below: above, bottom edge kept
        let sel = rect(10, 386, 100, 20);
        assert_eq!(place(sel, (440, 150), 440, work, 6), (10, 386 - 6 - 150));
        assert_eq!(place(sel, (440, 440), 440, work, 6), (10, 0));
    }
}
