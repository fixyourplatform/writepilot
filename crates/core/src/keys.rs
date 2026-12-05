//! Which keys the keyboard hook swallows.
//!
//! The hook answers every key at once and decides «swallow or pass» only from a prepared [`KeySnapshot`], without
//! asking the field, the model or the interface. The suggestion logic ([`crate::suggest`]) publishes a new
//! snapshot after every change; [`KeyGate`] holds the latest one on the hook's side and turns swallowed keys into
//! [`Command`]s for the logic.
//!
//! - Keys are physical: a [`Chord`] is a scan code plus modifiers, so the key above `Tab` is the same key in the Latin
//!   (`` ` ``) and the Russian (`ё`) layout.
//! - `Tab`, the key above `Tab` and `Esc` are swallowed only while a current suggestion is visible: the snapshot says
//!   so, is younger than [`STALE_MS`], and no key has gone to the application since it was published (that key may
//!   have changed the text). Otherwise `Tab` goes to the application as usual.
//! - The snapshot carries the word boundaries of the suggestion, so a fast second `Tab` takes the second word before
//!   the logic had time to publish again; once the words run out, `Tab` goes to the application.
//! - A typo fix or the emoji picker ([`SwapOffer`]) takes `Tab`, the key above `Tab` and `Esc` under the same
//!   freshness rules; the logic never offers it together with a suggestion, and the gate checks it first.
//! - While a Labs list is visible and current ([`Pick`]), the top-row digits `1` up to the number of
//!   items without modifiers choose an item, and so do the numpad digits the hook reports with Num Lock on
//!   ([`KeyEvent::numpad`]; with Num Lock off the same keys are arrows and pass). `Esc`
//!   closes the list when no suggestion is visible. The suggestion strip is chosen by digit `k` for
//!   its `k`-th shown place (1, 2, 3… without gaps), and `Esc` closes it before anything else takes the key. The keys that show the lists are swallowed only when the snapshot
//!   carries them.
//! - While the Rewrite window is open over the field `Ctrl+D` was pressed in, `Enter`, `Tab`, `Shift+Tab`, `Esc` and
//!   the digits `1`, `2`, `3` (top row, or the numpad with Num Lock on) are the window's
//!   under the same freshness rules as a suggestion: the logic sets the mark only for that field, and a snapshot that
//!   ran out or was followed by a key that went to the application no longer takes them. In the window
//!   `Ctrl+D` was pressed in, `Enter` and `Esc` stay the window's whatever the snapshot; `Tab`,
//!   `Shift+Tab` and the digits only until a key went to that field since the window opened. `Enter`
//!   replaces, `Esc` goes to the window (back from its options or close), `Tab` and `Shift+Tab` step through the
//!   window's actions, the digits start Translate, Improve and Fix.
//! - A key whose press was swallowed has its repeats and its release swallowed too.
//! - Input sent by WritePilot itself (marked by the system layer) always passes and changes nothing.

use serde::{Deserialize, Serialize};

/// Physical key: the keyboard scan code; extended keys have `0xE000` added.
pub type Scan = u16;

pub const SCAN_ESC: Scan = 0x01;
pub const SCAN_TAB: Scan = 0x0F;
pub const SCAN_D: Scan = 0x20;
pub const SCAN_ENTER: Scan = 0x1C;
/// `Enter` of the numeric keypad.
pub const SCAN_NUMPAD_ENTER: Scan = 0xE01C;
/// The key above `Tab`: `` ` `` in the US layout, `ё` in the Russian one.
pub const SCAN_ABOVE_TAB: Scan = 0x29;
pub const SCAN_SPACE: Scan = 0x39;
const MODIFIERS: [Scan; 9] = [0x1D, 0xE01D, 0x2A, 0x36, 0x38, 0xE038, 0xE05B, 0xE05C, 0x3A];

/// A snapshot older than this no longer lets `Tab` be swallowed (the previous code: 350 ms after the last check of the
/// field). While a suggestion is visible the system layer re-reads the field every [`RECHECK_MS`].
pub const STALE_MS: u64 = 350;
/// How often the field is re-read while a suggestion is visible (the previous code polled every 150 ms).
pub const RECHECK_MS: u64 = 150;
/// A swallowed key pressed again after this long without its release is a new press: its release was lost (the focus
/// went to an elevated window or the secure desktop in between, or the hook was skipped). Windows repeats a held key
/// at least every 1000 ms (the longest «Repeat delay»), so a repeat never waits this long.
pub const HELD_LOST_MS: u64 = 1100;
/// The second `Space` within this long after the first one ends the sentence with a period.
pub const DOUBLE_SPACE_MS: u64 = 1100;
/// `Tab` right after typing waits for the suggestion being prepared: only while the
/// last key that edited the field reached it no longer ago than this. A reading after the key normally comes within
/// 20–100 ms; past this long the snapshot itself must say that a suggestion is still being asked for.
pub const AWAIT_AFTER_EDIT_MS: u64 = 1000;

pub fn is_modifier(scan: Scan) -> bool {
    MODIFIERS.contains(&scan)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

pub const NO_MODS: Mods = Mods { ctrl: false, alt: false, shift: false, win: false };
pub const CTRL: Mods = Mods { ctrl: true, alt: false, shift: false, win: false };
pub const CTRL_ALT: Mods = Mods { ctrl: true, alt: true, shift: false, win: false };

/// A key with exactly these modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chord {
    pub scan: Scan,
    pub mods: Mods,
}

impl Chord {
    pub const fn new(scan: Scan, mods: Mods) -> Chord {
        Chord { scan, mods }
    }
}

/// Assignable keys; `None` = unassigned. A key missing from the settings file takes its default; `null`
/// is unassigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bindings {
    pub accept_word: Option<Chord>,
    pub accept_all: Option<Chord>,
    pub dismiss: Option<Chord>,
    pub force: Option<Chord>,
    /// Turn suggestions off (or back on) in the current app for a few minutes.
    pub toggle_app: Option<Chord>,
    /// Turn suggestions off everywhere: unassigned by default.
    pub toggle_global: Option<Chord>,
    /// Ordinary `Tab` past a visible suggestion: unassigned by default.
    pub plain_tab: Option<Chord>,
    pub rewrite: Option<Chord>,
}

impl Default for Bindings {
    fn default() -> Bindings {
        Bindings {
            accept_word: Some(Chord::new(SCAN_TAB, NO_MODS)),
            accept_all: Some(Chord::new(SCAN_ABOVE_TAB, NO_MODS)),
            dismiss: Some(Chord::new(SCAN_ESC, NO_MODS)),
            force: Some(Chord::new(SCAN_ABOVE_TAB, CTRL)),
            toggle_app: Some(Chord::new(SCAN_ABOVE_TAB, CTRL_ALT)),
            toggle_global: None,
            plain_tab: None,
            rewrite: Some(Chord::new(SCAN_D, CTRL)),
        }
    }
}

/// Why a chord cannot be the Rewrite key. Rewrite takes its key whenever the focused field has
/// something to rewrite, that is almost always while one types, so the key must not be one that types, edits or
/// belongs to the system; the settings window refuses such a key, and so does the settings patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteKeyProblem {
    /// `Win` chords always go to Windows: the hook passes them (Start menu, system shortcuts).
    Win,
    /// Without `Ctrl` or `Alt` the key types or edits text, or is `Enter`, `Tab`, `Esc` of the open Rewrite window;
    /// function keys `F1`–`F12` are the exception.
    NoModifier,
    /// Windows keeps it: `Alt+Tab`, `Alt+Esc`, `Alt+F4`, `Ctrl+Alt+Del`.
    System,
    /// A standard editing chord: `Ctrl` + `A`, `C`, `X`, `V`, `Z`, `Y`.
    Editing,
}

impl RewriteKeyProblem {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Win => "win",
            Self::NoModifier => "no_modifier",
            Self::System => "system",
            Self::Editing => "editing",
        }
    }
}

/// `None` when `c` can be the Rewrite key. The settings window (`app/ui/src/keys.ts`, `rewriteKeyProblem`) applies the
/// same rules while recording.
pub fn rewrite_key_problem(c: Chord) -> Option<RewriteKeyProblem> {
    const DELETE: Scan = 0xE053;
    const F4: Scan = 0x3E;
    let function = matches!(c.scan, 0x3B..=0x44 | 0x57 | 0x58);
    let m = c.mods;
    if m.win {
        Some(RewriteKeyProblem::Win)
    } else if (m.alt && !m.ctrl && matches!(c.scan, SCAN_TAB | SCAN_ESC | F4)) || (m.ctrl && m.alt && c.scan == DELETE) {
        Some(RewriteKeyProblem::System)
    } else if !m.ctrl && !m.alt && !function {
        Some(RewriteKeyProblem::NoModifier)
    } else if m.ctrl && !m.alt && !m.shift && matches!(c.scan, 0x1E | 0x2E | 0x2D | 0x2F | 0x2C | 0x15) {
        Some(RewriteKeyProblem::Editing)
    } else {
        None
    }
}

/// The visible suggestion as the hook sees it: byte offsets into the full text of suggestion `lineage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offered {
    /// Number of the model reply the suggestion came from.
    pub lineage: u64,
    /// Offset where the visible part starts (everything before it is typed or already being inserted).
    pub start: usize,
    /// End offsets of the words `Tab` takes one by one, each with whether a space is added after it (the option
    /// «Include trailing space after single-word completions» at the end of the suggestion). Empty when `Tab` is off
    /// in this app or everywhere; the key above `Tab` still works.
    pub words: Vec<(usize, bool)>,
    /// Offset where the visible part ends: what the key above `Tab` takes.
    pub end: usize,
    /// `Esc` dismisses the suggestion (false in the mode «leave Esc alone»).
    pub esc: bool,
}

impl Offered {
    /// Keep only what is shown up to `end`: the words ending there or before, and the shown part of the word that
    /// runs past it (with «trailing space» on, a word ends after the space that follows it, which a frame ending at
    /// the word has not drawn yet); never a space added after them. With `Tab` off (no words) it stays off.
    pub fn shown_up_to(&mut self, end: usize) {
        if end < self.end {
            let tab = !self.words.is_empty();
            self.words.retain(|&(to, _)| to <= end);
            self.words.iter_mut().for_each(|word| word.1 = false);
            let last = self.words.last().map_or(self.start, |&(to, _)| to);
            if tab && end > last && end > self.start {
                self.words.push((end, false));
            }
            self.end = end;
        }
    }
}

/// A replacement of text before the caret on offer: a typo fix or the top emoji of the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapOffer {
    /// Number of the offer; a command for an older one sends its key to the application.
    pub lineage: u64,
    /// `Tab` applies it (false where `Tab` is off; the key above `Tab` still does).
    pub tab: bool,
    /// `Esc` dismisses it (false in the mode «leave Esc alone»).
    pub esc: bool,
}

/// A Labs list on screen: its number and how many items the digits choose from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    pub lineage: u64,
    pub count: u8,
    /// `Esc` closes the list (false in the mode «leave Esc alone»).
    pub esc: bool,
    /// Digits `1..=count` choose an item (false with the setting «choose with a digit» off: the list is still closed
    /// by `Esc`).
    pub digits: bool,
    /// The suggestion strip: bit `p` set for each filled place `p` (0–4); the shown places are
    /// numbered 1, 2, 3… in place order, and digit `k` chooses the `k`-th of them (`0` and the digits past the last
    /// place type themselves); `count` is not used then. `Esc` closes the strip before a fix or a suggestion take it.
    /// 0 for a numbered list.
    pub places: u8,
}

impl Pick {
    /// The item digit `n` (`1..=10`, 10 for `0`) chooses, if any: in the strip, the `n`-th shown place counted from 0
    /// (its row), whatever place it is.
    pub fn index(&self, n: u8) -> Option<usize> {
        if self.places != 0 {
            (1..=self.places.count_ones() as u8).contains(&n).then(|| usize::from(n - 1))
        } else {
            (1..=self.count).contains(&n).then(|| usize::from(n - 1))
        }
    }
}

/// The number `1..=10` of a top-row digit key (`0` is 10); numpad digits have other scan codes.
pub fn digit(scan: Scan) -> Option<u8> {
    match scan {
        0x02..=0x0A => Some((scan - 1) as u8),
        0x0B => Some(10),
        _ => None,
    }
}

/// The top-row key of number `n` (`1..=9`, `10` for `0`).
pub fn digit_key(n: usize) -> Chord {
    let scan = if n >= 10 { 0x0B } else { n as Scan + 1 };
    Chord::new(scan, NO_MODS)
}

