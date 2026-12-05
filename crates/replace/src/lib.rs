//! Safe text capture and replacement used by Rewrite. Pure range and confirmation logic is
//! available on every platform; field access and mutation are implemented only on Windows.

#[cfg(windows)]
mod windows_impl;
pub mod preview;
#[cfg(windows)]
mod preview_process;

/// Closed, text-free breadcrumbs for native failures. Observers run during normal
/// execution, never from a Windows exception handler.
#[derive(Clone, Copy, Debug)]
#[repr(u8)]
pub enum NativeEditStage {
    Idle = 0,
    Capture = 1,
    AcceptancePreflight = 2,
    Snapshot = 3,
    Clipboard = 4,
    Commit = 5,
    Readback = 6,
    RestoreClipboard = 7,
    Rewrite = 8,
}

static NATIVE_OBSERVER: std::sync::OnceLock<fn(NativeEditStage)> = std::sync::OnceLock::new();

pub fn observe_native_edits(observer: fn(NativeEditStage)) {
    let _ = NATIVE_OBSERVER.set(observer);
}

#[cfg(windows)]
fn native_stage(stage: NativeEditStage) {
    if let Some(observer) = NATIVE_OBSERVER.get() { observer(stage); }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub target: writepilot_field::Target,
    pub selected: String,
    pub before: String,
    pub after: String,
    pub document_fingerprint: u64,
    pub document_utf16_len: usize,
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub multiline: bool,
    /// Present only when Rewrite selected its source from a collapsed caret.
    pub original_caret_utf16: Option<usize>,
}

impl Capture {
    /// Only an unchanged selection made by Rewrite can be collapsed on cancellation.
    pub fn caret_to_restore(&self, current: &Self) -> Option<usize> {
        self.original_caret_utf16.filter(|_| {
            !self.target.element_id.is_empty()
                && !self.selected.is_empty()
                && self.matches_selection(current)
        })
    }

    fn matches_selection(&self, current: &Self) -> bool {
        self.target == current.target
            && self.start_utf16 == current.start_utf16
            && self.end_utf16 == current.end_utf16
            && self.selected == current.selected
            && self.before == current.before
            && self.after == current.after
            && self.document_fingerprint == current.document_fingerprint
            && self.document_utf16_len == current.document_utf16_len
    }

    /// Decides whether Enter may replace the captured source.
    /// `current` is the live field read just now and `current_document` is its whole text.
    /// A click into the editor only moves the selection: if the editor, the whole document
    /// and the captured piece at its captured UTF-16 offsets are the same, the captured range
    /// may be selected again and replaced. Any other difference keeps the safe refusal.
    pub fn source_state(&self, current: &Self, current_document: &str) -> SourceState {
        if self.matches_selection(current) {
            return SourceState::Selected;
        }
        let before_units = self.before.encode_utf16().count();
        let selected_units = self.selected.encode_utf16().count();
        let unchanged = self.target == current.target
            && !self.target.element_id.is_empty()
            && !self.selected.is_empty()
            && self.start_utf16 == before_units
            && self.end_utf16 == before_units + selected_units
            && current_document.len() == self.before.len() + self.selected.len() + self.after.len()
            && current_document.starts_with(self.before.as_str())
            && current_document.ends_with(self.after.as_str())
            && current_document[self.before.len()..].starts_with(self.selected.as_str())
            && current_document.encode_utf16().count() == self.document_utf16_len
            && fingerprint(current_document) == self.document_fingerprint
            && current.document_fingerprint == self.document_fingerprint
            && current.document_utf16_len == self.document_utf16_len;
        if unchanged { SourceState::Reselect } else { SourceState::Changed }
    }
}

/// How the live field relates to the captured Rewrite source when Enter accepts a variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    /// The captured range is still selected in the unchanged document.
    Selected,
    /// Only the selection moved (for example a click into the editor while the Rewrite
    /// window was open); the editor, the document and the captured piece are unchanged.
    /// The captured range must be selected again and confirmed before replacing it.
    Reselect,
    /// The editor, the document or the captured piece changed: refuse as `TargetChanged`.
    Changed,
}

#[cfg(test)]
mod source_state_tests {
    use super::*;

    const DOCUMENT: &str = "First line.\r\nSecond 🙂 one. Third.";

    fn target() -> writepilot_field::Target {
        writepilot_field::Target { foreground: 1, focus: 2, pid: 3, element: 4, element_id: vec![5, 6] }
    }

    fn snapshot(document: &str, start: usize, end: usize) -> Capture {
        let units: Vec<u16> = document.encode_utf16().collect();
        let text = |a: usize, b: usize| String::from_utf16(&units[a..b]).unwrap();
        Capture {
            target: target(),
            selected: text(start, end),
            before: text(0, start),
            after: text(end, units.len()),
            document_fingerprint: fingerprint(document),
            document_utf16_len: units.len(),
            start_utf16: start,
            end_utf16: end,
            multiline: document.contains('\n'),
            original_caret_utf16: None,
        }
    }

    // "Second 🙂 one." — the emoji is two UTF-16 units, so offsets differ from chars.
    fn captured() -> Capture { snapshot(DOCUMENT, 13, 28) }

    #[test]
    fn the_captured_selection_still_in_place_is_selected() {
        let capture = captured();
        assert_eq!(capture.selected, "Second 🙂 one. ");
        assert_eq!(capture.source_state(&capture.clone(), DOCUMENT), SourceState::Selected);
    }

    #[test]
    fn a_click_into_the_unchanged_document_allows_reselecting_the_captured_range() {
        let capture = captured();
        for (start, end) in [(3, 3), (0, 0), (34, 34), (20, 20), (0, 5), (13, 20)] {
            let clicked = snapshot(DOCUMENT, start, end);
            assert_eq!(capture.source_state(&clicked, DOCUMENT), SourceState::Reselect, "{start}..{end}");
        }
    }

    #[test]
    fn an_edit_anywhere_in_the_document_keeps_the_refusal() {
        let capture = captured();
        for document in [
            "First line!\r\nSecond 🙂 one. Third.",
            "First line.\r\nSecond 🙂 one. Third!",
            "First line.\r\nSecond 🙂 onx. Third.",
            "First line.\r\nSecond 🙂 one. Third.x",
            "First line.\nSecond 🙂 one. Third.",
            "",
        ] {
            let units = document.encode_utf16().count();
            let clicked = snapshot(document, units.min(3), units.min(3));
            assert_eq!(capture.source_state(&clicked, document), SourceState::Changed, "{document:?}");
        }
    }