/// Everything the hook needs to decide. Published by [`crate::suggest::Suggester::keys`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeySnapshot {
    pub bindings: Bindings,
    /// A current visible suggestion; `None` while composing, while the field is unknown, or with nothing shown.
    pub offered: Option<Offered>,
    /// A current typo fix or emoji picker; never together with `offered`.
    pub swap: Option<SwapOffer>,
    /// Clock reading (ms) after which the snapshot no longer lets suggestion keys be swallowed.
    pub valid_until: u64,
    pub force: bool,
    pub toggle_app: bool,
    pub toggle_global: bool,
    /// Everything Rewrite needs is confirmed for the focused field.
    pub rewrite: bool,
    /// The focused field allows Rewrite (as `rewrite`, except that there may be nothing to rewrite yet): a key typed
    /// or a selection made in this field after the snapshot gives `Ctrl+D` something to work on before the logic has
    /// read the field again (`Ctrl+A`, then `Ctrl+D` at once).
    pub rewrite_field: bool,
    /// The Rewrite window is open and the focus is still in the field `Ctrl+D` was pressed in: `Enter`
    /// accepts the variant, `Esc` closes the window, `Tab`, `Shift+Tab` and the digits `1`-`3` are the window's.
    /// Off while the user types in the window's instruction field
    /// and in any other field or application; it runs out with the snapshot (`valid_until`) like a suggestion.
    pub rewrite_open: bool,
    /// A current Labs list the digits choose from.
    pub pick: Option<Pick>,
    /// The key that shows Word Alternatives, present only while the logic would show them.
    pub alternatives_key: Option<Chord>,
    /// The key that shows Synonyms of the selection, present only while the logic would show them.
    pub synonyms_key: Option<Chord>,
    /// Why `rewrite` is off, for the log when the Rewrite key goes to the application; `None` while `rewrite` is on
    /// and in a snapshot without a field.
    pub rewrite_block: Option<RewritePass>,
    /// A quick second `Space` may end the sentence with a period here: the setting is on, the field is
    /// readable and editable, not a password, the Rewrite window is closed. Whether the text before the caret ends a
    /// word is the logic's check when the command comes.
    pub double_space: bool,
    /// Suggestions can come in this field right now: it is readable, editable and not a password, the
    /// application is not excluded, `Tab` accepts words there, nothing silences suggestions, and no typo fix, picker or
    /// list owns `Tab`.
    pub await_hint: bool,
    /// With `await_hint`: the logic is asking the model for a suggestion for the text as read, and nothing of it can
    /// be taken yet.
    pub hint_pending: bool,
}

/// Why the Rewrite key went to the application instead of opening Rewrite: a closed, text-free code for the log and
/// technical reports (in Claude `Ctrl+D` starts voice input, and the log has to say why the key was passed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RewritePass {
    /// A key that may have moved the focus went to the application after the snapshot.
    FocusMayMove,
    /// No field is known: nothing is focused, the focus is outside a text field, or it has not been read yet.
    NoField,
    /// The focused field's text could not be read.
    Unreadable,
    /// An input method is composing in the field.
    Composing,
    Password,
    /// The application runs with higher rights than WritePilot.
    Elevated,
    /// The application is excluded from Rewrite, a password manager, a remote desktop or an editor left off.
    AppExcluded,
    /// A terminal: `Ctrl+D` ends the input there.
    Terminal,
    /// The selection of the field could not be read.
    SelectionUnknown,
    /// The selection could not be confirmed restorable.
    SelectionNotRestorable,
    /// The field does not accept a replacement of its text.
    NotReplaceable,
    /// No selection and an empty line at the caret.
    NothingToRewrite,
    /// After a possible line break the source could not be rechecked.
    RecheckUnavailable,
}

impl RewritePass {
    pub const ALL: [RewritePass; 13] = [
        Self::FocusMayMove,
        Self::NoField,
        Self::Unreadable,
        Self::Composing,
        Self::Password,
        Self::Elevated,
        Self::AppExcluded,
        Self::Terminal,
        Self::SelectionUnknown,
        Self::SelectionNotRestorable,
        Self::NotReplaceable,
        Self::NothingToRewrite,
        Self::RecheckUnavailable,
    ];

    /// Closed code for the log and technical reports (`rewrite_passed`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::FocusMayMove => "focus_may_move",
            Self::NoField => "no_field",
            Self::Unreadable => "unreadable",
            Self::Composing => "composing",
            Self::Password => "password",
            Self::Elevated => "elevated",
            Self::AppExcluded => "app_excluded",
            Self::Terminal => "terminal",
            Self::SelectionUnknown => "selection_unknown",
            Self::SelectionNotRestorable => "selection_not_restorable",
            Self::NotReplaceable => "not_replaceable",
            Self::NothingToRewrite => "nothing_to_rewrite",
            Self::RecheckUnavailable => "recheck_unavailable",
        }
    }
}

/// What a swallowed key asks the logic to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Insert bytes `from..to` of suggestion `lineage`, plus a space if `space`.
    AcceptWord { lineage: u64, from: usize, to: usize, space: bool },
    /// Insert bytes `from..to` of suggestion `lineage`.
    AcceptAll { lineage: u64, from: usize, to: usize },
    Dismiss { lineage: u64 },
    /// Apply typo fix or emoji `lineage`; `key` is the key pressed, sent to the application if the offer is gone.
    ApplySwap { lineage: u64, key: Chord },
    /// Dismiss typo fix or emoji `lineage`.
    DismissSwap { lineage: u64 },
    /// Send an ordinary `Tab` to the application.
    PlainTab,
    Force,
    ToggleApp,
    ToggleGlobal,
    Rewrite,
    /// A possible line break reached a confirmed editable source. Re-read that exact source before Rewrite;
    /// return the captured shortcut if the source or its permissions cannot be confirmed.
    RecheckRewrite { key: Chord },
    /// `Enter` in an open Rewrite window: the variant replaces the text. `key` goes back to the application if the
    /// window is already gone.
    RewriteAccept { key: Chord },
    /// `Tab`, `Shift+Tab` or a digit in an open Rewrite window: the window steps through its actions
    /// or starts the one of the digit. `key` goes back to the application if the window is already gone.
    RewriteKey { key: Chord, what: RewriteKey },
    /// `Esc` in an open Rewrite window: the window closes, the text stays.
    RewriteCancel { key: Chord },
    /// Item `index` (from 0) of Labs list `lineage`; place `index` of the suggestion strip.
    Pick { lineage: u64, index: usize },
    /// Close Labs list `lineage`.
    CloseList { lineage: u64 },
    ShowAlternatives,
    ShowSynonyms,
    /// A plain `Space` came within [`DOUBLE_SPACE_MS`] after a plain `Space` that went to the application, with no
    /// other key in between. `key` goes to the application if no period is due.
    DoubleSpace { key: Chord },
    /// `Tab` with nothing to take yet while a suggestion for this field is expected: the key waits.
    /// The logic takes the first word once the suggestion is on screen, or gives `key` back to the application when
    /// none comes in time.
    AwaitHint { key: Chord },
}

/// A key of the open Rewrite window other than the replacement and the closing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteKey {
    /// `Tab`: the next action of the window, round.
    Next,
    /// `Shift+Tab`: the previous one.
    Previous,
    /// `1` Translate, `2` Improve, `3` Fix.
    Digit(u8),
}

/// The digits that start an action in the open Rewrite window.
pub const REWRITE_DIGITS: std::ops::RangeInclusive<u8> = 1..=3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub scan: Scan,
    /// Numeric keypad key, numbered 1–9 and with 0 represented as 10.
    pub numpad: Option<u8>,
    pub down: bool,
    pub mods: Mods,
    /// Sent by WritePilot itself.
    pub own: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Pass,
    /// Swallow the key; the command (if any) goes to the logic.
    Swallow(Option<Command>),
}

/// Which staged presentations are actually visible at this key transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentationVisibility {
    pub offered: bool,
    pub swap: bool,
    pub pick: bool,
    /// With `offered`: the offset in [`Offered`] up to which the suggestion is confirmed on screen while a longer
    /// frame of it is still being drawn; `usize::MAX` for all of it.
    pub offered_end: usize,
}
impl PresentationVisibility {
    pub const ALL: Self = Self { offered: true, swap: true, pick: true, offered_end: usize::MAX };
    pub const NONE: Self = Self { offered: false, swap: false, pick: false, offered_end: usize::MAX };
}

/// The window an open Rewrite session was started in: the foreground top-level window and the
/// process of its focused native window, as the hook samples them for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RewriteSource {
    pub foreground: isize,
    pub pid: u32,
}

/// The hook's side: the latest snapshot plus what happened since it was published.
#[derive(Debug, Clone, Default)]
pub struct KeyGate {
    snap: KeySnapshot,
    /// Offset up to which the visible suggestion was taken by swallowed keys.
    from: usize,
    /// A key went to the application after the snapshot was published.
    stale: bool,
    /// A key that may have moved the focus went to the application after the snapshot was published: the snapshot
    /// may describe another field.
    focus_may_move: bool,
    line_break_needs_check: bool,
    /// A key that edits or selects within the field went to the application after the snapshot was published.
    edited: bool,
    /// Swallowed keys not released yet, with the time of their last press or repeat.
    held: Vec<(Scan, u64)>,
    /// Time of the event being decided.
    now: u64,
    /// When the last key that reached the application was a plain `Space` press (not a repeat): its time.
    space_at: Option<u64>,
    /// `Space` is down: a further press without a release is the key's auto-repeat.
    space_down: bool,
    /// When the last key that edits or selects within the field went to the application.
    edit_at: Option<u64>,
    /// The window of the open Rewrite session, set and cleared only by the session's life: snapshots
    /// do not change it.
    rewrite_source: Option<RewriteSource>,
    /// A key went to the field of the open Rewrite since its window opened or got the keys back from its instruction
    /// field: the user goes on typing there, so `Tab`, `Shift+Tab` and the digits are the field's again until the
    /// session starts over; `Enter` and `Esc` stay the window's.
    rewrite_typed: bool,
    /// The window in front for the key decided next, sampled by the hook for that key; used once.
    front: Option<RewriteSource>,
    /// The last press of the Rewrite key went to the application, and why; taken by [`KeyGate::take_rewrite_pass`].
    rewrite_passed: Option<RewritePass>,
}

impl KeyGate {
    /// The Rewrite window opened over a field of `source` (`Some`) or closed, or its own instruction field took the
    /// focus (`None`). While set, `Enter` and `Esc` without modifiers pressed with `source` in front are the Rewrite
    /// window's whatever the age of the snapshot; `Tab`, `Shift+Tab` and the digits `1`-`3` too, until a
    /// key goes to that window: a new `source` gives them back.
    pub fn set_rewrite_source(&mut self, source: Option<RewriteSource>) {
        if source.is_some() && source != self.rewrite_source { self.rewrite_typed = false; }
        self.rewrite_source = source;
    }

    pub fn rewrite_source(&self) -> Option<RewriteSource> {
        self.rewrite_source
    }

    /// The window in front when the next key is decided; the hook samples it for that key only while a Rewrite
    /// source is set. [`KeyGate::decide`] uses it once.
    pub fn observe_front(&mut self, front: Option<RewriteSource>) {
        self.front = front;
    }

    /// Record text that passed through a text-only input path such as VK_PACKET.
    pub fn text_passed(&mut self) {
        if self.rewrite_source.is_some() || self.snap.rewrite_open { self.rewrite_typed = true; }
        self.stale = true;
        self.edited = true;
        self.edit_at = Some(self.now);
        self.focus_may_move = false;
        self.line_break_needs_check = false;
    }

    pub fn snapshot(&self) -> &KeySnapshot {
        &self.snap
    }
    /// Text-free observation only; these never participate in permission checks.
    pub fn consumed_offset(&self) -> usize { self.from }
    pub fn input_is_stale(&self) -> bool { self.stale }

    /// Why the last press of the Rewrite key went to the application, once: the hook writes it to the log.
    pub fn take_rewrite_pass(&mut self) -> Option<RewritePass> {
        self.rewrite_passed.take()
    }

    pub fn publish(&mut self, snap: KeySnapshot) {
        let same = matches!((&self.snap.offered, &snap.offered), (Some(a), Some(b)) if a.lineage == b.lineage);
        let start = snap.offered.as_ref().map_or(0, |o| o.start);
        // Within one suggestion the taken part only grows: a snapshot built before the logic saw the last commands
        // must not hand out the same words twice.
        self.from = if same { self.from.max(start) } else { start };
        if snap.rewrite_open && !self.snap.rewrite_open && self.rewrite_source.is_none() { self.rewrite_typed = false; }
        self.snap = snap;
        self.stale = false;
        self.focus_may_move = false;
        self.line_break_needs_check = false;
        self.edited = false;
    }

    /// `Ctrl+D` is taken: the field allows Rewrite, no key since the snapshot may have moved the focus, and there is
    /// something to rewrite — by the snapshot, or typed or selected since. Keys that stay in the field (typing,
    /// selecting, moving the caret, `Ctrl+A`) do not hand `Ctrl+D` to the application: the user's `Ctrl+A`, `Ctrl+D`
    /// came faster than the field was read again, and the browser added a bookmark.
    /// Rewrite reads the field itself when it starts.
    fn rewrite_allowed(&self) -> bool {
        !self.focus_may_move && (self.snap.rewrite || (self.snap.rewrite_field && self.edited))
    }

    fn offered(&self, now: u64) -> Option<&Offered> {
        self.snap.offered.as_ref().filter(|o| !self.stale && now < self.snap.valid_until && self.from < o.end)
    }

    fn swap(&self, now: u64) -> Option<SwapOffer> {
        self.snap.swap.filter(|_| !self.stale && now < self.snap.valid_until)
    }

    fn pick(&self, now: u64) -> Option<Pick> {
        self.snap.pick.filter(|_| !self.stale && now < self.snap.valid_until)
    }

    /// The Rewrite window's keys are taken: the mark is set, the snapshot has not run out and no key has gone to the
    /// application since it was published (that key may have changed the text or moved the focus).
    fn rewrite_open(&self, now: u64) -> bool {
        self.snap.rewrite_open && !self.stale && now < self.snap.valid_until
    }

    /// `Tab` waits for a suggestion: one is expected in this field and no key since the snapshot may
    /// have moved the focus, and either the user has just typed (the logic has not read the field since) or the logic
    /// is still asking for a suggestion that cannot be taken yet.
    fn awaits_hint(&self, now: u64) -> bool {
        let typed = self.edited && self.edit_at.is_some_and(|t| now.saturating_sub(t) <= AWAIT_AFTER_EDIT_MS);
        let asking = self.snap.hint_pending && !self.stale && now < self.snap.valid_until;
        self.snap.await_hint && !self.focus_may_move && (typed || asking)
    }

    fn hit(binding: Option<Chord>, ev: &KeyEvent) -> bool {
        binding.is_some_and(|c| c.scan == ev.scan && c.mods == ev.mods)
    }