    #[test]
    fn the_same_text_shifted_in_the_document_is_a_change() {
        // Same length and the same characters, but the captured piece moved: offsets decide.
        let capture = captured();
        let moved = "Second 🙂 one. First line.\r\nThird.";
        let clicked = snapshot(moved, 0, 0);
        assert_eq!(capture.source_state(&clicked, moved), SourceState::Changed);
    }

    #[test]
    fn another_editor_with_the_same_text_is_a_change() {
        let capture = captured();
        for change in [
            |t: &mut writepilot_field::Target| t.element_id = vec![5, 7],
            |t: &mut writepilot_field::Target| t.focus = 9,
            |t: &mut writepilot_field::Target| t.foreground = 9,
            |t: &mut writepilot_field::Target| t.pid = 9,
        ] {
            let mut clicked = snapshot(DOCUMENT, 3, 3);
            change(&mut clicked.target);
            assert_eq!(capture.source_state(&clicked, DOCUMENT), SourceState::Changed);
        }
    }

    #[test]
    fn a_capture_without_a_runtime_id_or_text_is_never_reselected() {
        let mut no_id = captured();
        no_id.target.element_id.clear();
        let mut clicked = snapshot(DOCUMENT, 3, 3);
        clicked.target.element_id.clear();
        assert_eq!(no_id.source_state(&clicked, DOCUMENT), SourceState::Changed);

        let empty = snapshot(DOCUMENT, 13, 13);
        assert_eq!(empty.source_state(&snapshot(DOCUMENT, 3, 3), DOCUMENT), SourceState::Changed);
    }

    #[test]
    fn inconsistent_capture_offsets_are_a_change() {
        let mut capture = captured();
        capture.start_utf16 += 1;
        capture.end_utf16 += 1;
        assert_eq!(capture.source_state(&snapshot(DOCUMENT, 3, 3), DOCUMENT), SourceState::Changed);
    }

    #[test]
    fn a_live_snapshot_of_another_document_is_a_change_even_if_the_text_argument_matches() {
        let capture = captured();
        let other = snapshot("Other text entirely, same nothing.", 3, 3);
        assert_eq!(capture.source_state(&other, DOCUMENT), SourceState::Changed);
    }
}

#[cfg(test)]
mod caret_restore_tests {
    use super::*;

    fn automatic_selection() -> Capture {
        Capture {
            target: writepilot_field::Target {
                foreground: 1,
                focus: 2,
                pid: 3,
                element: 4,
                element_id: vec![5, 6],
            },
            selected: "a🙂b".into(),
            before: "First\r\n".into(),
            after: "\r\nLast".into(),
            document_fingerprint: 42,
            document_utf16_len: 17,
            start_utf16: 7,
            end_utf16: 11,
            multiline: true,
            original_caret_utf16: Some(10),
        }
    }

    #[test]
    fn cancellation_restores_the_original_utf16_caret_inside_the_selection() {
        let capture = automatic_selection();
        let current = Capture { original_caret_utf16: None, ..capture.clone() };
        assert_eq!(capture.caret_to_restore(&current), Some(10));
    }

    #[test]
    fn cancellation_leaves_a_user_selection_alone() {
        let capture = Capture { original_caret_utf16: None, ..automatic_selection() };
        assert_eq!(capture.caret_to_restore(&capture), None);
    }

    #[test]
    fn cancellation_restores_a_caret_after_the_selected_sentence() {
        let capture = Capture { original_caret_utf16: Some(13), ..automatic_selection() };
        let current = Capture { original_caret_utf16: None, ..capture.clone() };
        assert_eq!(capture.caret_to_restore(&current), Some(13));
    }

    #[test]
    fn cancellation_leaves_a_different_element_alone_even_with_the_same_window_and_text() {
        let capture = automatic_selection();
        let mut current = capture.clone();
        current.target.element_id = vec![5, 7];
        assert_eq!(capture.caret_to_restore(&current), None);
    }