    fn swallow(&mut self, scan: Scan, cmd: Command) -> Decision {
        self.space_at = None;
        self.held.push((scan, self.now));
        Decision::Swallow(Some(cmd))
    }

    /// Pair an accepted press decided against an unpublished suggestion with
    /// its eventual release, leaving the published offer and offset intact.
    pub fn hold_transferred_press(&mut self, scan: Scan, at_ms: u64) {
        self.held.retain(|&(held, _)| held != scan);
        self.held.push((scan, at_ms));
        self.space_at = None;
        if scan == SCAN_SPACE { self.space_down = true; }
    }

    /// A swallowed press the logic gave back to the application (a waiting `Tab` with no suggestion in
    /// time): its auto-repeats and release are the application's again, as for any key that went there.
    pub fn forget_held(&mut self, scan: Scan) {
        self.held.retain(|&(held, _)| held != scan);
    }

    /// Filter only presentation-dependent commands, without publishing a new snapshot:
    /// publication would reset stale/edited state and could revive an offer after typing.
    pub fn decide_with_visibility(&mut self, ev: KeyEvent, now: u64, visible: PresentationVisibility) -> Decision {
        let offered = if !visible.offered {
            Some(self.snap.offered.take())
        } else if let Some(o) = self.snap.offered.as_mut().filter(|o| visible.offered_end < o.end) {
            // Only text already shown may be taken: whole words up to the confirmed end, never a space after it.
            let whole = o.clone();
            o.shown_up_to(visible.offered_end);
            Some(Some(whole))
        } else {
            None
        };
        let swap = (!visible.swap).then(|| self.snap.swap.take());
        let pick = (!visible.pick).then(|| self.snap.pick.take());
        let decision = self.decide(ev, now);
        if let Some(value) = offered { self.snap.offered = value; }
        if let Some(value) = swap { self.snap.swap = value; }
        if let Some(value) = pick { self.snap.pick = value; }
        decision
    }

    pub fn decide(&mut self, ev: KeyEvent, now: u64) -> Decision {
        let front = self.front.take();
        if ev.own {
            return Decision::Pass;
        }
        let decision = self.decide_from(ev, now, front);
        // A press the field of the open Rewrite gets: the user goes on typing there.
        let to_rewrite_field = match self.rewrite_source {
            Some(source) => front == Some(source),
            None => self.snap.rewrite_open,
        };
        if decision == Decision::Pass && ev.down && !is_modifier(ev.scan) && to_rewrite_field {
            self.rewrite_typed = true;
        }
        decision
    }

    fn decide_from(&mut self, ev: KeyEvent, now: u64, front: Option<RewriteSource>) -> Decision {
        self.now = now;
        let space_repeat = ev.scan == SCAN_SPACE && ev.down && self.space_down;
        if ev.scan == SCAN_SPACE {
            self.space_down = ev.down;
        }
        if let Some(i) = self.held.iter().position(|&(s, _)| s == ev.scan) {
            let (_, at) = self.held[i];
            if !ev.down {
                self.held.swap_remove(i);
                return Decision::Swallow(None);
            }
            if now.saturating_sub(at) <= HELD_LOST_MS {
                self.held[i].1 = now;
                return Decision::Swallow(None);
            }
            // its release never came: this is a new press, decided as any other
            self.held.swap_remove(i);
        }
        if !ev.down || is_modifier(ev.scan) {
            return Decision::Pass;
        }
        // The open Rewrite keeps `Enter` and `Esc` in the window it was started in even when the snapshot ran out or
        // a key went to the application since: the replacement checks the field itself. `Tab`,
        // `Shift+Tab` and the digits move nothing in the text when taken wrongly, but they are typing: once a key went
        // to the field since the window opened, they are the field's again.
        let in_rewrite_source = self.rewrite_source.is_some() && front == self.rewrite_source;
        let shift_tab = ev.scan == SCAN_TAB && ev.mods == Mods { shift: true, ..NO_MODS };
        if (self.rewrite_open(now) || in_rewrite_source) && (ev.mods == NO_MODS || shift_tab) {
            let key = Chord::new(ev.scan, ev.mods);
            let steps = !self.rewrite_typed;
            let cmd = match ev.scan {
                SCAN_ENTER | SCAN_NUMPAD_ENTER => Some(Command::RewriteAccept { key }),
                SCAN_ESC => Some(Command::RewriteCancel { key }),
                SCAN_TAB if !steps => None,
                SCAN_TAB if shift_tab => Some(Command::RewriteKey { key, what: RewriteKey::Previous }),
                SCAN_TAB => Some(Command::RewriteKey { key, what: RewriteKey::Next }),
                _ => digit(ev.scan).or(ev.numpad).filter(|n| steps && REWRITE_DIGITS.contains(n))
                    .map(|n| Command::RewriteKey { key, what: RewriteKey::Digit(n) }),
            };
            if let Some(cmd) = cmd {
                // the key did not reach the application: the field is as the snapshot knows it, the window's next key
                // is still the window's
                return self.swallow(ev.scan, cmd);
            }
        }
        let b = self.snap.bindings;
        if self.line_break_needs_check && self.snap.rewrite_field && Self::hit(b.rewrite, &ev) {
            self.line_break_needs_check = false;
            return self.swallow(ev.scan, Command::RecheckRewrite { key: Chord::new(ev.scan, ev.mods) });
        }
        // the strip closes first: the fix or the suggestion under it stays for the next `Esc`
        if let Some(p) = self.pick(now)
            && p.places != 0
            && p.esc
            && Self::hit(b.dismiss, &ev)
        {
            self.stale = true;
            return self.swallow(ev.scan, Command::CloseList { lineage: p.lineage });
        }
        if let Some(w) = self.swap(now) {
            if (w.tab && Self::hit(b.accept_word, &ev)) || Self::hit(b.accept_all, &ev) {
                self.stale = true;
                return self.swallow(ev.scan, Command::ApplySwap { lineage: w.lineage, key: Chord::new(ev.scan, ev.mods) });
            } else if w.esc && Self::hit(b.dismiss, &ev) {
                self.stale = true;
                return self.swallow(ev.scan, Command::DismissSwap { lineage: w.lineage });
            }
        }
        if let Some(p) = self.pick(now)
            && p.digits
            && ev.mods == NO_MODS
            && let Some(index) = digit(ev.scan).or(ev.numpad).and_then(|n| p.index(n))
        {
            self.stale = true;
            return self.swallow(ev.scan, Command::Pick { lineage: p.lineage, index });
        }
        if let Some(o) = self.offered(now).cloned() {
            if Self::hit(b.accept_word, &ev) {
                if let Some(&(to, space)) = o.words.iter().find(|(to, _)| *to > self.from) {
                    let from = self.from;
                    self.from = to;
                    return self.swallow(ev.scan, Command::AcceptWord { lineage: o.lineage, from, to, space });
                }
            } else if Self::hit(b.accept_all, &ev) {
                let from = self.from;
                self.from = o.end;
                return self.swallow(ev.scan, Command::AcceptAll { lineage: o.lineage, from, to: o.end });
            } else if o.esc && Self::hit(b.dismiss, &ev) {
                self.stale = true;
                return self.swallow(ev.scan, Command::Dismiss { lineage: o.lineage });
            } else if Self::hit(b.plain_tab, &ev) {
                self.stale = true;
                return self.swallow(ev.scan, Command::PlainTab);
            }
        }
        if Self::hit(b.accept_word, &ev) && self.awaits_hint(now) {
            return self.swallow(ev.scan, Command::AwaitHint { key: Chord::new(ev.scan, ev.mods) });
        }
        if self.offered(now).is_none()
            && let Some(p) = self.pick(now)
            && p.esc
            && Self::hit(b.dismiss, &ev)
        {
            self.stale = true;
            return self.swallow(ev.scan, Command::CloseList { lineage: p.lineage });
        }
        let other = [
            (self.snap.force, b.force, Command::Force),
            (self.snap.toggle_app, b.toggle_app, Command::ToggleApp),
            (self.snap.toggle_global, b.toggle_global, Command::ToggleGlobal),
            // Ctrl+D only while no key since the snapshot may have moved the focus (Alt+Tab to another window): the
            // snapshot may describe another field
            (self.rewrite_allowed(), b.rewrite, Command::Rewrite),
            (self.snap.alternatives_key.is_some(), self.snap.alternatives_key, Command::ShowAlternatives),
            (self.snap.synonyms_key.is_some(), self.snap.synonyms_key, Command::ShowSynonyms),
        ];
        for (allowed, binding, cmd) in other {
            if allowed && Self::hit(binding, &ev) {
                self.stale = true;
                return self.swallow(ev.scan, cmd);
            }
        }
        let plain_space = ev.scan == SCAN_SPACE && ev.mods == NO_MODS && !space_repeat;
        if plain_space
            && self.snap.double_space
            && !self.focus_may_move
            && self.space_at.is_some_and(|t| now.saturating_sub(t) <= DOUBLE_SPACE_MS)
        {
            // the field changes: a suggestion of the snapshot no longer fits it; a third Space is a plain one
            self.stale = true;
            self.edited = true;
            return self.swallow(ev.scan, Command::DoubleSpace { key: Chord::new(ev.scan, ev.mods) });
        }
        self.space_at = plain_space.then_some(now);
        if Self::hit(b.rewrite, &ev) {
            self.rewrite_passed = Some(if self.focus_may_move {
                RewritePass::FocusMayMove
            } else {
                self.snap.rewrite_block.unwrap_or(RewritePass::NoField)
            });
        }
        self.stale = true;
        if stays_in_field(&ev) {
            self.edited = true;
            self.edit_at = Some(now);
        } else {
            self.line_break_needs_check = (!self.focus_may_move || self.line_break_needs_check)
                && matches!(ev.scan, SCAN_ENTER | SCAN_NUMPAD_ENTER)
                && ev.mods == Mods { shift: true, ..NO_MODS };
            self.focus_may_move = true;
        }
        Decision::Pass
    }
}

/// The key edits, selects or moves the caret within the focused field and cannot move the focus elsewhere: typing
/// (with or without `Shift`), `Backspace`, `Delete`, `Insert`, arrows, `Home`, `End`, page keys (also with `Ctrl` and
/// `Shift`), and `Ctrl` + `A`, `C`, `X`, `V`, `Z`, `Y`. Anything with `Alt` or `Win`, `Tab`, `Enter`, `Esc`, function
/// keys and other `Ctrl` chords may move it (`Ctrl+L`, `Ctrl+T`, `Ctrl+Tab`, `F6`).
fn stays_in_field(ev: &KeyEvent) -> bool {
    if ev.mods.alt || ev.mods.win {
        return false;
    }
    const NAV: [Scan; 10] = [0xE047, 0xE048, 0xE049, 0xE04B, 0xE04D, 0xE04F, 0xE050, 0xE051, 0xE052, 0xE053];
    const BACKSPACE: Scan = 0x0E;
    if NAV.contains(&ev.scan) || ev.scan == BACKSPACE {
        return true;
    }
    if ev.mods.ctrl {
        // A, C, X, V, Z, Y
        return matches!(ev.scan, 0x1E | 0x2E | 0x2D | 0x2F | 0x2C | 0x15);
    }
    // the typing keys of the main block (digits row, three letter rows with their punctuation, the key above Tab, the
    // ISO key, space) and of the numeric keypad
    matches!(ev.scan, 0x02..=0x0D | 0x10..=0x1B | 0x1E..=0x29 | 0x2B..=0x35 | 0x37 | 0x39 | 0x47..=0x53 | 0x56 | 0xE035)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(scan: Scan, mods: Mods) -> KeyEvent {
        KeyEvent { scan, down: true, mods, numpad: None, own: false }
    }
    fn up(scan: Scan) -> KeyEvent {
        KeyEvent { scan, down: false, mods: NO_MODS, numpad: None, own: false }
    }
    const TAB: KeyEvent = KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: false };
    const ABOVE: KeyEvent = KeyEvent { scan: SCAN_ABOVE_TAB, down: true, mods: NO_MODS, numpad: None, own: false };
    const ESC: KeyEvent = KeyEvent { scan: SCAN_ESC, down: true, mods: NO_MODS, numpad: None, own: false };

    /// Suggestion " world is fine" of lineage 7: words end at 6, 9, 14.
    fn snap(now: u64) -> KeySnapshot {
        KeySnapshot {
            offered: Some(Offered { lineage: 7, start: 0, words: vec![(6, false), (9, false), (14, false)], end: 14, esc: true }),
            valid_until: now + STALE_MS,
            ..KeySnapshot::default()
        }
    }

    fn gate(now: u64) -> KeyGate {
        let mut g = KeyGate::default();
        g.publish(snap(now));
        g
    }

    fn shown_up_to(end: usize) -> PresentationVisibility {
        PresentationVisibility { offered_end: end, ..PresentationVisibility::ALL }
    }

    #[test]
    fn a_suggestion_confirmed_only_in_part_gives_tab_whole_words_inside_the_shown_end() {
        let mut g = gate(0);
        assert!(matches!(g.decide_with_visibility(TAB, 1, shown_up_to(9)),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 6, space: false }))));
        assert_eq!(g.snapshot(), &snap(0), "the snapshot keeps the whole offer for later keys");
        g.decide(up(SCAN_TAB), 2);
        assert!(matches!(g.decide_with_visibility(TAB, 3, shown_up_to(9)),
            Decision::Swallow(Some(Command::AcceptWord { from: 6, to: 9, .. }))));
        g.decide(up(SCAN_TAB), 4);
        assert_eq!(g.decide_with_visibility(TAB, 5, shown_up_to(9)), Decision::Pass, "the next word is not on screen yet");

        let mut all = gate(0);
        assert!(matches!(all.decide_with_visibility(ABOVE, 1, shown_up_to(9)),
            Decision::Swallow(Some(Command::AcceptAll { from: 0, to: 9, .. }))), "accept-all takes only the shown part");
        let mut inside = gate(0);
        assert_eq!(inside.decide_with_visibility(TAB, 1, shown_up_to(5)),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 5, space: false })),
            "a word cut by the shown end gives only its shown part");
        inside.decide(up(SCAN_TAB), 2);
        assert_eq!(inside.decide_with_visibility(TAB, 3, shown_up_to(5)), Decision::Pass, "nothing more is on screen");
        let mut whole = gate(0);
        assert!(matches!(whole.decide_with_visibility(ABOVE, 1, shown_up_to(14)),
            Decision::Swallow(Some(Command::AcceptAll { to: 14, .. }))), "a bound at the end is the whole offer");
    }

    /// " continues tomorrow" with «trailing space» on, as `word_ends` gives it: the first word ends after its space.
    fn spaced(now: u64) -> KeySnapshot {
        KeySnapshot {
            offered: Some(Offered { lineage: 7, start: 0, words: vec![(11, false), (19, true)], end: 19, esc: true }),
            ..snap(now)
        }
    }

    #[test]
    fn a_word_whose_trailing_space_is_not_drawn_yet_is_taken_up_to_the_shown_end_without_the_space() {
        let mut g = KeyGate::default();
        g.publish(spaced(0));
        assert_eq!(g.decide_with_visibility(TAB, 1, shown_up_to(10)),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 10, space: false })));
        g.decide(up(SCAN_TAB), 2);
        assert_eq!(g.decide_with_visibility(TAB, 3, shown_up_to(10)), Decision::Pass, "the space itself was never drawn");
        let mut whole = KeyGate::default();
        whole.publish(spaced(0));
        assert_eq!(whole.decide_with_visibility(TAB, 1, PresentationVisibility::ALL),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 11, space: false })));
        whole.decide(up(SCAN_TAB), 2);
        assert_eq!(whole.decide_with_visibility(TAB, 3, shown_up_to(18)),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 11, to: 18, space: false })),
            "the last word's added space needs all of the offer on screen");
        let mut off = KeyGate::default();
        off.publish(KeySnapshot { offered: Some(Offered { words: Vec::new(), ..spaced(0).offered.unwrap() }), ..spaced(0) });
        assert_eq!(off.decide_with_visibility(TAB, 1, shown_up_to(10)), Decision::Pass, "Tab off in this app stays off");
    }

    #[test]
    fn presentation_visibility_does_not_reset_a_passed_keys_stale_state() {
        let mut g = gate(0);
        assert_eq!(g.decide_with_visibility(TAB, 1, PresentationVisibility::NONE), Decision::Pass);
        assert_eq!(g.decide_with_visibility(up(SCAN_TAB), 2, PresentationVisibility::ALL), Decision::Pass);
        assert_eq!(g.decide_with_visibility(TAB, 3, PresentationVisibility::ALL), Decision::Pass,
            "a render ack is not a new field reading after a passed Tab");
    }

    #[test]
    fn visibility_changes_preserve_held_release_and_consumed_word_offset() {
        let mut g = gate(0);
        assert!(matches!(g.decide_with_visibility(TAB, 1, PresentationVisibility::ALL),
            Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 6, .. }))));
        assert_eq!(g.decide_with_visibility(up(SCAN_TAB), 2, PresentationVisibility::NONE), Decision::Swallow(None));
        assert!(matches!(g.decide_with_visibility(TAB, 3, PresentationVisibility::ALL),
            Decision::Swallow(Some(Command::AcceptWord { from: 6, to: 9, .. }))));
    }

    #[test]
    fn an_open_rewrite_window_takes_enter_tab_and_esc_and_leaves_other_keys() {
        let mut g = gate(0);
        g.publish(KeySnapshot { rewrite_open: true, ..snap(0) });
        let enter = down(SCAN_ENTER, NO_MODS);
        assert_eq!(g.decide(enter, 1), Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(SCAN_ENTER, NO_MODS) })));
        assert_eq!(g.decide(enter, 2), Decision::Swallow(None), "a repeat of the held key is swallowed");
        assert_eq!(g.decide(up(SCAN_ENTER), 3), Decision::Swallow(None), "and its release");
        assert_eq!(g.decide(up(SCAN_ENTER), 4), Decision::Pass);
        assert_eq!(
            g.decide(TAB, 5),
            Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(SCAN_TAB, NO_MODS), what: RewriteKey::Next })),
            "Tab is the window's even with a suggestion offered; it steps to the next action"
        );
        assert_eq!(g.decide(up(SCAN_TAB), 6), Decision::Swallow(None));
        assert_eq!(
            g.decide(down(SCAN_NUMPAD_ENTER, NO_MODS), 7),
            Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(SCAN_NUMPAD_ENTER, NO_MODS) }))
        );
        assert_eq!(g.decide(up(SCAN_NUMPAD_ENTER), 8), Decision::Swallow(None));
        assert_eq!(g.decide(ESC, 9), Decision::Swallow(Some(Command::RewriteCancel { key: Chord::new(SCAN_ESC, NO_MODS) })));
        assert_eq!(g.decide(up(SCAN_ESC), 10), Decision::Swallow(None));
        assert_eq!(g.decide(down(SCAN_ENTER, Mods { shift: true, ..NO_MODS }), 11), Decision::Pass, "Shift+Enter is the application's");
    }

    /// In the open Rewrite window `Tab` and `Shift+Tab` step through its actions and
    /// the digits `1`-`3` start Translate, Improve and Fix; nothing else changes hands, and none of these keys is taken
    /// while the window is closed, its snapshot is stale or the user types in its instruction field.
    #[test]
    fn the_open_rewrite_window_steps_with_tab_and_starts_actions_with_its_digits() {
        let shift = Mods { shift: true, ..NO_MODS };
        let key = |scan, what| Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(scan, NO_MODS), what }));
        let numpad = |scan, n| KeyEvent { scan, down: true, mods: NO_MODS, numpad: Some(n), own: false };
        let open = || KeySnapshot { rewrite_open: true, offered: None, ..snap(0) };
        let mut g = KeyGate::default();
        g.publish(open());
        assert_eq!(g.decide(TAB, 1), key(SCAN_TAB, RewriteKey::Next), "Tab no longer replaces");
        assert_eq!(g.decide(up(SCAN_TAB), 2), Decision::Swallow(None));
        assert_eq!(g.decide(down(SCAN_TAB, shift), 3),
            Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(SCAN_TAB, shift), what: RewriteKey::Previous })));
        assert_eq!(g.decide(up(SCAN_TAB), 4), Decision::Swallow(None));
        for (scan, n) in [(0x02, 1), (0x03, 2), (0x04, 3)] {
            assert_eq!(g.decide(down(scan, NO_MODS), 5), key(scan, RewriteKey::Digit(n)), "top-row {n}");
            assert_eq!(g.decide(up(scan), 6), Decision::Swallow(None));
        }
        assert_eq!(g.decide(numpad(0x50, 2), 7),
            Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(0x50, NO_MODS), what: RewriteKey::Digit(2) })), "numpad 2");
        assert_eq!(g.decide(up(0x50), 8), Decision::Swallow(None));
        assert_eq!(g.decide(down(0x05, NO_MODS), 9), Decision::Pass, "4 is the application's");
        assert_eq!(g.decide(up(0x05), 10), Decision::Pass);
        let mut g = KeyGate::default();
        g.publish(open());
        assert_eq!(g.decide(down(0x02, CTRL), 11), Decision::Pass, "Ctrl+1 is the application's");
        assert_eq!(g.decide(down(SCAN_TAB, CTRL), 12), Decision::Pass, "Ctrl+Tab is the application's");
        // closed: the digits type and Tab is the application's
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite_open: false, offered: None, ..snap(0) });
        assert_eq!(g.decide(down(0x02, NO_MODS), 1), Decision::Pass);
        assert_eq!(g.decide(TAB, 2), Decision::Pass);
        assert_eq!(g.decide(down(SCAN_TAB, shift), 3), Decision::Pass);
        // stale: a key went to the application since the snapshot, or the snapshot ran out
        let mut g = KeyGate::default();
        g.publish(open());
        assert_eq!(g.decide(down(0x1E, NO_MODS), 1), Decision::Pass);
        assert_eq!(g.decide(down(0x03, NO_MODS), 2), Decision::Pass, "after a key the application got");
        assert_eq!(g.decide(TAB, 3), Decision::Pass);
        let mut g = KeyGate::default();
        g.publish(open());
        assert_eq!(g.decide(down(0x03, NO_MODS), STALE_MS), Decision::Pass, "an old snapshot takes no digit");
        // the instruction field has the focus: the logic drops the mark and the session's window is not in front
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite_open: false, offered: None, ..snap(0) });
        g.set_rewrite_source(Some(SOURCE));
        g.observe_front(Some(RewriteSource { foreground: 0x3003, pid: 7 }));
        assert_eq!(g.decide(down(0x02, NO_MODS), 1), Decision::Pass, "typed into the instruction field");
        g.observe_front(Some(RewriteSource { foreground: 0x3003, pid: 7 }));
        assert_eq!(g.decide(TAB, 2), Decision::Pass);
        // the session's own window keeps the digits whatever the snapshot
        g.observe_front(Some(SOURCE));
        assert_eq!(g.decide(down(0x04, NO_MODS), 3), key(0x04, RewriteKey::Digit(3)));
    }

    /// After `Ctrl+D` the user goes on typing in the source field («встреча в 12»). The letters
    /// reach the field, and so must the digits and `Tab`: neither may start Translate or Improve nor step the window,
    /// even with the session's window in front (only `Enter` and `Esc` stay its own there) and even after the
    /// logic read the field again. The session starting over gives the keys back to the window.
    #[test]
    fn digits_and_tab_typed_on_in_the_rewrite_source_field_reach_the_field() {
        let shift = Mods { shift: true, ..NO_MODS };
        let open = |now| KeySnapshot { rewrite_open: true, offered: None, valid_until: now + STALE_MS, ..snap(0) };
        let in_source = |g: &mut KeyGate, ev, now| { g.observe_front(Some(SOURCE)); g.decide(ev, now) };
        let digit = |scan, n| Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(scan, NO_MODS), what: RewriteKey::Digit(n) }));
        let mut g = KeyGate::default();
        g.publish(open(0));
        g.set_rewrite_source(Some(SOURCE));
        assert_eq!(in_source(&mut g, down(0x2F, NO_MODS), 1), Decision::Pass, "a letter is the field's");
        assert_eq!(in_source(&mut g, up(0x2F), 2), Decision::Pass);
        // the logic read the field after the letter: the mark is fresh again, the digits are still typing
        g.publish(open(3));
        for (scan, at) in [(0x02, 4), (0x03, 6)] {
            assert_eq!(in_source(&mut g, down(scan, NO_MODS), at), Decision::Pass, "digit {scan:#x} types");
            assert_eq!(in_source(&mut g, up(scan), at + 1), Decision::Pass);
        }
        let numpad = KeyEvent { scan: 0x4F, down: true, mods: NO_MODS, numpad: Some(1), own: false };
        assert_eq!(in_source(&mut g, numpad, 8), Decision::Pass, "numpad 1 types");
        assert_eq!(in_source(&mut g, TAB, 9), Decision::Pass, "Tab is the field's");
        assert_eq!(in_source(&mut g, down(SCAN_TAB, shift), 10), Decision::Pass, "Shift+Tab is the field's");
        // `Enter` and `Esc` stay the window's: the replacement checks the field itself
        assert_eq!(in_source(&mut g, down(SCAN_ENTER, NO_MODS), 11),
            Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(SCAN_ENTER, NO_MODS) })));
        assert_eq!(in_source(&mut g, up(SCAN_ENTER), 12), Decision::Swallow(None));
        assert_eq!(in_source(&mut g, ESC, 13), Decision::Swallow(Some(Command::RewriteCancel { key: Chord::new(SCAN_ESC, NO_MODS) })));
        // a key typed in another window (the window's own instruction field) is not typing in the source field
        let mut g = KeyGate::default();
        g.publish(open(0));
        g.set_rewrite_source(Some(SOURCE));
        g.observe_front(Some(RewriteSource { foreground: 0x3003, pid: 7 }));
        assert_eq!(g.decide(down(0x2F, NO_MODS), 1), Decision::Pass);
        assert_eq!(in_source(&mut g, down(0x02, NO_MODS), 2), digit(0x02, 1));
        // the instruction field gave the keys back, or a new session opened: the window's keys again
        let mut g = KeyGate::default();
        g.publish(open(0));
        g.set_rewrite_source(Some(SOURCE));
        assert_eq!(in_source(&mut g, down(0x2F, NO_MODS), 1), Decision::Pass);
        assert_eq!(in_source(&mut g, TAB, 2), Decision::Pass);
        g.set_rewrite_source(None);
        g.set_rewrite_source(Some(SOURCE));
        assert_eq!(in_source(&mut g, TAB, 3),
            Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(SCAN_TAB, NO_MODS), what: RewriteKey::Next })));
        // without a sampled window the fresh mark alone decides, and a key since the window opened counts the same
        let mut g = KeyGate::default();
        g.publish(open(0));
        assert_eq!(g.decide(down(0x2F, NO_MODS), 1), Decision::Pass);
        g.publish(open(2));
        assert_eq!(g.decide(down(0x02, NO_MODS), 3), Decision::Pass, "typed on: the digit is the field's");
        g.publish(KeySnapshot { rewrite_open: false, offered: None, ..snap(4) });
        g.publish(open(5));
        assert_eq!(g.decide(down(0x02, NO_MODS), 6), digit(0x02, 1), "a new window takes its digits");
    }

    /// Enter used to send the message while the Rewrite window was open. A held Enter is not the way: once
    /// its press was the window's, its repeats and release stay swallowed even when the logic closes the window
    /// meanwhile (a refused replacement used to), so only a new press can reach the application.
    #[test]
    fn a_held_enter_stays_swallowed_when_the_window_closes_under_it() {
        let open = |now| KeySnapshot { rewrite_open: true, offered: None, valid_until: now + STALE_MS, ..KeySnapshot::default() };
        let closed = |now| KeySnapshot { rewrite_open: false, offered: None, valid_until: now + STALE_MS, ..KeySnapshot::default() };
        let mut g = KeyGate::default();
        g.publish(open(0));
        let enter = down(SCAN_ENTER, NO_MODS);
        assert_eq!(g.decide(enter, 10), Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(SCAN_ENTER, NO_MODS) })));
        // the replacement is refused and the logic publishes its new snapshot while the key is still down
        g.publish(closed(40));
        for (i, at) in (500..1500).step_by(33).enumerate() {
            assert_eq!(g.decide(enter, at), Decision::Swallow(None), "repeat {i} at {at} ms");
        }
        assert_eq!(g.decide(up(SCAN_ENTER), 1520), Decision::Swallow(None), "its release");
        g.publish(closed(1600));
        assert_eq!(g.decide(enter, 1700), Decision::Pass, "a new press after the window closed is the application's");
    }

    #[test]
    fn the_rewrite_window_keys_go_stale_like_a_suggestion() {
        let open = || KeySnapshot { rewrite_open: true, offered: None, ..snap(0) };
        let accept = |scan| Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(scan, NO_MODS) }));
        // a key that went to the application may have changed the text or the focus: Enter is the application's
        let mut g = KeyGate::default();
        g.publish(open());
        assert_eq!(g.decide(down(0x1E, NO_MODS), 1), Decision::Pass, "letters reach the application");
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 2), Decision::Pass, "Enter after a key the application got");
        assert_eq!(g.decide(up(SCAN_ENTER), 3), Decision::Pass);
        assert_eq!(g.decide(ESC, 4), Decision::Pass);
        assert_eq!(g.decide(TAB, 5), Decision::Pass);
        g.publish(open());
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 6), accept(SCAN_ENTER), "a snapshot taken after that key");
        // the snapshot runs out: nothing has confirmed the focus for STALE_MS
        let mut g = KeyGate::default();
        g.publish(open());
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), STALE_MS - 1), accept(SCAN_ENTER));
        assert_eq!(g.decide(up(SCAN_ENTER), STALE_MS - 1), Decision::Swallow(None));
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), STALE_MS), Decision::Pass, "an old snapshot takes no Enter");
        assert_eq!(g.decide(up(SCAN_ENTER), STALE_MS), Decision::Pass);
        assert_eq!(g.decide(ESC, STALE_MS), Decision::Pass);
        assert_eq!(g.decide(TAB, STALE_MS + 1), Decision::Pass);
    }

    const SOURCE: RewriteSource = RewriteSource { foreground: 0x1001, pid: 42 };

    /// With the Rewrite window open, Enter reached Edge after a click on the
    /// window's empty strip (the logic read the window's own page, 3 of 3) and once after typing in the field (1 of
    /// 18): the snapshot no longer said `rewrite_open`. In the window the Rewrite was started in its keys stay its own.
    #[test]
    fn the_open_rewrite_keeps_its_keys_in_its_window_whatever_the_snapshot() {
        let accept = |scan| Decision::Swallow(Some(Command::RewriteAccept { key: Chord::new(scan, NO_MODS) }));
        let in_source = |g: &mut KeyGate, ev: KeyEvent, at: u64| { g.observe_front(Some(SOURCE)); g.decide(ev, at) };
        let open = || KeySnapshot { rewrite_open: true, offered: None, ..snap(0) };
        // a key went to the application since the snapshot (typing after the click)
        let mut g = KeyGate::default();
        g.publish(open());
        g.set_rewrite_source(Some(SOURCE));
        assert_eq!(in_source(&mut g, down(0x1E, NO_MODS), 1), Decision::Pass, "letters reach the application");
        assert_eq!(in_source(&mut g, down(SCAN_ENTER, NO_MODS), 2), accept(SCAN_ENTER));
        assert_eq!(g.decide(up(SCAN_ENTER), 3), Decision::Swallow(None));
        // the snapshot ran out
        let mut g = KeyGate::default();
        g.publish(open());
        g.set_rewrite_source(Some(SOURCE));
        assert_eq!(in_source(&mut g, down(SCAN_ENTER, NO_MODS), STALE_MS * 10), accept(SCAN_ENTER));
        assert_eq!(g.decide(up(SCAN_ENTER), STALE_MS * 10), Decision::Swallow(None));
        // the logic published a snapshot without the mark (it read another element, or the focus event emptied it)
        g.publish(KeySnapshot::default());
        assert_eq!(in_source(&mut g, TAB, 1),
            Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(SCAN_TAB, NO_MODS), what: RewriteKey::Next })));
        assert_eq!(g.decide(up(SCAN_TAB), 2), Decision::Swallow(None));
        assert_eq!(in_source(&mut g, down(SCAN_NUMPAD_ENTER, NO_MODS), 3), accept(SCAN_NUMPAD_ENTER));
        assert_eq!(g.decide(up(SCAN_NUMPAD_ENTER), 4), Decision::Swallow(None));
        assert_eq!(in_source(&mut g, ESC, 5), Decision::Swallow(Some(Command::RewriteCancel { key: Chord::new(SCAN_ESC, NO_MODS) })));
        assert_eq!(g.decide(up(SCAN_ESC), 6), Decision::Swallow(None));
        assert_eq!(in_source(&mut g, down(SCAN_ENTER, Mods { shift: true, ..NO_MODS }), 7), Decision::Pass, "Shift+Enter is the application's");
        assert_eq!(in_source(&mut g, down(SCAN_ENTER, CTRL), 8), Decision::Pass, "Ctrl+Enter is the application's");
    }

    #[test]
    fn the_rewrite_source_takes_no_key_in_another_window_or_unsampled() {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot::default());
        g.set_rewrite_source(Some(SOURCE));
        g.observe_front(Some(RewriteSource { foreground: 0x2002, pid: 42 }));
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 1), Decision::Pass, "another window of the same process");
        g.observe_front(Some(RewriteSource { foreground: SOURCE.foreground, pid: 43 }));
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 2), Decision::Pass, "the same handle, another process");
        g.observe_front(None);
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 3), Decision::Pass, "the window in front is unknown");
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 4), Decision::Pass, "not sampled for this key");
        // the sample is for one key only
        g.observe_front(Some(SOURCE));
        assert_eq!(g.decide(down(0x1E, NO_MODS), 5), Decision::Pass);
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 6), Decision::Pass, "the letter used the sample");
        // the session ended (or the instruction field has the focus): Enter is the application's again
        g.set_rewrite_source(None);
        g.observe_front(Some(SOURCE));
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 7), Decision::Pass);
        assert_eq!(g.rewrite_source(), None);
    }

    #[test]
    fn snapshots_do_not_change_the_rewrite_source() {
        let mut g = KeyGate::default();
        g.set_rewrite_source(Some(SOURCE));
        g.publish(KeySnapshot::default());
        g.publish(KeySnapshot { rewrite_open: false, offered: None, ..snap(0) });
        assert_eq!(g.rewrite_source(), Some(SOURCE));
    }

    #[test]
    fn enter_and_esc_are_the_applications_while_no_rewrite_window_is_open() {
        let mut g = gate(0);
        assert_eq!(g.decide(down(SCAN_ENTER, NO_MODS), 1), Decision::Pass);
        assert_eq!(g.decide(up(SCAN_ENTER), 2), Decision::Pass);
        g.publish(KeySnapshot { rewrite_open: false, offered: None, ..snap(0) });
        assert_eq!(g.decide(ESC, 3), Decision::Pass);
    }

    #[test]
    fn tab_takes_words_one_by_one_then_goes_to_the_application() {
        let mut g = gate(0);
        let w = |from, to| Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from, to, space: false }));
        assert_eq!(g.decide(TAB, 1), w(0, 6));
        assert_eq!(g.decide(up(SCAN_TAB), 2), Decision::Swallow(None), "the release of a swallowed Tab is swallowed too");
        assert_eq!(g.decide(TAB, 3), w(6, 9), "a fast second Tab takes the second word without a new snapshot");
        assert_eq!(g.decide(up(SCAN_TAB), 4), Decision::Swallow(None));
        assert_eq!(g.decide(TAB, 5), w(9, 14));
        assert_eq!(g.decide(up(SCAN_TAB), 6), Decision::Swallow(None));
        assert_eq!(g.decide(TAB, 7), Decision::Pass, "nothing left: Tab is the application's");
        assert_eq!(g.decide(up(SCAN_TAB), 8), Decision::Pass);
    }

    #[test]
    fn key_above_tab_takes_the_rest_after_taken_words() {
        let mut g = gate(0);
        g.decide(TAB, 1);
        g.decide(up(SCAN_TAB), 1);
        assert_eq!(g.decide(ABOVE, 2), Decision::Swallow(Some(Command::AcceptAll { lineage: 7, from: 6, to: 14 })));
        g.decide(up(SCAN_ABOVE_TAB), 2);
        assert_eq!(g.decide(TAB, 3), Decision::Pass);
        assert_eq!(g.decide(ABOVE, 4), Decision::Pass, "ё / ` types normally once the suggestion is used up");
    }

    #[test]
    fn a_lost_release_does_not_swallow_the_next_press() {
        // Tab taken as AcceptWord, its release never reaches the hook
        let mut g = gate(0);
        assert!(matches!(g.decide(TAB, 1), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        assert_eq!(g.decide(TAB, 500), Decision::Swallow(None), "an autorepeat after the repeat delay");
        assert_eq!(g.decide(TAB, 530), Decision::Swallow(None), "and the next one");
        // much later, with no suggestion: the press goes to the application
        g.publish(KeySnapshot { valid_until: 5000, ..KeySnapshot::default() });
        assert_eq!(g.decide(TAB, 530 + HELD_LOST_MS + 1), Decision::Pass);
        assert_eq!(g.decide(up(SCAN_TAB), 1700), Decision::Pass);
        // with a suggestion the new press is a command again
        let mut g = gate(0);
        assert!(matches!(g.decide(TAB, 1), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        g.publish(snap(3000));
        assert!(matches!(g.decide(TAB, 3000), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    }

    #[test]
    fn ctrl_d_after_a_key_went_to_the_application_goes_there_too() {
        // Alt+Tab, then Ctrl+D before the new field was read
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite: true, valid_until: 350, ..KeySnapshot::default() });
        let ctrl_d = down(SCAN_D, CTRL);
        assert_eq!(g.decide(ctrl_d, 1), Decision::Swallow(Some(Command::Rewrite)));
        g.decide(up(SCAN_D), 2);
        assert_eq!(g.decide(down(SCAN_TAB, Mods { alt: true, ..NO_MODS }), 3), Decision::Pass);
        assert_eq!(g.decide(ctrl_d, 4), Decision::Pass, "the snapshot may be of the window left");
        // a new reading gives it back; an idle field keeps it (no re-read comes without a suggestion)
        g.publish(KeySnapshot { rewrite: true, valid_until: 350, ..KeySnapshot::default() });
        g.decide(up(SCAN_D), 5);
        assert_eq!(g.decide(ctrl_d, 10_000), Decision::Swallow(Some(Command::Rewrite)));
    }

    #[test]
    fn ctrl_d_after_a_possible_line_break_requests_a_fresh_source_check() {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite: true, rewrite_field: true, ..KeySnapshot::default() });
        let line_break = down(SCAN_ENTER, Mods { shift: true, ..NO_MODS });
        assert_eq!(g.decide(line_break, 1), Decision::Pass);
        assert_eq!(g.decide(down(0x1E, NO_MODS), 2), Decision::Pass);
        assert_eq!(g.decide(down(SCAN_D, CTRL), 3), Decision::Swallow(Some(Command::RecheckRewrite { key: Chord::new(SCAN_D, CTRL) })),
            "the confirmed source needs rechecking before returning Ctrl+D to its host");
    }

    #[test]
    fn ctrl_d_after_two_line_breaks_rechecks_the_source_until_focus_may_have_changed_elsewhere() {
        let mut g = KeyGate::default();
        let snapshot = KeySnapshot { rewrite: true, rewrite_field: true, ..KeySnapshot::default() };
        let line_break = down(SCAN_ENTER, Mods { shift: true, ..NO_MODS });
        let ctrl_d = down(SCAN_D, CTRL);
        g.publish(snapshot.clone());
        assert_eq!(g.decide(line_break, 1), Decision::Pass);
        assert_eq!(g.decide(up(SCAN_ENTER), 2), Decision::Pass);
        assert_eq!(g.decide(line_break, 3), Decision::Pass);
        assert_eq!(g.decide(ctrl_d, 4), Decision::Swallow(Some(Command::RecheckRewrite {
            key: Chord::new(SCAN_D, CTRL),
        })));

        g.decide(up(SCAN_D), 5);
        g.publish(snapshot);
        assert_eq!(g.decide(line_break, 6), Decision::Pass);
        assert_eq!(g.decide(down(SCAN_TAB, NO_MODS), 7), Decision::Pass);
        assert_eq!(g.decide(line_break, 8), Decision::Pass);
        assert_eq!(g.decide(ctrl_d, 9), Decision::Pass);
    }

    #[test]
    fn a_possible_line_break_does_not_override_unknown_or_previously_moved_focus() {
        for moving_first in [None, Some(down(SCAN_TAB, NO_MODS)), Some(down(0x26, CTRL))] {
            for supported in [false, true] {
                let mut g = KeyGate::default();
                g.publish(KeySnapshot { rewrite: supported, rewrite_field: supported, ..KeySnapshot::default() });
                if let Some(key) = moving_first { g.decide(key, 1); }
                g.decide(down(SCAN_ENTER, Mods { shift: true, ..NO_MODS }), 2);
                g.decide(down(0x1E, NO_MODS), 3);
                if !supported || moving_first.is_some() {
                    assert_eq!(g.decide(down(SCAN_D, CTRL), 4), Decision::Pass);
                }
            }
        }
    }

    #[test]
    fn a_passed_ctrl_d_says_why_once() {
        // Ctrl+D starts voice input in Claude, and the log has to say why it was passed
        let ctrl_d = down(SCAN_D, CTRL);
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite_field: true, rewrite_block: Some(RewritePass::NothingToRewrite), ..KeySnapshot::default() });
        assert_eq!(g.take_rewrite_pass(), None);
        assert_eq!(g.decide(ctrl_d, 1), Decision::Pass);
        assert_eq!(g.take_rewrite_pass(), Some(RewritePass::NothingToRewrite));
        assert_eq!(g.take_rewrite_pass(), None, "taken once");
        g.decide(up(SCAN_D), 2);
        assert_eq!(g.take_rewrite_pass(), None, "a release is not a press");
        assert_eq!(g.decide(ctrl_d, 3), Decision::Pass);
        assert_eq!(g.take_rewrite_pass(), Some(RewritePass::FocusMayMove),
            "the application's own Ctrl+D may have opened a window: the snapshot may be of another field");
        // a snapshot without a field (published by the hook on Alt+Tab, Win) names no reason of its own
        let mut g = KeyGate::default();
        g.publish(KeySnapshot::default());
        assert_eq!(g.decide(ctrl_d, 1), Decision::Pass);
        assert_eq!(g.take_rewrite_pass(), Some(RewritePass::NoField));
        // other keys and a taken Ctrl+D leave no reason
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite: true, rewrite_field: true, rewrite_block: None, ..KeySnapshot::default() });
        assert_eq!(g.decide(down(SCAN_D, NO_MODS), 1), Decision::Pass);
        assert_eq!(g.decide(down(SCAN_D, Mods { ctrl: true, shift: true, ..NO_MODS }), 2), Decision::Pass);
        assert_eq!(g.take_rewrite_pass(), None, "a letter and another chord on D are not the Rewrite key");
        g.publish(KeySnapshot { rewrite: true, rewrite_field: true, ..KeySnapshot::default() });
        assert_eq!(g.decide(ctrl_d, 3), Decision::Swallow(Some(Command::Rewrite)));
        assert_eq!(g.take_rewrite_pass(), None);
        // the key the user assigned to Rewrite is the one that is explained
        let alt_r = down(0x13, Mods { alt: true, ..NO_MODS });
        let mut g = KeyGate::default();
        let bindings = Bindings { rewrite: Some(Chord::new(0x13, Mods { alt: true, ..NO_MODS })), ..Bindings::default() };
        g.publish(KeySnapshot { bindings, rewrite_block: Some(RewritePass::Unreadable), ..KeySnapshot::default() });
        assert_eq!(g.decide(ctrl_d, 1), Decision::Pass);
        assert_eq!(g.take_rewrite_pass(), None, "Ctrl+D is no longer the Rewrite key");
        g.publish(KeySnapshot { bindings, rewrite_block: Some(RewritePass::Unreadable), ..KeySnapshot::default() });
        assert_eq!(g.decide(alt_r, 2), Decision::Pass);
        assert_eq!(g.take_rewrite_pass(), Some(RewritePass::Unreadable));
    }

    #[test]
    fn the_rewrite_key_needs_ctrl_or_alt_and_leaves_typing_editing_and_the_system_alone() {
        let alt = Mods { alt: true, ..NO_MODS };
        let shift = Mods { shift: true, ..NO_MODS };
        let ctrl_shift = Mods { ctrl: true, shift: true, ..NO_MODS };
        for ok in [
            Chord::new(SCAN_D, CTRL),               // the default
            Chord::new(0x13, CTRL_ALT),             // Ctrl+Alt+R
            Chord::new(0x13, ctrl_shift),           // Ctrl+Shift+R
            Chord::new(0x13, alt),                  // Alt+R
            Chord::new(0x2E, ctrl_shift),           // Ctrl+Shift+C is not copy
            Chord::new(0x58, NO_MODS),              // F12
            Chord::new(0x3B, shift),                // Shift+F1
            Chord::new(SCAN_SPACE, CTRL),           // Ctrl+Space
        ] {
            assert_eq!(rewrite_key_problem(ok), None, "{ok:?}");
        }
        for (bad, problem) in [
            (Chord::new(SCAN_D, NO_MODS), RewriteKeyProblem::NoModifier),
            (Chord::new(SCAN_D, shift), RewriteKeyProblem::NoModifier),
            (Chord::new(SCAN_ENTER, NO_MODS), RewriteKeyProblem::NoModifier),
            (Chord::new(SCAN_TAB, NO_MODS), RewriteKeyProblem::NoModifier),
            (Chord::new(SCAN_ESC, NO_MODS), RewriteKeyProblem::NoModifier),
            (Chord::new(SCAN_SPACE, NO_MODS), RewriteKeyProblem::NoModifier),
            (Chord::new(0xE04B, shift), RewriteKeyProblem::NoModifier),
            (Chord::new(SCAN_D, Mods { win: true, ..NO_MODS }), RewriteKeyProblem::Win),
            (Chord::new(SCAN_D, Mods { ctrl: true, win: true, ..NO_MODS }), RewriteKeyProblem::Win),
            (Chord::new(SCAN_TAB, alt), RewriteKeyProblem::System),
            (Chord::new(SCAN_ESC, alt), RewriteKeyProblem::System),
            (Chord::new(0x3E, alt), RewriteKeyProblem::System),
            (Chord::new(0xE053, CTRL_ALT), RewriteKeyProblem::System),
            (Chord::new(0x2E, CTRL), RewriteKeyProblem::Editing),
            (Chord::new(0x2F, CTRL), RewriteKeyProblem::Editing),
            (Chord::new(0x1E, CTRL), RewriteKeyProblem::Editing),
            (Chord::new(0x2C, CTRL), RewriteKeyProblem::Editing),
        ] {
            assert_eq!(rewrite_key_problem(bad), Some(problem), "{bad:?}");
        }
    }

    #[test]
    fn rewrite_pass_codes_are_distinct() {
        let codes: std::collections::HashSet<_> = RewritePass::ALL.iter().map(|r| r.code()).collect();
        assert_eq!(codes.len(), RewritePass::ALL.len());
    }

    #[test]
    fn ctrl_d_right_after_a_key_in_the_same_field_is_still_rewrite() {
        // Ctrl+A, then Ctrl+D before the field was read again; Ctrl+D went to the browser
        let ctrl_d = down(SCAN_D, CTRL);
        let in_field = [
            down(0x1E, CTRL),                                        // Ctrl+A
            down(0xE047, Mods { shift: true, ..NO_MODS }),           // Shift+Home
            down(0xE04B, Mods { ctrl: true, shift: true, ..NO_MODS }), // Ctrl+Shift+Left
            down(0x23, NO_MODS),                                     // a letter
            down(0x0E, NO_MODS),                                     // Backspace
            down(0x2F, CTRL),                                        // Ctrl+V
        ];
        for k in in_field {
            let mut g = KeyGate::default();
            g.publish(KeySnapshot { rewrite: true, rewrite_field: true, ..KeySnapshot::default() });
            assert_eq!(g.decide(k, 1), Decision::Pass);
            assert_eq!(g.decide(ctrl_d, 2), Decision::Swallow(Some(Command::Rewrite)), "{k:?}");
        }
        // nothing to rewrite by the snapshot (an empty line at the caret), then a selection or typing: Rewrite
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite_field: true, ..KeySnapshot::default() });
        assert_eq!(g.decide(ctrl_d, 1), Decision::Pass, "nothing to rewrite: Ctrl+D stays the application's");
        g.decide(up(SCAN_D), 2);
        assert_eq!(g.decide(ctrl_d, 3), Decision::Pass, "the application's Ctrl+D may have opened a window of its own");
        g.publish(KeySnapshot { rewrite_field: true, ..KeySnapshot::default() });
        g.decide(down(0x1E, CTRL), 3);
        assert_eq!(g.decide(ctrl_d, 4), Decision::Swallow(Some(Command::Rewrite)), "Ctrl+A selected something");
        // a field that does not allow Rewrite keeps Ctrl+D whatever was typed
        let mut g = KeyGate::default();
        g.publish(KeySnapshot::default());
        g.decide(down(0x1E, CTRL), 1);
        assert_eq!(g.decide(ctrl_d, 2), Decision::Pass);
        // keys that may move the focus hand Ctrl+D to the application until the next snapshot, typing after them too
        let moving = [
            down(SCAN_TAB, NO_MODS),
            down(SCAN_TAB, CTRL),
            down(SCAN_ENTER, NO_MODS),
            down(SCAN_ESC, NO_MODS),
            down(0x26, CTRL),                                        // Ctrl+L
            down(0x14, CTRL),                                        // Ctrl+T
            down(0x40, NO_MODS),                                     // F6
            down(0x1E, Mods { alt: true, ..NO_MODS }),               // Alt+A
            down(0x23, Mods { win: true, ..NO_MODS }),               // Win+H
        ];
        for k in moving {
            let mut g = KeyGate::default();
            g.publish(KeySnapshot { rewrite: true, rewrite_field: true, ..KeySnapshot::default() });
            assert_eq!(g.decide(k, 1), Decision::Pass);
            g.decide(down(0x23, NO_MODS), 2);
            assert_eq!(g.decide(ctrl_d, 3), Decision::Pass, "{k:?}");
        }
    }

    #[test]
    fn repeats_of_a_held_key_are_swallowed_without_commands() {
        let mut g = gate(0);
        assert!(matches!(g.decide(TAB, 1), Decision::Swallow(Some(_))));
        assert_eq!(g.decide(TAB, 2), Decision::Swallow(None), "autorepeat does not take more words");
        assert_eq!(g.decide(TAB, 3), Decision::Swallow(None));
        assert_eq!(g.decide(up(SCAN_TAB), 4), Decision::Swallow(None));
        assert!(matches!(g.decide(TAB, 5), Decision::Swallow(Some(Command::AcceptWord { from: 6, .. }))));
    }

    #[test]
    fn any_key_that_reaches_the_application_makes_the_suggestion_stale() {
        let mut g = gate(0);
        assert_eq!(g.decide(down(0x1E, NO_MODS), 1), Decision::Pass); // a letter
        assert_eq!(g.decide(TAB, 2), Decision::Pass, "the text may have changed: Tab goes to the application");
        assert_eq!(g.decide(ESC, 3), Decision::Pass, "Esc without a current suggestion goes to the application");
        // a new snapshot after the logic saw the field brings the keys back
        g.publish(snap(10));
        assert!(matches!(g.decide(TAB, 11), Decision::Swallow(Some(_))));
    }

    #[test]
    fn modifiers_and_own_input_change_nothing() {
        let mut g = gate(0);
        assert_eq!(g.decide(down(0x1D, NO_MODS), 1), Decision::Pass); // left Ctrl
        assert_eq!(g.decide(down(0x2A, NO_MODS), 1), Decision::Pass); // left Shift
        assert_eq!(g.decide(KeyEvent { scan: 0x1E, down: true, mods: NO_MODS, numpad: None, own: true }, 2), Decision::Pass);
        assert_eq!(g.decide(KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: true }, 2), Decision::Pass);
        assert!(matches!(g.decide(TAB, 3), Decision::Swallow(Some(_))), "own input and modifiers do not make it stale");
    }

    #[test]
    fn old_snapshot_lets_tab_through() {
        let mut g = gate(0);
        assert_eq!(g.decide(TAB, STALE_MS), Decision::Pass);
        let mut g = gate(0);
        assert!(matches!(g.decide(TAB, STALE_MS - 1), Decision::Swallow(Some(_))));
    }

    #[test]
    fn tab_with_modifiers_is_not_the_accept_key() {
        let mut g = gate(0);
        assert_eq!(g.decide(down(SCAN_TAB, Mods { shift: true, ..NO_MODS }), 1), Decision::Pass);
        let mut g = gate(0);
        assert_eq!(g.decide(down(SCAN_TAB, Mods { alt: true, ..NO_MODS }), 1), Decision::Pass, "Alt+Tab switches windows");
        let mut g = gate(0);
        assert_eq!(g.decide(down(SCAN_ABOVE_TAB, Mods { shift: true, ..NO_MODS }), 1), Decision::Pass, "Shift+ё types Ё");
    }

    #[test]
    fn esc_dismisses_only_when_the_mode_says_so() {
        let mut g = gate(0);
        assert_eq!(g.decide(ESC, 1), Decision::Swallow(Some(Command::Dismiss { lineage: 7 })));
        g.decide(up(SCAN_ESC), 1);
        assert_eq!(g.decide(TAB, 2), Decision::Pass, "«Esc, then Tab» sends an ordinary Tab");
        let mut s = snap(0);
        s.offered.as_mut().unwrap().esc = false;
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide(ESC, 1), Decision::Pass, "mode «leave Esc alone»");
    }

    #[test]
    fn tab_off_in_the_app_keeps_the_key_above_tab() {
        let mut s = snap(0);
        s.offered.as_mut().unwrap().words.clear();
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide(TAB, 1), Decision::Pass);
        assert_eq!(g.decide(ABOVE, 1), Decision::Pass, "the Tab that went through made the suggestion stale");
        let mut s = snap(0);
        s.offered.as_mut().unwrap().words.clear();
        g.publish(s);
        assert!(matches!(g.decide(ABOVE, 2), Decision::Swallow(Some(Command::AcceptAll { .. }))));
    }

    #[test]
    fn nothing_offered_means_nothing_swallowed() {
        // composing, unknown field state, no suggestion: the logic publishes no offer
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { valid_until: 1000, ..KeySnapshot::default() });
        for ev in [TAB, ABOVE, ESC, down(SCAN_D, CTRL), down(SCAN_ABOVE_TAB, CTRL)] {
            assert_eq!(g.decide(ev, 1), Decision::Pass, "{ev:?}");
            g.decide(KeyEvent { down: false, ..ev }, 1);
        }
    }

    #[test]
    fn rewrite_force_and_toggles_only_when_allowed() {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { rewrite: true, force: true, toggle_app: true, ..KeySnapshot::default() });
        assert_eq!(g.decide(down(SCAN_D, CTRL), 1), Decision::Swallow(Some(Command::Rewrite)));
        assert_eq!(g.decide(up(SCAN_D), 1), Decision::Swallow(None));
        assert_eq!(g.decide(down(SCAN_ABOVE_TAB, CTRL), 2), Decision::Swallow(Some(Command::Force)));
        g.decide(up(SCAN_ABOVE_TAB), 2);
        assert_eq!(g.decide(down(SCAN_ABOVE_TAB, CTRL_ALT), 3), Decision::Swallow(Some(Command::ToggleApp)));
        g.decide(up(SCAN_ABOVE_TAB), 3);
        assert_eq!(g.decide(down(SCAN_D, NO_MODS), 4), Decision::Pass, "plain d types d");
        let mut g = KeyGate::default();
        g.publish(KeySnapshot::default());
        assert_eq!(g.decide(down(SCAN_D, CTRL), 1), Decision::Pass, "Ctrl+D stays the application's when Rewrite is not confirmed");
        assert_eq!(g.decide(down(SCAN_ABOVE_TAB, CTRL), 1), Decision::Pass);
    }

    #[test]
    fn plain_tab_key_when_assigned() {
        let mut s = snap(0);
        s.bindings.plain_tab = Some(Chord::new(SCAN_TAB, Mods { ctrl: true, shift: true, ..NO_MODS }));
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide(down(SCAN_TAB, Mods { ctrl: true, shift: true, ..NO_MODS }), 1), Decision::Swallow(Some(Command::PlainTab)));
    }

    #[test]
    fn republished_snapshot_of_the_same_suggestion_does_not_give_words_twice() {
        let mut g = gate(0);
        assert!(matches!(g.decide(TAB, 1), Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 6, .. }))));
        g.decide(up(SCAN_TAB), 1);
        // the logic publishes again before it handled the command: same lineage, start still 0
        g.publish(snap(2));
        assert!(matches!(g.decide(TAB, 3), Decision::Swallow(Some(Command::AcceptWord { from: 6, to: 9, .. }))));
        g.decide(up(SCAN_TAB), 3);
        // a new suggestion starts over
        let mut s = snap(4);
        s.offered.as_mut().unwrap().lineage = 8;
        g.publish(s);
        assert!(matches!(g.decide(TAB, 5), Decision::Swallow(Some(Command::AcceptWord { lineage: 8, from: 0, .. }))));
    }

    fn swap_gate(now: u64, tab: bool, esc: bool) -> KeyGate {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { swap: Some(SwapOffer { lineage: 3, tab, esc }), valid_until: now + STALE_MS, ..KeySnapshot::default() });
        g
    }

    #[test]
    fn tab_and_the_key_above_tab_apply_a_swap_once() {
        let apply = |key| Decision::Swallow(Some(Command::ApplySwap { lineage: 3, key }));
        let mut g = swap_gate(0, true, true);
        assert_eq!(g.decide(TAB, 1), apply(Chord::new(SCAN_TAB, NO_MODS)));
        assert_eq!(g.decide(TAB, 2), Decision::Swallow(None), "autorepeat of the held Tab");
        assert_eq!(g.decide(up(SCAN_TAB), 3), Decision::Swallow(None));
        assert_eq!(g.decide(TAB, 4), Decision::Pass, "the text is being replaced: the next Tab is the application's");
        let mut g = swap_gate(0, true, true);
        assert_eq!(g.decide(ABOVE, 1), apply(Chord::new(SCAN_ABOVE_TAB, NO_MODS)));
        let mut g = swap_gate(0, false, true);
        assert_eq!(g.decide(TAB, 1), Decision::Pass, "Tab off in this app");
        let mut g = swap_gate(0, false, true);
        assert_eq!(g.decide(ABOVE, 1), apply(Chord::new(SCAN_ABOVE_TAB, NO_MODS)));
    }

    #[test]
    fn esc_dismisses_a_swap_unless_left_alone() {
        let mut g = swap_gate(0, true, true);
        assert_eq!(g.decide(ESC, 1), Decision::Swallow(Some(Command::DismissSwap { lineage: 3 })));
        g.decide(up(SCAN_ESC), 1);
        assert_eq!(g.decide(TAB, 2), Decision::Pass);
        let mut g = swap_gate(0, true, false);
        assert_eq!(g.decide(ESC, 1), Decision::Pass);
    }

    #[test]
    fn stale_or_old_swap_lets_keys_through() {
        let mut g = swap_gate(0, true, true);
        assert_eq!(g.decide(TAB, STALE_MS), Decision::Pass);
        let mut g = swap_gate(0, true, true);
        assert_eq!(g.decide(down(0x1E, NO_MODS), 1), Decision::Pass); // a letter reached the application
        assert_eq!(g.decide(TAB, 2), Decision::Pass);
        assert_eq!(g.decide(ESC, 3), Decision::Pass);
        let mut g = swap_gate(0, true, true);
        assert_eq!(g.decide(down(SCAN_TAB, Mods { shift: true, ..NO_MODS }), 1), Decision::Pass);
    }

    #[test]
    fn swap_is_checked_before_the_suggestion() {
        let mut s = snap(0);
        s.swap = Some(SwapOffer { lineage: 3, tab: true, esc: true });
        let mut g = KeyGate::default();
        g.publish(s);
        assert!(matches!(g.decide(TAB, 1), Decision::Swallow(Some(Command::ApplySwap { lineage: 3, .. }))));
    }

    fn list_gate(now: u64, count: u8) -> KeyGate {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { pick: Some(Pick { lineage: 4, count, esc: true, digits: true, places: 0 }), valid_until: now + STALE_MS, ..KeySnapshot::default() });
        g
    }

    #[test]
    fn top_row_digits_pick_from_a_visible_list() {
        assert_eq!((digit(0x02), digit(0x0A), digit(0x0B), digit(0x01), digit(0x0C)), (Some(1), Some(9), Some(10), None, None));
        let mut g = list_gate(0, 3);
        assert_eq!(g.decide(down(0x03, NO_MODS), 1), Decision::Swallow(Some(Command::Pick { lineage: 4, index: 1 })));
        assert_eq!(g.decide(down(0x03, NO_MODS), 2), Decision::Swallow(None), "autorepeat of the held digit");
        assert_eq!(g.decide(up(0x03), 3), Decision::Swallow(None));
        assert_eq!(g.decide(down(0x02, NO_MODS), 4), Decision::Pass, "the text is changing: the next digit is the application's");
        let mut g = list_gate(0, 3);
        assert_eq!(g.decide(down(0x02, NO_MODS), 1), Decision::Swallow(Some(Command::Pick { lineage: 4, index: 0 })));
        let mut g = list_gate(0, 3);
        assert_eq!(g.decide(down(0x04, NO_MODS), 1), Decision::Swallow(Some(Command::Pick { lineage: 4, index: 2 })));
        let mut g = list_gate(0, 3);
        assert_eq!(g.decide(down(0x05, NO_MODS), 1), Decision::Pass, "4 with three items goes to the application");
    }

    #[test]
    fn digits_with_modifiers_numpad_and_stale_lists_pass() {
        let mut g = list_gate(0, 5);
        assert_eq!(g.decide(down(0x03, Mods { shift: true, ..NO_MODS }), 1), Decision::Pass, "Shift+2 types @");
        let mut g = list_gate(0, 5);
        assert_eq!(g.decide(down(0x03, CTRL), 1), Decision::Pass);
        let mut g = list_gate(0, 5);
        for numpad in [0x4F, 0x50, 0x51, 0x4B, 0x52] {
            assert_eq!(g.decide(down(numpad, NO_MODS), 1), Decision::Pass, "numpad {numpad:#x}");
        }
        let mut g = list_gate(0, 5);
        assert_eq!(g.decide(down(0x02, NO_MODS), STALE_MS), Decision::Pass, "old snapshot");
        let mut g = list_gate(0, 5);
        assert_eq!(g.decide(down(0x1E, NO_MODS), 1), Decision::Pass); // a letter reached the application
        assert_eq!(g.decide(down(0x02, NO_MODS), 2), Decision::Pass);
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { valid_until: 1000, ..KeySnapshot::default() });
        assert_eq!(g.decide(down(0x02, NO_MODS), 1), Decision::Pass, "no list");
    }

    /// Num Lock on: the hook reports the keypad digit, and it picks like the top row. Num Lock off: the
    /// same scan code is an arrow and goes to the application.
    #[test]
    fn numpad_digit_picks_only_when_reported() {
        let mut g = list_gate(0, 4);
        let two = KeyEvent { numpad: Some(2), ..down(0x50, NO_MODS) };
        assert_eq!(g.decide(two, 1), Decision::Swallow(Some(Command::Pick { lineage: 4, index: 1 })));
        assert_eq!(g.decide(up(0x50), 2), Decision::Swallow(None), "its release by the scan code");
        let mut g = list_gate(0, 4);
        assert_eq!(g.decide(down(0x50, NO_MODS), 1), Decision::Pass, "Num Lock off: the down arrow");
        let mut g = list_gate(0, 4);
        assert_eq!(g.decide(KeyEvent { numpad: Some(5), ..down(0x4C, NO_MODS) }, 1), Decision::Pass, "5 with four items");
        let mut g = list_gate(0, 4);
        assert_eq!(g.decide(KeyEvent { numpad: Some(2), ..down(0x50, CTRL) }, 1), Decision::Pass, "with a modifier");
    }

    #[test]
    fn without_digits_the_list_still_closes_by_esc() {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { pick: Some(Pick { lineage: 4, count: 2, esc: true, digits: false, places: 0 }), valid_until: STALE_MS, ..KeySnapshot::default() });
        assert_eq!(g.decide(ESC, 1), Decision::Swallow(Some(Command::CloseList { lineage: 4 })));
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { pick: Some(Pick { lineage: 4, count: 2, esc: true, digits: false, places: 0 }), valid_until: STALE_MS, ..KeySnapshot::default() });
        assert_eq!(g.decide(down(0x02, NO_MODS), 1), Decision::Pass, "1 is the application's");
    }

    /// The suggestion strip: places 0, 2 and 4 filled, shown as 1, 2, 3. `1` chooses the first shown
    /// place (row 0; the top-row key and the keypad `1` with Num Lock), `2` and `3` the next; `0` and `4`–`9` type
    /// themselves.
    fn strip_gate(snapshot: KeySnapshot) -> KeyGate {
        let mut g = KeyGate::default();
        let pick = Pick { lineage: 9, count: 0, esc: true, digits: true, places: 0b10101 };
        g.publish(KeySnapshot { pick: Some(pick), valid_until: STALE_MS, ..snapshot });
        g
    }

    #[test]
    fn the_strip_takes_the_digits_of_its_filled_places_and_esc_first() {
        for (scan, row) in [(0x02, 0), (0x03, 1), (0x04, 2)] {
            let mut g = strip_gate(KeySnapshot::default());
            assert_eq!(g.decide(down(scan, NO_MODS), 1), Decision::Swallow(Some(Command::Pick { lineage: 9, index: row })), "{scan:#x}");
        }
        let mut g = strip_gate(KeySnapshot::default());
        assert_eq!(g.decide(KeyEvent { numpad: Some(1), ..down(0x4F, NO_MODS) }, 1), Decision::Swallow(Some(Command::Pick { lineage: 9, index: 0 })), "keypad 1");
        for scan in [0x0B, 0x05, 0x06, 0x0A] {
            let mut g = strip_gate(KeySnapshot::default());
            assert_eq!(g.decide(down(scan, NO_MODS), 1), Decision::Pass, "0 or past the last place: {scan:#x}");
        }
        let mut g = strip_gate(KeySnapshot::default());
        assert_eq!(g.decide(KeyEvent { numpad: Some(10), ..down(0x52, NO_MODS) }, 1), Decision::Pass, "keypad 0");
        // Esc closes the strip even over a suggestion or a typo fix; the next Esc is theirs
        let mut g = strip_gate(snap(0));
        assert_eq!(g.decide(ESC, 1), Decision::Swallow(Some(Command::CloseList { lineage: 9 })));
        let mut with_fix = KeySnapshot::default();
        with_fix.swap = Some(SwapOffer { lineage: 3, tab: true, esc: true });
        let mut g = strip_gate(with_fix);
        assert_eq!(g.decide(ESC, 1), Decision::Swallow(Some(Command::CloseList { lineage: 9 })));
        let mut g = strip_gate(snap(0));
        assert!(matches!(g.decide(TAB, 1), Decision::Swallow(Some(Command::AcceptWord { lineage: 7, .. }))), "Tab is the suggestion's");
        // without digits: the digits type, Esc still closes
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { pick: Some(Pick { lineage: 9, count: 0, esc: true, digits: false, places: 0b10101 }), valid_until: STALE_MS, ..KeySnapshot::default() });
        let snapshot = g.snapshot().clone();
        assert_eq!(g.decide(down(0x03, NO_MODS), 1), Decision::Pass);
        let mut g = KeyGate::default();
        g.publish(snapshot);
        assert_eq!(g.decide(ESC, 2), Decision::Swallow(Some(Command::CloseList { lineage: 9 })));
    }

    #[test]
    fn esc_closes_a_list_only_without_a_suggestion() {
        let mut g = list_gate(0, 2);
        assert_eq!(g.decide(ESC, 1), Decision::Swallow(Some(Command::CloseList { lineage: 4 })));
        assert_eq!(g.decide(up(SCAN_ESC), 1), Decision::Swallow(None));
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { pick: Some(Pick { lineage: 4, count: 2, esc: false, digits: true, places: 0 }), valid_until: STALE_MS, ..KeySnapshot::default() });
        assert_eq!(g.decide(ESC, 1), Decision::Pass, "mode «leave Esc alone»");
        let mut s = snap(0);
        s.pick = Some(Pick { lineage: 4, count: 2, esc: true, digits: true, places: 0 });
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide(ESC, 1), Decision::Swallow(Some(Command::Dismiss { lineage: 7 })), "the suggestion goes, the list with it");
        let mut s = snap(0);
        s.pick = Some(Pick { lineage: 4, count: 2, esc: true, digits: true, places: 0 });
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide(down(0x02, NO_MODS), 1), Decision::Swallow(Some(Command::Pick { lineage: 4, index: 0 })), "digits next to a suggestion");
    }

    #[test]
    fn keys_that_show_lists_only_when_the_snapshot_carries_them() {
        let alts = Chord::new(0x1E, CTRL_ALT);
        let syn = Chord::new(0x1F, CTRL_ALT);
        let mut g = KeyGate::default();
        g.publish(KeySnapshot::default());
        assert_eq!(g.decide(down(0x1E, CTRL_ALT), 1), Decision::Pass);
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { alternatives_key: Some(alts), synonyms_key: Some(syn), ..KeySnapshot::default() });
        assert_eq!(g.decide(down(0x1E, CTRL_ALT), 1), Decision::Swallow(Some(Command::ShowAlternatives)));
        g.decide(up(0x1E), 1);
        assert_eq!(g.decide(down(0x1F, CTRL_ALT), 2), Decision::Swallow(Some(Command::ShowSynonyms)));
        assert_eq!(g.decide(down(0x1E, NO_MODS), 3), Decision::Pass, "the plain letter types");
    }

    #[test]
    fn default_keys_are_the_documented_ones() {
        let b = Bindings::default();
        assert_eq!(b.accept_word, Some(Chord::new(SCAN_TAB, NO_MODS)));
        assert_eq!(b.accept_all, Some(Chord::new(SCAN_ABOVE_TAB, NO_MODS)));
        assert_eq!(b.dismiss, Some(Chord::new(SCAN_ESC, NO_MODS)));
        assert_eq!(b.force, Some(Chord::new(SCAN_ABOVE_TAB, CTRL)));
        assert_eq!(b.toggle_app, Some(Chord::new(SCAN_ABOVE_TAB, CTRL_ALT)));
        assert_eq!(b.toggle_global, None);
        assert_eq!(b.plain_tab, None);
        assert_eq!(b.rewrite, Some(Chord::new(SCAN_D, CTRL)));
    }

    // --- a quick second Space ---

    const SPACE: KeyEvent = KeyEvent { scan: SCAN_SPACE, down: true, mods: NO_MODS, numpad: None, own: false };
    const DOUBLE: Decision = Decision::Swallow(Some(Command::DoubleSpace { key: Chord { scan: SCAN_SPACE, mods: NO_MODS } }));

    fn space_gate() -> KeyGate {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { double_space: true, ..KeySnapshot::default() });
        g
    }
    /// A press and its release at `at`.
    fn tap(g: &mut KeyGate, ev: KeyEvent, at: u64) -> Decision {
        let d = g.decide(ev, at);
        g.decide(KeyEvent { down: false, ..ev }, at + 5);
        d
    }

    #[test]
    fn a_second_space_within_the_window_is_taken_once() {
        let mut g = space_gate();
        assert_eq!(tap(&mut g, down(0x1E, NO_MODS), 0), Decision::Pass);
        assert_eq!(tap(&mut g, SPACE, 100), Decision::Pass);
        assert_eq!(tap(&mut g, SPACE, 300), DOUBLE, "200 ms after the first");
        assert_eq!(tap(&mut g, SPACE, 400), Decision::Pass, "the third Space is a plain one");
        assert_eq!(tap(&mut g, SPACE, 500), DOUBLE, "a fourth after a plain third: the logic sees no word before it");
        let mut g = space_gate();
        assert_eq!(tap(&mut g, SPACE, 0), Decision::Pass);
        assert_eq!(tap(&mut g, SPACE, DOUBLE_SPACE_MS), DOUBLE, "the window's edge");
    }

    #[test]
    fn a_slow_second_space_or_a_key_in_between_passes() {
        let mut g = space_gate();
        assert_eq!(tap(&mut g, SPACE, 0), Decision::Pass);
        assert_eq!(tap(&mut g, SPACE, DOUBLE_SPACE_MS + 1), Decision::Pass, "a pause longer than the window");
        let mut g = space_gate();
        tap(&mut g, SPACE, 0);
        assert_eq!(tap(&mut g, down(0x1E, NO_MODS), 50), Decision::Pass);
        assert_eq!(tap(&mut g, SPACE, 100), Decision::Pass, "a letter between the spaces");
        let mut g = space_gate();
        tap(&mut g, SPACE, 0);
        tap(&mut g, down(0x0E, NO_MODS), 50);
        assert_eq!(tap(&mut g, SPACE, 100), Decision::Pass, "Backspace between the spaces");
        let mut g = space_gate();
        tap(&mut g, SPACE, 0);
        assert_eq!(tap(&mut g, down(SCAN_SPACE, Mods { shift: true, ..NO_MODS }), 100), Decision::Pass, "Shift+Space");
        let mut g = space_gate();
        tap(&mut g, down(SCAN_SPACE, CTRL), 0);
        assert_eq!(tap(&mut g, SPACE, 100), Decision::Pass, "Ctrl+Space is not a first space");
        let mut g = space_gate();
        tap(&mut g, SPACE, 0);
        assert_eq!(tap(&mut g, KeyEvent { own: true, ..SPACE }, 50), Decision::Pass, "WritePilot's own key");
        assert_eq!(tap(&mut g, SPACE, 100), DOUBLE, "its own keys do not break the pair");
    }

    #[test]
    fn a_held_space_repeats_without_a_period() {
        let mut g = space_gate();
        assert_eq!(g.decide(SPACE, 0), Decision::Pass);
        assert_eq!(g.decide(SPACE, 500), Decision::Pass, "the first auto-repeat");
        assert_eq!(g.decide(SPACE, 533), Decision::Pass);
        g.decide(up(SCAN_SPACE), 600);
        assert_eq!(tap(&mut g, SPACE, 700), Decision::Pass, "the key before was a repeat, not a press");
    }

    #[test]
    fn no_second_space_is_taken_where_the_snapshot_forbids_it() {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot::default());
        tap(&mut g, SPACE, 0);
        assert_eq!(tap(&mut g, SPACE, 100), Decision::Pass, "setting off, password, unreadable field, Rewrite open");
        let mut g = space_gate();
        tap(&mut g, SPACE, 0);
        tap(&mut g, down(0x0F, Mods { alt: true, ..NO_MODS }), 30);
        assert_eq!(tap(&mut g, SPACE, 60), Decision::Pass, "a key that may have moved the focus");
    }

    #[test]
    fn a_taken_second_space_holds_its_release_and_ends_the_snapshot_suggestion() {
        let mut g = space_gate();
        assert_eq!(tap(&mut g, SPACE, 0), Decision::Pass);
        // the field was read after the first Space and a suggestion is on screen
        let mut s = snap(40);
        s.double_space = true;
        g.publish(s);
        assert_eq!(g.decide(SPACE, 50), DOUBLE);
        assert_eq!(g.decide(up(SCAN_SPACE), 60), Decision::Swallow(None));
        assert_eq!(g.decide(TAB, 70), Decision::Pass, "the field changed: Tab no longer takes the suggestion of the snapshot");
    }

    // --- Tab right after typing waits for the suggestion ---

    const LETTER_A: KeyEvent = KeyEvent { scan: 0x1E, down: true, mods: NO_MODS, numpad: None, own: false };
    const AWAIT: Decision = Decision::Swallow(Some(Command::AwaitHint { key: Chord { scan: SCAN_TAB, mods: NO_MODS } }));

    /// A field where suggestions can come, nothing offered yet.
    fn awaiting(pending: bool, now: u64) -> KeyGate {
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { await_hint: true, hint_pending: pending, valid_until: now + STALE_MS, ..KeySnapshot::default() });
        g
    }

    #[test]
    fn tab_just_after_a_typed_letter_waits_for_the_suggestion_and_its_release_stays_with_it() {
        let mut g = awaiting(false, 0);
        assert_eq!(tap(&mut g, LETTER_A, 10), Decision::Pass, "the letter types");
        assert_eq!(g.decide(TAB, 45), AWAIT, "35 ms after the letter, before the field was read again");
        assert_eq!(g.decide(up(SCAN_TAB), 60), Decision::Swallow(None), "its release goes with it");
    }

    #[test]
    fn tab_waits_while_the_suggestion_is_still_asked_for_or_has_no_whole_word_yet() {
        let mut g = awaiting(true, 0);
        assert_eq!(g.decide(TAB, 100), AWAIT, "the field was read, the model is answering");
        // a growing hint whose confirmed part holds no whole word (the bound stays at its start): the word is coming
        let mut s = snap(0);
        s.await_hint = true;
        s.hint_pending = true;
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide_with_visibility(TAB, 1, shown_up_to(0)), AWAIT);
    }

    #[test]
    fn tab_goes_to_the_application_when_no_suggestion_is_expected() {
        let mut g = awaiting(false, 0);
        assert_eq!(g.decide(TAB, 100), Decision::Pass, "nothing typed since the reading, nothing asked for: navigation");
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { valid_until: STALE_MS, ..KeySnapshot::default() });
        assert_eq!(tap(&mut g, LETTER_A, 10), Decision::Pass);
        assert_eq!(g.decide(TAB, 45), Decision::Pass, "a field without suggestions (excluded app, Tab off, password)");
        let mut g = awaiting(false, 0);
        assert_eq!(tap(&mut g, LETTER_A, 10), Decision::Pass);
        assert_eq!(g.decide(TAB, 10 + AWAIT_AFTER_EDIT_MS + 1), Decision::Pass, "the typing was too long ago");
        let mut g = awaiting(true, 0);
        assert_eq!(g.decide(TAB, STALE_MS), Decision::Pass, "the snapshot ran out");
    }

    #[test]
    fn tab_after_a_key_that_may_move_the_focus_is_the_applications() {
        for (key, what) in [(down(SCAN_ENTER, NO_MODS), "Enter"), (down(SCAN_TAB, NO_MODS), "an earlier Tab that went"),
            (down(0x14, Mods { alt: true, ..NO_MODS }), "Alt+T")] {
            let mut g = awaiting(true, 0);
            g.snap.await_hint = true;
            assert_eq!(tap(&mut g, LETTER_A, 10), Decision::Pass);
            g.snap.hint_pending = false;
            g.snap.await_hint = key.scan != SCAN_TAB;
            assert_eq!(tap(&mut g, key, 20), Decision::Pass, "{what}");
            g.snap.await_hint = true;
            assert_eq!(g.decide(TAB, 30), Decision::Pass, "{what}: the focus may be elsewhere");
        }
    }

    #[test]
    fn a_visible_typo_fix_takes_tab_before_any_wait_and_the_strip_keeps_its_keys() {
        // the fix of the word under the caret is Tab's; a wait for the suggestion never comes first
        // (a fix of a snapshot older than the last typed key is not applied by the gate: such a Tab waits, and the logic
        // applies the fix once the reading shows it — a runtime test)
        let mut g = KeyGate::default();
        g.publish(KeySnapshot { await_hint: false, hint_pending: false, valid_until: STALE_MS,
            swap: Some(SwapOffer { lineage: 3, tab: true, esc: true }), ..KeySnapshot::default() });
        assert_eq!(g.decide(TAB, 40), Decision::Swallow(Some(Command::ApplySwap { lineage: 3, key: Chord::new(SCAN_TAB, NO_MODS) })));
        // the strip's digits and Esc stay the strip's while a suggestion is awaited
        let mut s = KeySnapshot { await_hint: true, hint_pending: true, valid_until: STALE_MS, ..KeySnapshot::default() };
        s.pick = Some(Pick { lineage: 5, count: 0, esc: true, digits: true, places: 0b101 });
        let mut g = KeyGate::default();
        g.publish(s.clone());
        assert_eq!(g.decide(down(0x02, NO_MODS), 1), Decision::Swallow(Some(Command::Pick { lineage: 5, index: 0 })), "1 chooses the first shown place");
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide(ESC, 2), Decision::Swallow(Some(Command::CloseList { lineage: 5 })));
    }

    #[test]
    fn a_waiting_tab_given_back_lets_its_auto_repeats_through() {
        let mut g = awaiting(true, 0);
        assert_eq!(g.decide(TAB, 1), AWAIT);
        assert_eq!(g.decide(TAB, 500), Decision::Swallow(None), "a repeat of the held press stays with it");
        g.forget_held(SCAN_TAB);
        g.publish(KeySnapshot::default());
        assert_eq!(g.decide(TAB, 530), Decision::Pass, "given back: the next repeat types like any held key");
    }

    #[test]
    fn a_suggestion_with_a_word_to_take_is_taken_as_before() {
        let mut s = snap(0);
        s.await_hint = true;
        let mut g = KeyGate::default();
        g.publish(s);
        assert_eq!(g.decide(TAB, 1), Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 6, space: false })));
    }
}