    #[test]
    fn cancellation_leaves_a_changed_selection_or_document_alone() {
        let capture = automatic_selection();
        let moved = Capture { start_utf16: 8, ..capture.clone() };
        let collapsed = Capture { end_utf16: 7, selected: String::new(), ..capture.clone() };
        let edited_selection = Capture { selected: "x🙂b".into(), ..capture.clone() };
        let edited_before = Capture { before: "Other\r\n".into(), ..capture.clone() };
        let edited_after = Capture { after: "\r\nNext".into(), ..capture.clone() };
        for current in [moved, collapsed, edited_selection, edited_before, edited_after] {
            assert_eq!(capture.caret_to_restore(&current), None);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    UnsupportedPlatform,
    FieldUnavailable(String),
    TargetChanged(String),
    UnverifiableMultiline,
    UnsupportedReplacement(String),
    InputFailed(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                f.write_str("field replacement is available only on Windows")
            }
            Self::FieldUnavailable(reason)
            | Self::TargetChanged(reason)
            | Self::UnsupportedReplacement(reason)
            | Self::InputFailed(reason) => f.write_str(reason),
            Self::UnverifiableMultiline => {
                f.write_str("the multiline replacement could not be verified safely")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Replaced(Confirmation),
    Refused(Refusal),
    NotConfirmed(Confirmation),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmation {
    Replaced,
    PartiallyReplaced { inserted: String, document: String },
    NotReplaced { reason: String, variant_left_in_clipboard: bool },
}

/// UIA Select may return before a renderer publishes its new selection. Never accept
/// the old collapsed caret as a capture, and never repeat Select while waiting.
#[cfg(any(windows, test))]
fn wait_for_selection<T>(
    mut read: impl FnMut() -> Result<Option<T>, Refusal>,
    mut wait: impl FnMut() -> bool,
) -> Result<T, Refusal> {
    loop {
        if let Some(value) = read()? { return Ok(value); }
        if !wait() {
            return Err(Refusal::FieldUnavailable("the requested selection was not confirmed".into()));
        }
    }
}

#[cfg(any(windows, test))]
fn selection_readback_ready(document: &str, initial: (usize, usize), expected: (usize, usize),
    current_document: &str, current: (usize, usize)) -> Result<bool, Refusal> {
    if document != current_document {
        return Err(Refusal::TargetChanged("the document changed while selecting the rewrite range".into()));
    }
    if current == expected { return Ok(true); }
    if current == initial { return Ok(false); }
    Err(Refusal::TargetChanged("the selection changed while selecting the rewrite range".into()))
}

#[cfg(test)]
mod selection_readback_tests {
    use super::*;
    #[test]
    fn delayed_renderer_selection_is_confirmed_instead_of_capturing_empty_text() {
        let mut reads = [(7,7),(7,7),(0,7)].into_iter();
        let mut waits = 0;
        let result = wait_for_selection(|| {
            let current = reads.next().unwrap();
            Ok(selection_readback_ready("example",(7,7),(0,7),"example",current)?.then_some(current))
        }, || { waits += 1; waits <= 3 });
        assert_eq!(result.unwrap(), (0,7));
        assert_eq!(waits,2);
    }
    #[test]
    fn changed_text_selection_focus_or_provider_failure_is_not_retried() {
        assert!(selection_readback_ready("example",(7,7),(0,7),"examples",(0,7)).is_err());
        assert!(selection_readback_ready("example",(7,7),(0,7),"example",(2,5)).is_err());
        assert!(selection_readback_ready("example",(7,7),(0,7),"example",(3,3)).is_err());
        let result:Result<(),_>=wait_for_selection(||Err(Refusal::TargetChanged("focus changed".into())),||panic!("must not wait"));
        assert!(matches!(result,Err(Refusal::TargetChanged(_))));
    }
    #[test]
    fn never_published_selection_times_out_without_an_empty_capture() {
        let mut reads=0;let mut waits=0;
        let result:Result<(),_>=wait_for_selection(|| { reads+=1;Ok(None) },|| {waits+=1;waits<3});
        assert!(matches!(result,Err(Refusal::FieldUnavailable(_))));
        assert_eq!(reads,3);
    }

    #[test]
    fn asynchronous_caret_restore_waits_only_for_the_unchanged_owned_span() {
        assert_eq!(selection_readback_ready("example", (1, 6), (4, 4), "example", (1, 6)), Ok(false));
        assert_eq!(selection_readback_ready("example", (1, 6), (4, 4), "example", (4, 4)), Ok(true));
        assert!(selection_readback_ready("example", (1, 6), (4, 4), "example", (5, 5)).is_err());
    }
}

/// Preserve refusals before mutation; confirm actual text after an uncertain attempt.
/// Kept independent of UIA so this boundary is covered without a Windows desktop.
#[cfg(any(windows, test))]
fn resolve_replacement_error(
    reason: Refusal,
    mutation_attempted: bool,
    confirm: impl FnOnce() -> Confirmation,
) -> Outcome {
    if !mutation_attempted {
        return Outcome::Refused(reason);
    }
    match confirm() {
        Confirmation::Replaced => Outcome::Replaced(Confirmation::Replaced),
        confirmation @ Confirmation::PartiallyReplaced { .. } => Outcome::NotConfirmed(confirmation),
        Confirmation::NotReplaced { .. } => Outcome::Refused(reason),
    }
}

/// Hook preflight failures happen before input. Its chord sender collapses zero
/// and partial SendInput counts into InputRejected, so that error stays uncertain.
#[cfg(any(windows, test))]
fn paste_may_have_changed_text(result: &Result<(), writepilot_hook::InputError>) -> bool {
    use writepilot_hook::InputError;
    match result {
        Ok(()) => true,
        Err(InputError::InputPartiallyRejected { sent, .. }) => *sent > 0,
        Err(InputError::InputRejected | InputError::KeyboardReplayRejected | InputError::KeyboardBufferOverflow | InputError::KeyboardDelayExpired) => true,
        Err(InputError::HookUnavailable | InputError::ClipboardChanged | InputError::TargetChanged(_) | InputError::TargetCheckTimedOut
            | InputError::TargetChangedWithDetails(_) | InputError::TargetCheckTimedOutWithDetails(_)
            | InputError::TargetCheckUnavailable(_) | InputError::UnsupportedPlatform) => false,
    }
}

#[cfg(any(windows, test))]
const ACCEPT_CONTEXT_CHANGED: &str = "the text or selection changed while preparing acceptance";

/// Run after potentially blocking clipboard work, for paste and typed fallback.
/// No packet may be committed using only the earlier target/context snapshot.
#[cfg(any(windows, test))]
fn commit_in_unchanged_context(
    before: &str,
    after: &str,
    read: impl FnOnce() -> Result<(String, String, String), writepilot_hook::InputError>,
    commit: impl FnOnce() -> writepilot_hook::AcceptOutcome,
) -> writepilot_hook::AcceptOutcome {
    use writepilot_hook::{AcceptOutcome, InputError};
    let (current_before, current_after, selected) = match read() {
        Ok(context) => context,
        Err(error) => return AcceptOutcome::refused(error),
    };
    if !selected.is_empty() || normalize_clipboard_newlines(&current_before) != normalize_clipboard_newlines(before)
        || normalize_clipboard_newlines(&current_after) != normalize_clipboard_newlines(after) {
        return AcceptOutcome::refused(InputError::TargetChanged(ACCEPT_CONTEXT_CHANGED));
    }
    commit()
}

#[cfg(any(windows, test))]
const CONFIRM_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(30);
#[cfg(any(windows, test))]
const CONFIRM_QUIET_PERIOD: std::time::Duration = std::time::Duration::from_millis(150);
#[cfg(any(windows, test))]
struct ClipboardSnapshot<T> {
    sequence: u32,
    formats: T,
}

#[cfg(any(windows, test))]
struct ClipboardSession<T> {
    published: Option<ClipboardSnapshot<T>>,
    deadline: Option<std::time::Instant>,
    disabled: std::collections::HashSet<u32>,
}

#[cfg(any(windows, test))]
impl<T> Default for ClipboardSession<T> {
    fn default() -> Self {
        Self {
            published: None,
            deadline: None,
            disabled: std::collections::HashSet::new(),
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
enum PasteResult {
    Confirmed,
    ReadbackMismatch,
    Unconfirmed,
    Refused { context_changed: bool },
}

#[cfg(any(windows, test))]
impl PasteResult {
    fn from_readback(matched: Option<bool>, interrupted: bool) -> Self {
        match (matched, interrupted) {
            (Some(true), false) => Self::Confirmed,
            (Some(false), false) => Self::ReadbackMismatch,
            _ => Self::Unconfirmed,
        }
    }
}

#[cfg(any(windows, test))]
fn refused_paste(outcome: &writepilot_hook::AcceptOutcome) -> Option<(PasteResult, bool)> {
    use writepilot_hook::{InputError, MutationRisk};
    if outcome.mutation != MutationRisk::None {
        return None;
    }
    let context_changed = matches!(&outcome.result, Err(InputError::TargetChanged(reason))
        if *reason == ACCEPT_CONTEXT_CHANGED);
    // Only an unsent packet allows a second attempt with typed input.
    let try_typed = matches!(outcome.result, Err(InputError::InputPartiallyRejected { sent: 0, .. }));
    Some((PasteResult::Refused { context_changed }, try_typed))
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum Restore {
    Deferred,
    AfterQuiet,
    Now,
}

#[cfg(any(windows, test))]
impl<T> ClipboardSession<T> {
    fn can_defer(&self, pid: u32) -> bool {
        !self.disabled.contains(&pid)
    }

    // The caller must hold the native clipboard open from this comparison through publication.
    fn take_for_paste(&mut self, current: u32) -> Option<ClipboardSnapshot<T>> {
        self.take().filter(|saved| should_restore_clipboard(current, saved.sequence))
    }

    fn publish(&mut self, sequence: u32, formats: T) {
        debug_assert!(self.published.is_none());
        self.published = Some(ClipboardSnapshot { sequence, formats });
    }

    fn finish(
        &mut self,
        pid: u32,
        reused: bool,
        result: PasteResult,
        now: std::time::Instant,
    ) -> Restore {
        if reused && matches!(result, PasteResult::ReadbackMismatch | PasteResult::Refused { context_changed: true }) {
            self.disabled.insert(pid);
        }
        match result {
            PasteResult::Confirmed if self.can_defer(pid) => {
                if self.published.is_some() {
                    self.deadline = Some(now + CONFIRM_QUIET_PERIOD);
                }
                Restore::Deferred
            }
            PasteResult::Confirmed | PasteResult::ReadbackMismatch | PasteResult::Unconfirmed => Restore::AfterQuiet,
            PasteResult::Refused { .. } => Restore::Now,
        }
    }

    fn deadline(&self) -> Option<std::time::Instant> {
        self.deadline
    }

    fn remaining_quiet(&self, now: std::time::Instant) -> std::time::Duration {
        match (&self.published, self.deadline) {
            (_, Some(deadline)) => deadline.saturating_duration_since(now),
            (Some(_), None) => CONFIRM_QUIET_PERIOD,
            (None, None) => std::time::Duration::ZERO,
        }
    }

    fn restore_due<E>(
        &mut self,
        now: std::time::Instant,
        restore: impl FnOnce(&mut ClipboardSnapshot<T>) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.restore(restore)?;
        }
        Ok(())
    }

    fn restore<E>(
        &mut self,
        restore: impl FnOnce(&mut ClipboardSnapshot<T>) -> Result<(), E>,
    ) -> Result<(), E> {
        if let Some(saved) = &mut self.published {
            if let Err(error) = restore(saved) {
                // Keep the original available if the native clipboard was busy.
                self.deadline = Some(std::time::Instant::now() + CONFIRM_QUIET_PERIOD);
                return Err(error);
            }
        }
        self.take();
        Ok(())
    }

    fn take(&mut self) -> Option<ClipboardSnapshot<T>> {
        self.deadline = None;
        self.published.take()
    }
}

#[cfg(any(windows, test))]
const CONFIRM_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(any(windows, test))]
const PASTE_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(windows)]
const PASTE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(30);
#[cfg(windows)]
const PASTE_FALLBACK_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteWaitAction { Done, Wait }

#[cfg(any(windows, test))]
fn paste_wait_action(observed_matches: bool, changed: bool, elapsed: std::time::Duration, quiet: std::time::Duration) -> PasteWaitAction {
    if observed_matches || elapsed >= PASTE_MAX_WAIT || (changed && quiet >= CONFIRM_QUIET_PERIOD) {
        PasteWaitAction::Done
    } else {
        PasteWaitAction::Wait
    }
}

#[cfg(any(windows, test))]
fn should_restore_clipboard(current_sequence: u32, owned_sequence: u32) -> bool {
    current_sequence == owned_sequence
}

#[cfg(any(windows, test))]
fn restore_after_confirmation(confirmation: &Confirmation) -> bool {
    matches!(confirmation, Confirmation::Replaced | Confirmation::PartiallyReplaced { .. })
}

#[cfg(any(windows, test))]
fn should_fallback_clipboard(nonempty: bool, saved_hglobal_formats: usize) -> bool {
    nonempty && saved_hglobal_formats == 0
}

#[cfg(any(windows, test))]
fn normalize_clipboard_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}

#[cfg(any(windows, test))]
fn native_selection_matches(expected: (usize, usize), observed: (usize, usize)) -> bool {
    expected.0 <= expected.1 && expected == observed
}

#[cfg(any(windows, test))]
fn should_reselect(captured: (usize, usize), current: (usize, usize)) -> bool {
    !native_selection_matches(captured, current)
}

#[cfg(any(windows, test))]
fn wait_for_expected_or_stable<T, K: Eq + Clone, E>(
    expected: &K,
    mut read: impl FnMut() -> Result<T, E>,
    key: impl Fn(&T) -> K,
    mut now: impl FnMut() -> std::time::Duration,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<T, E> {
    let started = now();
    let mut changed_at = started;
    let mut last = read()?;
    let mut last_key = key(&last);
    if &last_key == expected {
        return Ok(last);
    }
    loop {
        let current = now();
        let elapsed = current.saturating_sub(started);
        let quiet = current.saturating_sub(changed_at);
        if elapsed >= CONFIRM_MAX_WAIT || quiet >= CONFIRM_QUIET_PERIOD {
            return Ok(last);
        }
        let until_limit = CONFIRM_MAX_WAIT - elapsed;
        let until_quiet = CONFIRM_QUIET_PERIOD - quiet;
        sleep(CONFIRM_POLL_INTERVAL.min(until_limit).min(until_quiet));
        let value = read()?;
        let value_key = key(&value);
        if &value_key == expected {
            return Ok(value);
        }
        if value_key != last_key {
            changed_at = now();
            last_key = value_key;
        }
        last = value;
    }
}

#[cfg(windows)]
pub use windows_impl::{capture, confirm, replace, restore_caret};

#[cfg(windows)]
pub use windows_impl::{
    accept_text, acceptance_clipboard_deadline, copy_text, finish_acceptance_clipboard,
    paste_text, restore_due_acceptance_clipboard,
};

#[cfg(not(windows))]
pub fn capture(_target: &writepilot_field::Target, _deadline: std::time::Instant) -> Result<Capture, Refusal> {
    Err(Refusal::UnsupportedPlatform)
}

#[cfg(not(windows))]
pub fn replace(_capture: &Capture, _new_text: &str, _hook: &writepilot_hook::Hook) -> Outcome {
    Outcome::Refused(Refusal::UnsupportedPlatform)
}

#[cfg(not(windows))]
pub fn confirm(_capture: &Capture, _new_text: &str) -> Confirmation {
    Confirmation::NotReplaced {
        reason: "field access is available only on Windows".into(),
        variant_left_in_clipboard: false,
    }
}

#[cfg(not(windows))]
pub fn paste_text(
    _text: &str,
    _target: &writepilot_field::Target,
    _hook: &writepilot_hook::Hook,
) -> Result<(), Refusal> {
    Err(Refusal::UnsupportedPlatform)
}

/// Sentence and fallback-line boundaries in Unicode scalar indices. UIA offsets are converted
/// to and from UTF-16 at the boundary where ranges are applied.
pub fn sentence_or_line_bounds(text: &str, caret: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if caret > chars.len() {
        return None;
    }
    let mut ranges = Vec::new();
    let mut line_start = 0;
    let mut sentence_start = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\n' || chars[i] == '\r' {
            if sentence_start < i {
                ranges.push((sentence_start, i));
            }
            i += usize::from(chars[i] == '\r' && chars.get(i + 1) == Some(&'\n')) + 1;
            line_start = i;
            sentence_start = i;
            continue;
        }
        if is_terminator(&chars, i) {
            let mut end = punctuation_run_end(&chars, i);
            while end < chars.len() && is_closer(chars[end]) {
                end += 1;
            }
            ranges.push((sentence_start, end));
            i = end;
            while i < chars.len() && chars[i].is_whitespace() && !matches!(chars[i], '\n' | '\r') {
                i += 1;
            }
            sentence_start = i;
            continue;
        }
        i += 1;
    }
    if sentence_start < chars.len() {
        ranges.push((sentence_start, chars.len()));
    }
    if let Some(range) = ranges
        .iter()
        .copied()
        .find(|(start, end)| *start <= caret && caret <= *end)
    {
        return Some(range);
    }
    let start = chars[..caret]
        .iter()
        .rposition(|c| matches!(c, '\n' | '\r'))
        .map_or(line_start.min(caret), |i| i + 1);
    let end = chars[caret..]
        .iter()
        .position(|c| matches!(c, '\n' | '\r'))
        .map_or(chars.len(), |offset| caret + offset);
    Some((start, end))
}

fn is_terminator(chars: &[char], i: usize) -> bool {
    match chars[i] {
        '?' | '!' | '…' => true,
        '.' => {
            if chars
                .get(i.wrapping_sub(1))
                .is_some_and(char::is_ascii_digit)
                && chars.get(i + 1).is_some_and(char::is_ascii_digit)
            {
                return false;
            }
            if chars.get(i..i + 3) == Some(&['.', '.', '.']) {
                return true;
            }
            !is_abbreviation(chars, i)
        }
        _ => false,
    }
}

fn punctuation_run_end(chars: &[char], i: usize) -> usize {
    let mut end = i + 1;
    while end < chars.len() && matches!(chars[end], '?' | '!' | '…') {
        end += 1;
    }
    if chars[i] == '.' && chars.get(i..i + 3) == Some(&['.', '.', '.']) {
        end = end.max(i + 3);
    }
    end
}

fn is_closer(c: char) -> bool {
    matches!(
        c,
        '\"' | '\'' | '”' | '’' | '»' | ')' | ']' | '}' | '〉' | '》'
    )
}

fn is_abbreviation(chars: &[char], dot: usize) -> bool {
    let begin = chars[..dot]
        .iter()
        .rposition(|c| c.is_whitespace() || matches!(c, '(' | '[' | '{' | '«' | '“'))
        .map_or(0, |i| i + 1);
    let token: String = chars[begin..=dot].iter().collect();
    let lower = token.to_lowercase();
    const ABBREVIATIONS: &[&str] = &[
        "mr.", "mrs.", "ms.", "dr.", "prof.", "sr.", "jr.", "st.", "vs.", "etc.", "e.g.", "i.e.",
        "г.", "ул.", "д.", "им.", "т.д.", "т.п.", "т.е.", "стр.", "рис.", "см.",
    ];
    if ABBREVIATIONS.contains(&lower.as_str()) {
        return true;
    }
    let initials: Vec<char> = token.chars().collect();
    if initials.len() >= 4
        && initials.len().is_multiple_of(2)
        && initials.iter().enumerate().all(|(index, ch)| {
            if index % 2 == 0 {
                ch.is_alphabetic()
            } else {
                *ch == '.'
            }
        })
        && chars.get(dot + 1).is_some_and(|c| c.is_whitespace())
        && chars.get(dot + 2).is_some_and(|c| c.is_uppercase())
    {
        return true;
    }
    if chars.get(dot + 1) == Some(&'.')
        && chars.get(dot + 2).is_some_and(|c| c.is_alphabetic())
        && chars.get(dot + 3) == Some(&'.')
    {
        return true;
    }
    if token.chars().count() == 2
        && token.chars().next().is_some_and(char::is_alphabetic)
        && chars.get(dot + 1).is_some_and(|c| c.is_lowercase())
        && chars.get(dot + 2) == Some(&'.')
    {
        return true;
    }
    if token.chars().count() == 2
        && token.chars().next().is_some_and(char::is_alphabetic)
        && chars.get(dot + 1).is_some_and(|c| c.is_uppercase())
        && chars.get(dot + 2) == Some(&'.')
    {
        return true;
    }
    // A single-letter initial followed by a name is not a sentence boundary.
    token.chars().count() == 2
        && token.chars().next().is_some_and(char::is_alphabetic)
        && chars.get(dot + 1).is_some_and(|c| c.is_whitespace())
        && chars.get(dot + 2).is_some_and(|c| c.is_uppercase())
}

/// UTF-16 code unit offset for a scalar character boundary.
pub fn char_to_utf16(text: &str, char_offset: usize) -> Option<usize> {
    if char_offset > text.chars().count() {
        return None;
    }
    Some(text.chars().take(char_offset).map(char::len_utf16).sum())
}

/// Scalar character boundary corresponding to an exact UTF-16 code unit offset.
pub fn utf16_to_char(text: &str, offset: usize) -> Option<usize> {
    let mut units = 0;
    for (index, ch) in text.chars().enumerate() {
        if units == offset {
            return Some(index);
        }
        units += ch.len_utf16();
        if units > offset {
            return None;
        }
    }
    (units == offset).then_some(text.chars().count())
}

/// Stable in-process document fingerprint; the byte length is checked separately as well.
pub fn fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::{
        char_to_utf16, native_selection_matches, sentence_or_line_bounds, utf16_to_char,
        wait_for_expected_or_stable, should_restore_clipboard,
        normalize_clipboard_newlines, should_fallback_clipboard, should_reselect, restore_after_confirmation, Confirmation,
        paste_wait_action, PasteWaitAction, PASTE_MAX_WAIT,
        resolve_replacement_error, paste_may_have_changed_text, Refusal, Outcome,
    };
    use std::{cell::Cell, time::Duration};

    fn selected(text: &str, caret: usize) -> &str {
        let (start, end) = sentence_or_line_bounds(text, caret).unwrap();
        let start_byte = text.chars().take(start).map(char::len_utf8).sum();
        let end_byte = text.chars().take(end).map(char::len_utf8).sum();
        &text[start_byte..end_byte]
    }

    #[test]
    fn native_selection_must_match_both_captured_endpoints() {
        assert!(native_selection_matches((12, 19), (12, 19)));
        assert!(!native_selection_matches((12, 19), (12, 18)));
        assert!(!native_selection_matches((12, 19), (13, 19)));
        assert!(!native_selection_matches((12, 19), (19, 12)));
    }

    #[test]
    fn reselect_only_when_live_utf16_range_differs_from_capture() {
        assert!(!should_reselect((12, 19), (12, 19)));
        assert!(should_reselect((12, 19), (12, 18)));
        assert!(should_reselect((12, 19), (13, 19)));
        assert!(should_reselect((12, 19), (0, 0)));
    }

    fn settle_sequence(reads: &[(&str, Duration)]) -> (String, Duration) {
        let time = Cell::new(Duration::ZERO);
        let mut index = 0;
        let mut value = reads[0].0.to_owned();
        let settled = wait_for_expected_or_stable(
            &"complete".to_owned(),
            || {
                if index < reads.len() {
                    value = reads[index].0.to_owned();
                    time.set(reads[index].1);
                    index += 1;
                }
                Ok::<_, ()>(value.clone())
            },
            String::clone,
            || time.get(),
            |delay| time.set(time.get() + delay),
        )
        .unwrap();
        (settled, time.get())
    }

    #[test]
    fn settle_returns_immediate_match_without_waiting() {
        let calls = Cell::new(0);
        let result = wait_for_expected_or_stable(
            &"complete".to_owned(),
            || {
                calls.set(calls.get() + 1);
                Ok::<_, ()>("complete".to_owned())
            },
            String::clone,
            || Duration::ZERO,
            |_| panic!("an immediate match must not sleep"),
        );
        assert_eq!(result.unwrap(), "complete");
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn settle_waits_for_text_completed_after_400_milliseconds() {
        let (result, elapsed) = settle_sequence(&[
            ("partial", Duration::ZERO),
            ("partial 1", Duration::from_millis(100)),
            ("partial 2", Duration::from_millis(200)),
            ("partial 3", Duration::from_millis(300)),
            ("complete", Duration::from_millis(400)),
        ]);
        assert_eq!(result, "complete");
        assert_eq!(elapsed, Duration::from_millis(400));
    }

    #[test]
    fn settle_returns_half_text_after_150_milliseconds_of_quiet() {
        let (result, elapsed) = settle_sequence(&[("half", Duration::ZERO)]);
        assert_eq!(result, "half");
        assert_eq!(elapsed, Duration::from_millis(150));
    }

    #[test]
    fn settle_stops_after_two_seconds_even_while_text_changes() {
        let time = Cell::new(Duration::ZERO);
        let reads = Cell::new(0usize);
        let result = wait_for_expected_or_stable(
            &"complete".to_owned(),
            || {
                reads.set(reads.get() + 1);
                Ok::<_, ()>(format!("partial {}", reads.get()))
            },
            String::clone,
            || time.get(),
            |delay| time.set(time.get() + delay),
        )
        .unwrap();
        assert!(result.starts_with("partial "));
        assert_eq!(time.get(), Duration::from_secs(2));
    }

    #[test]
    fn paste_wait_finishes_on_expected_text_or_quiet_change_and_has_one_second_limit() {
        assert_eq!(paste_wait_action(false, false, Duration::from_millis(300), Duration::from_millis(300)), PasteWaitAction::Wait);
        assert_eq!(paste_wait_action(false, true, Duration::from_millis(400), Duration::from_millis(150)), PasteWaitAction::Done);
        assert_eq!(paste_wait_action(true, false, Duration::ZERO, Duration::ZERO), PasteWaitAction::Done);
        assert_eq!(paste_wait_action(false, false, PASTE_MAX_WAIT, Duration::ZERO), PasteWaitAction::Done);
    }

    #[test]
    fn english_abbreviations_and_decimal_periods_stay_in_sentence() {
        let text = "Dr. Smith paid 3.14 dollars. Next sentence!";
        assert_eq!(selected(text, 12), "Dr. Smith paid 3.14 dollars.");
        let text = "Use e.g. this form. Next.";
        assert_eq!(selected(text, 8), "Use e.g. this form.");
    }

    #[test]
    fn russian_abbreviations_and_initials_stay_in_sentence() {
        let text = "И.И. Иванов живёт на ул. Ленина, д. 5, см. т.д., всё хорошо. Потом ушёл.";
        assert_eq!(
            selected(text, 11),
            "И.И. Иванов живёт на ул. Ленина, д. 5, см. т.д., всё хорошо."
        );
    }

    #[test]
    fn ellipses_quotes_brackets_and_mixed_question_marks_end_sentence() {
        let text = "Он замолчал… (Неужели?!) «Да!» Потом.";
        assert_eq!(selected(text, 7), "Он замолчал…");
        assert_eq!(selected(text, 20), "(Неужели?!)");
        assert_eq!(selected(text, 28), "«Да!»");
        let text = "Он сказал: «Готово.» (Да.) Потом.";
        let quote = text.chars().position(|ch| ch == 'Г').unwrap();
        let bracket = text.chars().position(|ch| ch == 'Д').unwrap();
        assert_eq!(selected(text, quote), "Он сказал: «Готово.»");
        assert_eq!(selected(text, bracket), "(Да.)");
    }

    #[test]
    fn falls_back_to_current_line_when_line_has_no_sentence_boundary() {
        let text = "Первая строка\nsecond line without stop\nтретья.";
        assert_eq!(selected(text, 20), "second line without stop");
    }

    #[test]
    fn utf16_offsets_reject_middle_of_surrogate_pair() {
        assert_eq!(char_to_utf16("a😀b", 2), Some(3));
        assert_eq!(utf16_to_char("a😀b", 3), Some(2));
        assert_eq!(utf16_to_char("a😀b", 2), None);
    }

    #[test]
    fn changed_document_before_mutation_keeps_the_original_refusal() {
        let confirmations = Cell::new(0);
        let reason = Refusal::TargetChanged("the document changed during Rewrite".into());
        let outcome = resolve_replacement_error(reason.clone(), false, || {
            confirmations.set(confirmations.get() + 1);
            // Whole-document capture has empty before/after. The user's edit
            // would look like partial insertion if confirmation were called here.
            Confirmation::PartiallyReplaced {
                inserted: "original text [changed during rewrite]".into(),
                document: "original text [changed during rewrite]".into(),
            }
        });
        assert_eq!(outcome, Outcome::Refused(reason));
        assert_eq!(confirmations.get(), 0);
    }

    #[test]
    fn error_after_possible_mutation_still_uses_observed_confirmation() {
        let reason = Refusal::InputFailed("input result was uncertain".into());
        let partial = Confirmation::PartiallyReplaced {
            inserted: "half a variant".into(), document: "half a variant".into(),
        };
        for (confirmation, expected) in [
            (Confirmation::Replaced, Outcome::Replaced(Confirmation::Replaced)),
            (partial.clone(), Outcome::NotConfirmed(partial)),
            (Confirmation::NotReplaced { reason: "unchanged".into(), variant_left_in_clipboard: false }, Outcome::Refused(reason.clone())),
        ] {
            let confirmations = Cell::new(0);
            let outcome = resolve_replacement_error(reason.clone(), true, || {
                confirmations.set(confirmations.get() + 1);
                confirmation
            });
            assert_eq!(outcome, expected);
            assert_eq!(confirmations.get(), 1);
        }
    }

    #[test]
    fn lossy_chord_input_rejection_still_confirms_possible_insertion() {
        // send_paste_delayed uses send_inputs: both zero and partial SendInput counts
        // become InputRejected. It is not proof that the paste key never reached the field.
        let result = Err(writepilot_hook::InputError::InputRejected);
        let partial = Confirmation::PartiallyReplaced {
            inserted: "partial variant".into(), document: "partial variant".into(),
        };
        let outcome = resolve_replacement_error(
            Refusal::InputFailed("Windows rejected part or all of the chord".into()),
            paste_may_have_changed_text(&result),
            || partial.clone(),
        );
        assert_eq!(outcome, Outcome::NotConfirmed(partial));
    }

    #[test]
    fn paste_risk_distinguishes_preflight_failure_from_partial_send_and_replay_failure() {
        use writepilot_hook::InputError;
        for (result, changed) in [
            (Ok(()), true),
            (Err(InputError::TargetChangedWithDetails("document changed".into())), false),
            (Err(InputError::TargetCheckTimedOutWithDetails("UIA timed out".into())), false),
            (Err(InputError::InputRejected), true),
            (Err(InputError::InputPartiallyRejected { sent: 0, expected: 4 }), false),
            (Err(InputError::InputPartiallyRejected { sent: 2, expected: 4 }), true),
            (Err(InputError::KeyboardReplayRejected), true),
            (Err(InputError::KeyboardBufferOverflow), true),
            (Err(InputError::KeyboardDelayExpired), true),
        ] {
            assert_eq!(paste_may_have_changed_text(&result), changed, "{result:?}");
        }
    }

    #[test]
    fn clipboard_restore_requires_unchanged_sequence_number() {
        assert!(should_restore_clipboard(42, 42));
        assert!(!should_restore_clipboard(43, 42));
    }

    #[test]
    fn clipboard_is_restored_only_after_confirmed_replacement() {
        assert!(restore_after_confirmation(&Confirmation::Replaced));
        assert!(restore_after_confirmation(&Confirmation::PartiallyReplaced { inserted: "x".into(), document: "x".into() }));
        assert!(!restore_after_confirmation(&Confirmation::NotReplaced { reason: "pending".into(), variant_left_in_clipboard: true }));
    }

    #[test]
    fn clipboard_with_no_saved_hglobal_format_requires_fallback_only_when_nonempty() {
        assert!(should_fallback_clipboard(true, 0));
        assert!(!should_fallback_clipboard(false, 0));
        assert!(!should_fallback_clipboard(true, 1));
    }

    #[test]
    fn clipboard_newlines_are_normalized_to_crlf() {
        assert_eq!(normalize_clipboard_newlines("a\nb\rc\r\nd"), "a\r\nb\r\nc\r\nd");
    }
}


#[cfg(test)]
mod acceptance_context_tests {
    use super::*;
    use writepilot_hook::{AcceptOutcome, InputError, MutationRisk};

    #[test]
    fn delayed_clipboard_then_changed_caret_or_selection_never_commits() {
        for selected in [false, true] {
            let (started, wait_for_clipboard) = std::sync::mpsc::channel();
            let (resume, clipboard_ready) = std::sync::mpsc::channel();
            let context = std::sync::Arc::new(std::sync::Mutex::new(("An unfinished thought".to_string(), String::new(), String::new())));
            let field = context.clone();
            let worker = std::thread::spawn(move || {
                started.send(()).unwrap();
                clipboard_ready.recv().unwrap(); // a delayed clipboard provider
                commit_in_unchanged_context("An unfinished thought", "",
                    || Ok(field.lock().unwrap().clone()),
                    || panic!("stale context must not reach SendInput"))
            });
            wait_for_clipboard.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
            *context.lock().unwrap() = if selected {
                ("An unfinished thought".into(), String::new(), "thought".into())
            } else { ("An unfinished".into(), " thought".into(), String::new()) };
            resume.send(()).unwrap();
            let outcome = worker.join().unwrap();
            assert_eq!(outcome.mutation, MutationRisk::None);
            assert!(matches!(outcome.result, Err(InputError::TargetChanged(_))));
        }
    }

    #[test]
    fn fresh_matching_context_allows_one_packet_and_preserves_uncertain_outcome() {
        let calls = std::cell::Cell::new(0);
        let outcome = AcceptOutcome::sent(Err(InputError::InputPartiallyRejected { sent: 2, expected: 4 }));
        let result = commit_in_unchanged_context("line\n", "tail",
            || Ok(("line\r\n".into(), "tail".into(), String::new())),
            || { calls.set(calls.get() + 1); outcome.clone() });
        assert_eq!(calls.get(), 1);
        assert_eq!(result, outcome);
    }
}

#[cfg(test)]
mod clipboard_session_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn clipboard_session_reuses_original_and_extends_deadline_for_the_latest_word() {
        let now = Instant::now();
        let mut session = ClipboardSession::default();
        session.publish(10, "owner contents");
        assert_eq!(session.finish(3, false, PasteResult::Confirmed, now), Restore::Deferred);
        assert_eq!(session.deadline(), Some(now + Duration::from_millis(150)));

        let original = session.take_for_paste(10).unwrap();
        assert_eq!(original.formats, "owner contents");
        session.publish(11, original.formats);
        let second = now + Duration::from_millis(100);
        assert_eq!(session.finish(3, true, PasteResult::Confirmed, second), Restore::Deferred);
        assert_eq!(session.remaining_quiet(second), Duration::from_millis(150));
        let mut restored = Vec::new();
        for elapsed in [150, 249, 250, 1000] {
            session.restore_due(now + Duration::from_millis(elapsed), |saved| {
                restored.push((saved.sequence, saved.formats));
                Ok::<(), ()>(())
            }).unwrap();
            let expected = if elapsed < 250 { &[][..] } else { &[(11, "owner contents")][..] };
            assert_eq!(restored, expected);
        }

    }

    #[test]
    fn clipboard_session_discards_a_stale_snapshot_before_taking_a_new_one() {
        let now = Instant::now();
        let mut session = ClipboardSession::default();
        session.publish(10, "original copy");
        session.finish(3, false, PasteResult::Confirmed, now);
        assert!(session.take_for_paste(11).is_none());
        assert!(session.take().is_none());
        session.publish(12, "new external copy");
        assert_eq!(session.take().unwrap().formats, "new external copy");
    }

    #[test]
    fn clipboard_session_second_paste_readback_mismatch_restores_original_and_disables_pid() {
        let now = Instant::now();
        let mut session = ClipboardSession::default();
        session.publish(10, "owner contents");
        session.finish(3, false, PasteResult::Confirmed, now);
        let original = session.take_for_paste(10).unwrap();
        session.publish(11, original.formats);
        let result = PasteResult::from_readback(Some(false), false);
        assert_eq!(session.finish(3, true, result, now), Restore::AfterQuiet);
        let restored = session.take().unwrap();
        assert_eq!((restored.sequence, restored.formats), (11, "owner contents"));
        assert!(!session.can_defer(3));
        assert!(session.can_defer(4));
        session.publish(12, "owner contents");
        assert_eq!(session.finish(3, false, PasteResult::Confirmed, now), Restore::AfterQuiet);
        assert!(session.deadline().is_none());
    }

    #[test]
    fn clipboard_session_cancelled_second_paste_restores_original_and_keeps_pid_enabled() {
        let now = Instant::now();
        let mut session = ClipboardSession::default();
        session.publish(10, "owner contents");
        assert_eq!(session.finish(3, false, PasteResult::Confirmed, now), Restore::Deferred);
        let original = session.take_for_paste(10).unwrap();
        session.publish(11, original.formats);
        let result = PasteResult::from_readback(Some(false), true);
        assert_eq!(session.finish(3, true, result, now), Restore::AfterQuiet);
        let restored = session.take().unwrap();
        assert_eq!((restored.sequence, restored.formats), (11, "owner contents"));
        assert!(session.can_defer(3));
    }

    #[test]
    fn clipboard_session_keeps_the_original_when_opening_for_restore_fails() {
        let mut session = ClipboardSession::default();
        session.publish(10, "owner contents");
        assert_eq!(session.restore(|_| Err("clipboard busy")), Err("clipboard busy"));
        assert!(session.deadline().is_some());
        let mut restored = None;
        session.restore(|saved| {
            restored = Some((saved.sequence, saved.formats));
            Ok::<(), ()>(())
        }).unwrap();
        assert_eq!(restored, Some((10, "owner contents")));
        assert!(session.take().is_none());
    }

    #[test]
    fn clipboard_session_refusal_restores_original_and_only_context_mismatch_disables() {
        use writepilot_hook::{AcceptOutcome, InputError};
        for (outcome, expected_fallback, expected_acceleration) in [
            (AcceptOutcome::sent(Err(InputError::InputPartiallyRejected { sent: 0, expected: 4 })), true, true),
            (AcceptOutcome::refused(InputError::TargetChanged(ACCEPT_CONTEXT_CHANGED)), false, false),
            (AcceptOutcome::refused(InputError::KeyboardDelayExpired), false, true),
        ] {
            let now = Instant::now();
            let mut session = ClipboardSession::default();
            session.publish(10, "owner contents");
            session.finish(3, false, PasteResult::Confirmed, now);
            let original = session.take_for_paste(10).unwrap();
            session.publish(11, original.formats);
            let (result, try_typed) = refused_paste(&outcome).unwrap();
            assert_eq!(session.finish(3, true, result, now), Restore::Now);
            let restored = session.take().unwrap();
            assert_eq!((restored.sequence, restored.formats), (11, "owner contents"));
            assert_eq!(try_typed, expected_fallback);
            assert_eq!(session.can_defer(3), expected_acceleration);
            assert!(session.can_defer(4));
        }
        assert!(refused_paste(&AcceptOutcome::sent(Err(
            InputError::InputPartiallyRejected { sent: 1, expected: 4 }
        ))).is_none());
    }
}
